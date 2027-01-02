//! One Node.js with extensions in it. It gets lines of JSON and answers each one.

use std::{
    collections::BTreeMap,
    path::Path,
    sync::{
        Arc, Mutex, MutexGuard, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use serde::Deserialize;
use serde_json::{Value, json};
use tokio::{
    sync::{mpsc, oneshot},
    time::{sleep, timeout},
};

use super::{Command, Context, Outcome, Problem, Reach, RecordPicker, find::Source};
use crate::{
    name::Name,
    process::{LineProcess, Output, agent_environment, limit},
};

/// For the start of Node.js, and then for each extension that loads.
const LOAD_LIMIT: Duration = Duration::from_secs(10);
/// Code that does not let others work for so long is an endless loop.
const ANSWER_LIMIT: Duration = Duration::from_secs(5);
const LOOK_AGAIN: Duration = Duration::from_secs(1);

/// It ends after its last call, when nobody has it any more.
pub struct Node {
    process: LineProcess,
    calls: Arc<Calls>,
    pub commands: Vec<Command>,
    pub pickers: Vec<RecordPicker>,
    /// The extensions that did not load.
    pub problems: Vec<Problem>,
}

/// Why a Node.js is gone.
#[derive(Clone, Debug)]
pub struct End {
    /// The extension that ended it, if we know it.
    pub suspect: Option<String>,
    pub message: String,
}

#[derive(Default)]
struct Calls {
    last_id: AtomicU64,
    open: Mutex<BTreeMap<u64, Call>>,
    end: OnceLock<End>,
}

struct Call {
    /// Whose code runs. Nothing for a question of the host.
    extension: Option<Name>,
    answer: oneshot::Sender<Outcome>,
}

/// What Node.js tells the host.
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Told {
    Loading(Name),
    Failed(Problem),
    Ready {
        commands: Vec<Command>,
        pickers: Vec<RecordPicker>,
    },
    Answer {
        id: u64,
        #[serde(flatten)]
        outcome: Outcome,
    },
    Crashed(Problem),
}

impl Node {
    pub async fn start(runner: &Path, reach: &Reach, sources: &[Source]) -> Result<Self, End> {
        let (output, mut lines) = mpsc::unbounded_channel();
        let command = ["node".to_owned(), runner.display().to_string()];
        let process = LineProcess::spawn_in(&agent_environment(), &command, None, output).map_err(|error| End {
            suspect: None,
            message: format!("cannot start Node.js: {error:#}. Commands of extensions need Node.js 22.18 or later"),
        })?;
        let extensions: Vec<_> =
            sources.iter().map(|source| json!({ "name": source.name, "main": source.main })).collect();
        let first = json!({ "extensions": extensions, "core": reach.core, "host": reach.host });
        // If Node.js is gone already, its end is the next thing to read.
        let _ = process.write_line(first.to_string());

        let load_limit = limit("HC_EXTENSION_LOAD_MS", LOAD_LIMIT);
        let mut loading = None;
        let mut problems = Vec::new();
        let (commands, pickers) = loop {
            let ended = |message| End { suspect: loading.as_ref().map(Name::to_string), message };
            let told = timeout(load_limit, next(&mut lines)).await;
            match told.map_err(|_| ended(format!("it did not load within {} s", load_limit.as_secs())))? {
                Ok(Told::Loading(name)) => loading = Some(name),
                Ok(Told::Failed(problem)) => problems.push(problem),
                Ok(Told::Ready { commands, pickers }) => break (commands, pickers),
                Ok(Told::Crashed(problem)) => return Err(problem.into()),
                Ok(Told::Answer { .. }) => {}
                Err(message) => return Err(ended(message)),
            }
        };
        let calls = Arc::new(Calls::default());
        tokio::spawn(follow(lines, calls.clone()));
        Ok(Self { process, calls, commands, pickers, problems })
    }

    pub fn end(&self) -> Option<&End> {
        self.calls.end.get()
    }

    /// Whether it still answers. One that does not is over.
    pub async fn answers(&self) -> bool {
        let question = self.ask(None, json!({}));
        if let Ok(answer) = timeout(ANSWER_LIMIT, question).await {
            return answer.is_ok();
        }
        self.calls.finish(None, format!("it did not answer for {} s", ANSWER_LIMIT.as_secs()));
        self.process.close_input();
        false
    }

    /// Runs the command. `suspect` is its extension, if it can be the reason for the end of Node.js.
    pub async fn run(
        &self,
        command: &Command,
        suspect: Option<Name>,
        argv: &[String],
        context: &Context,
    ) -> Result<Outcome, End> {
        self.unless_it_hangs(self.ask(suspect, json!({ "command": command.words, "argv": argv, "context": context })))
            .await
    }

    /// Lets an extension pick records. `suspect` is as for a command. Whoever drops this stops the work on it.
    pub async fn pick(&self, extension: &Name, suspect: Option<Name>, params: &Value) -> Result<Outcome, End> {
        self.unless_it_hangs(self.ask_until_dropped(suspect, json!({ "picker": extension, "params": params }))).await
    }

    async fn unless_it_hangs(&self, answer: impl Future<Output = Result<Outcome, End>>) -> Result<Outcome, End> {
        let hangs = async {
            while self.answers().await {
                sleep(LOOK_AGAIN).await;
            }
        };
        tokio::select! {
            answer = answer => answer,
            () = hangs => Err(self.known_end()),
        }
    }

    /// Asks an extension for something that no command of `circus` shows. Whoever drops this stops the work on it.
    pub async fn question(&self, question: &str, params: &Value) -> Result<Outcome, End> {
        self.ask_until_dropped(None, json!({ "question": question, "params": params })).await
    }

    async fn ask_until_dropped(&self, extension: Option<Name>, question: Value) -> Result<Outcome, End> {
        let id = self.new_id();
        let mut stop = Stop { process: &self.process, id, is_needed: true };
        let answer = self.ask_as(id, extension, question).await;
        stop.is_needed = false;
        answer
    }

    fn new_id(&self) -> u64 {
        self.calls.last_id.fetch_add(1, Ordering::Relaxed)
    }

    async fn ask(&self, extension: Option<Name>, question: Value) -> Result<Outcome, End> {
        self.ask_as(self.new_id(), extension, question).await
    }

    async fn ask_as(&self, id: u64, extension: Option<Name>, mut question: Value) -> Result<Outcome, End> {
        question["id"] = id.into();
        let (answer, answered) = oneshot::channel();
        self.calls.open().insert(id, Call { extension, answer });
        // The caller can go away before the answer.
        let _forget = Forget { calls: &self.calls, id };
        if self.end().is_some() || self.process.write_line(question.to_string()).is_err() {
            return Err(self.known_end());
        }
        answered.await.map_err(|_| self.known_end())
    }

    fn known_end(&self) -> End {
        self.end().cloned().unwrap_or(End { suspect: None, message: "it is stopping".to_owned() })
    }
}

impl From<Problem> for End {
    fn from(problem: Problem) -> Self {
        Self { suspect: Some(problem.extension), message: problem.message }
    }
}

/// Tells Node.js that nobody waits for the answer any more.
struct Stop<'a> {
    process: &'a LineProcess,
    id: u64,
    is_needed: bool,
}

impl Drop for Stop<'_> {
    fn drop(&mut self) {
        if self.is_needed {
            // If Node.js is gone, the work is gone too.
            let _ = self.process.write_line(json!({ "id": self.id, "stop": true }).to_string());
        }
    }
}

struct Forget<'a> {
    calls: &'a Calls,
    id: u64,
}

impl Drop for Forget<'_> {
    fn drop(&mut self) {
        self.calls.open().remove(&self.id);
    }
}

impl Calls {
    fn open(&self) -> MutexGuard<'_, BTreeMap<u64, Call>> {
        self.open.lock().expect("no code panics while it holds the calls")
    }

    /// All open calls fail. Without a better sign, the last command that started is the one that ended Node.js.
    fn finish(&self, suspect: Option<String>, message: String) {
        let calls = std::mem::take(&mut *self.open());
        let last = || calls.values().rev().find_map(|call| call.extension.as_ref()).map(Name::to_string);
        // The first reason is the right one: the end of the process follows it.
        let _ = self.end.set(End { suspect: suspect.or_else(last), message });
    }
}

/// Hands each answer to its call, until Node.js ends.
async fn follow(mut lines: mpsc::UnboundedReceiver<Output>, calls: Arc<Calls>) {
    loop {
        match next(&mut lines).await {
            Ok(Told::Answer { id, outcome }) => {
                if let Some(call) = calls.open().remove(&id) {
                    let _ = call.answer.send(outcome);
                }
            }
            Ok(Told::Crashed(problem)) => calls.finish(Some(problem.extension), problem.message),
            Ok(Told::Loading(_) | Told::Failed(_) | Told::Ready { .. }) => {}
            Err(message) => return calls.finish(None, message),
        }
    }
}

/// The next message, or how Node.js ended. Everything else that it prints goes to the log of the host.
async fn next(lines: &mut mpsc::UnboundedReceiver<Output>) -> Result<Told, String> {
    loop {
        match lines.recv().await {
            Some(Output::Line(line)) => match serde_json::from_str(&line) {
                Ok(told) => return Ok(told),
                Err(_) => println!("Extensions: {line}"),
            },
            Some(Output::ErrorLine(line)) => println!("Extensions: {line}"),
            Some(Output::Typed(_) | Output::Room(_) | Output::LongAnswer { .. }) => {}
            Some(Output::Exited(note)) => return Err(note),
            None => return Err("its output ended".to_owned()),
        }
    }
}
