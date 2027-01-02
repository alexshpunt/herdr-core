//! The commands that extensions add to `circus`. One Node.js runs all of them. It starts with the first command, and again
//! after a change of an extension. An extension that ended it stays out until its files change.

mod find;
mod node;

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context as _, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::{sync::Mutex, task::spawn_blocking};

pub use self::find::agents_in;
use self::{
    find::{MAIN, Source, find},
    node::{End, Node},
};
use super::brought;
use crate::{name::Name, summaries::SettingsFile};

/// The script that runs the extensions, and what it shares with the built-in ones.
const RUNNER: [(&str, &str); 7] = [
    ("extensions.mjs", include_str!("runner.mjs")),
    ("json-files.mjs", include_str!("json-files.mjs")),
    ("keys.mjs", include_str!("keys.mjs")),
    ("decision-protocols.mjs", include_str!("decision-protocols.mjs")),
    ("decisions.mjs", include_str!("decisions.mjs")),
    ("decisions-of-pi.mjs", include_str!("decisions-of-pi.mjs")),
    ("line-process.mjs", include_str!("line-process.mjs")),
];
/// In the home of the user, with a folder for each extension.
pub const FOLDER: &str = ".circus/extensions";
/// They come with `circus`. An extension of the user with the same name stands in place of one.
const BUILT_IN: [(&str, &str); 9] = [
    ("clowns", include_str!("built-in/clowns/core.ts")),
    ("helpers", include_str!("built-in/helpers/core.ts")),
    ("history", include_str!("built-in/history/core.ts")),
    ("instructions", include_str!("built-in/instructions/core.ts")),
    ("memory", include_str!("built-in/memory/core.ts")),
    ("programs", include_str!("built-in/programs/core.ts")),
    ("routines", include_str!("built-in/routines/core.ts")),
    ("tasks", include_str!("built-in/tasks/core.ts")),
    ("websearch", include_str!("built-in/websearch/core.ts")),
];
/// More files of a built-in extension.
const BESIDE: [(&str, &str, &str); 5] = [
    ("memory", "judge.ts", include_str!("built-in/memory/judge.ts")),
    ("memory", "local-files.ts", include_str!("built-in/memory/local-files.ts")),
    ("memory", "local-model.mjs", include_str!("built-in/memory/local-model.mjs")),
    ("memory", "measure.ts", include_str!("built-in/memory/measure.ts")),
    ("memory", "recall.ts", include_str!("built-in/memory/recall.ts")),
];
const NEEDS_NO_COMMAND: [&str; 2] = ["--help", "-h"];
/// Agents that read an earlier manual still use these commands. Each has the one that took its place.
const REPLACED: [([&str; 2], &str); 4] = [
    (["agents", "done"], "circus work done"),
    (["agents", "rename"], "circus work TITLE"),
    (["tasks", "done"], "circus work done --verification TEXT"),
    (["tasks", "take"], "circus work --task NUMBER"),
];

/// The extensions of the user that have commands, without the built-in ones.
pub(super) fn find_in_home(home: &Path) -> (Vec<Source>, Vec<Problem>) {
    find(&home.join(FOLDER), false)
}

/// A command as people and agents see it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Command {
    pub extension: Name,
    pub words: Vec<String>,
    /// The words with the arguments, such as `board add <title>`.
    pub usage: String,
    pub description: String,
    pub help: String,
    /// It starts a program, which reads all the words after the command itself.
    pub is_program: bool,
}

/// An extension that can pick the records of the memory for a message.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RecordPicker {
    pub extension: Name,
    pub name: String,
    pub description: String,
    /// The settings of the user that it reads: `strictness` and `wishes`.
    pub uses: Vec<String>,
}

/// An extension without commands, and why.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Problem {
    pub extension: String,
    pub message: String,
}

/// Where a command runs, and for whom.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Context {
    pub folder: PathBuf,
    /// The terminal with the caller, if it has one.
    pub terminal: Option<String>,
    /// How Circus Core names the caller.
    pub caller: String,
}

/// The words after `circus`.
#[derive(Debug, Deserialize)]
pub struct Request {
    pub argv: Vec<String>,
    #[serde(flatten)]
    pub context: Context,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Done {
        text: String,
        json: Value,
    },
    /// `circus` starts it in the terminal of the caller, with the words after the `words` of the command.
    Program {
        #[serde(default)]
        words: usize,
        file: PathBuf,
        args: Vec<String>,
        /// What the program finds in its environment if the caller does not set it.
        env: BTreeMap<String, String>,
    },
    /// Always a text, because `circus` prints its own help so for programs too.
    Help(String),
    Failed {
        kind: String,
        message: String,
        hint: String,
    },
    /// No extension has the command. It can be one of those with a problem.
    Unknown {
        problems: Vec<Problem>,
    },
}

#[derive(Debug, Serialize)]
pub struct Listed {
    pub commands: Vec<Command>,
    pub problems: Vec<Problem>,
}

/// What an extension can ask.
#[derive(Clone, Debug)]
pub struct Reach {
    /// The program of Circus Core.
    pub core: PathBuf,
    /// The socket of the agent host.
    pub host: PathBuf,
}

pub struct Commands {
    /// The folder with the extensions of the user.
    extensions: PathBuf,
    /// The folder with the ones that the interface brings.
    brought: PathBuf,
    built_in: PathBuf,
    settings: Arc<SettingsFile>,
    runner: PathBuf,
    reach: Reach,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    current: Option<Running>,
    /// The extensions that ended Node.js, as they were then.
    out: HashMap<Name, (Source, String)>,
}

#[derive(Clone)]
struct Running {
    sources: Vec<Source>,
    node: Arc<Node>,
}

impl Commands {
    /// For the extensions in the home of the user. `folder` belongs to the host.
    pub fn open(folder: &Path, settings: Arc<SettingsFile>, reach: Reach) -> Result<Self> {
        let home = std::env::home_dir().context("the user has no home folder")?;
        Self::open_in(home.join(FOLDER), folder, settings, reach)
    }

    pub fn open_in(extensions: PathBuf, folder: &Path, settings: Arc<SettingsFile>, reach: Reach) -> Result<Self> {
        let runner = folder.join(RUNNER[0].0);
        let context = || format!("write {}", runner.display());
        fs::create_dir_all(folder).with_context(context)?;
        for (file, text) in RUNNER {
            fs::write(folder.join(file), text).with_context(context)?;
        }
        let built_in = folder.join("built-in");
        // An older version left one here that is not built in any more.
        if built_in.exists() {
            fs::remove_dir_all(&built_in).with_context(|| format!("clear {}", built_in.display()))?;
        }
        for (name, text) in BUILT_IN {
            let folder = built_in.join(name);
            fs::create_dir_all(&folder).with_context(context)?;
            fs::write(folder.join(MAIN), text).with_context(context)?;
        }
        for (name, file, text) in BESIDE {
            fs::write(built_in.join(name).join(file), text).with_context(context)?;
        }
        let brought = folder.join(brought::FOLDER);
        Ok(Self { extensions, brought, built_in, settings, runner, reach, state: Mutex::default() })
    }

    pub async fn list(&self) -> Result<Listed, End> {
        let (Running { node, .. }, problems) = self.ready().await?;
        Ok(Listed { commands: node.commands.clone(), problems })
    }

    pub async fn run(&self, Request { argv, context }: Request) -> Outcome {
        let (Running { sources, node }, problems) = match self.ready().await {
            Ok(ready) => ready,
            Err(end) => return Outcome::failed("unavailable", end.message, ""),
        };
        let Some(command) = node
            .commands
            .iter()
            .filter(|command| argv.starts_with(&command.words))
            .max_by_key(|command| command.words.len())
        else {
            return replaced(&argv).or_else(|| group(&node.commands, &argv)).unwrap_or(Outcome::Unknown { problems });
        };
        let rest = &argv[command.words.len()..];
        if !command.is_program
            && rest.iter().take_while(|word| *word != "--").any(|word| NEEDS_NO_COMMAND.contains(&word.as_str()))
        {
            return Outcome::Help(command.help.clone());
        }
        let is_ours = |source: &&Source| source.name == command.extension && !source.is_built_in;
        let suspect = sources.iter().find(is_ours);
        match node.run(command, suspect.map(|source| source.name.clone()), rest, &context).await {
            Ok(Outcome::Program { file, args, env, .. }) => {
                Outcome::Program { words: command.words.len(), file, args, env }
            }
            Ok(outcome) => outcome,
            Err(end) => broken(command, suspect, end),
        }
    }

    /// Asks a built-in extension for something that no command shows, such as `memory/judge`. Whoever drops this stops
    /// the work on it.
    pub async fn ask(&self, question: &str, params: &Value) -> Result<Value> {
        let (Running { node, .. }, _) = self.ready().await.map_err(|end| anyhow!(end.message))?;
        match node.question(question, params).await.map_err(|end| anyhow!(end.message))? {
            Outcome::Done { json, .. } => Ok(json),
            Outcome::Failed { message, .. } => bail!(message),
            other => bail!("{question} has the answer {other:?}"),
        }
    }

    pub async fn pickers(&self) -> Result<Vec<RecordPicker>> {
        let (Running { node, .. }, _) = self.ready().await.map_err(|end| anyhow!(end.message))?;
        Ok(node.pickers.clone())
    }

    /// Lets this extension pick records. Whoever drops this stops the work on it.
    pub async fn pick(&self, extension: &str, params: &Value) -> Result<Value> {
        let (Running { sources, node }, _) = self.ready().await.map_err(|end| anyhow!(end.message))?;
        let Some(RecordPicker { extension, .. }) =
            node.pickers.iter().find(|picker| picker.extension.to_string() == extension)
        else {
            bail!("the extension {extension} does not pick records any more: it is off, gone or broken");
        };
        let is_ours = |source: &&Source| source.name == *extension && !source.is_built_in;
        let suspect = sources.iter().find(is_ours).map(|source| source.name.clone());
        match node.pick(extension, suspect, params).await {
            Ok(Outcome::Done { json, .. }) => Ok(json),
            Ok(Outcome::Failed { message, .. }) => bail!(message),
            Ok(other) => bail!("the extension {extension} has the answer {other:?}"),
            Err(End { suspect: Some(name), message }) => bail!("the extension {name} ended Node.js: {message}"),
            Err(End { suspect: None, message }) => bail!("Node.js ended: {message}"),
        }
    }

    /// The Node.js with the extensions as they are now, and the extensions that are not in it.
    async fn ready(&self) -> Result<(Running, Vec<Problem>), End> {
        let mut state = self.state.lock().await;
        loop {
            let (user, brought, built_in) = (self.extensions.clone(), self.brought.clone(), self.built_in.clone());
            let found = spawn_blocking(move || [find(&user, false), find(&brought, false), find(&built_in, true)]);
            let (mut sources, mut problems) = (Vec::new(), Vec::new());
            for (found, broken) in found.await.expect("no code panics while it looks for extensions") {
                sources.extend(found);
                problems.extend(broken);
            }
            let off = self.settings.get().extensions_off;
            let mut names = HashSet::new();
            sources.retain(|source| !off.contains(&source.name.to_string()) && names.insert(source.name.clone()));

            state.put_out_the_suspect();
            state.out.retain(|_, (source, _)| sources.contains(source));
            sources.retain(|source| !state.out.contains_key(&source.name));
            let out = state.out.values();
            problems.extend(out.map(|(source, reason)| Problem {
                extension: source.name.to_string(),
                message: format!("{reason}. It is off until one of its files changes"),
            }));

            if let Some(current) = state.current.clone().filter(|current| current.sources == sources) {
                if current.node.answers().await {
                    problems.extend(current.node.problems.iter().cloned());
                    return Ok((current, problems));
                }
                if state.put_out_the_suspect() {
                    continue;
                }
            }

            // Calls that still run keep the former one.
            state.current = None;
            match Node::start(&self.runner, &self.reach, &sources).await {
                Ok(node) => state.current = Some(Running { sources, node: Arc::new(node) }),
                Err(end) if state.put_out(&sources, &end) => {}
                Err(end) => return Err(end),
            }
        }
    }
}

impl State {
    /// The one that ended the current Node.js, if it ended. A built-in one loaded well, so it can work again.
    fn put_out_the_suspect(&mut self) -> bool {
        let Some(Running { sources, node }) = self.current.clone() else { return false };
        let ours: Vec<_> = sources.into_iter().filter(|source| !source.is_built_in).collect();
        node.end().is_some_and(|end| self.put_out(&ours, end))
    }

    /// Whether the end has a suspect that Node.js can start without.
    fn put_out(&mut self, sources: &[Source], end: &End) -> bool {
        let suspect =
            sources.iter().find(|source| end.suspect.as_ref().is_some_and(|name| *name == source.name.to_string()));
        let Some(source) = suspect else { return false };
        self.out.insert(source.name.clone(), (source.clone(), format!("it ended Node.js: {}", end.message)));
        true
    }
}

/// What the caller of a command learns when Node.js ended. `source`: its extension, if that is not a built-in one.
fn broken(command: &Command, source: Option<&Source>, end: End) -> Outcome {
    match end.suspect {
        Some(name) if name == command.extension.to_string() => {
            let message = format!("the extension {name} ended Node.js: {}", end.message);
            let folder = source.map(|source| format!(" in {}", source.folder.display())).unwrap_or_default();
            Outcome::failed("extension_failed", message, format!("it is off until its files{folder} change"))
        }
        Some(name) => {
            let message = format!("the extension {name} ended Node.js, and this command with it: {}", end.message);
            Outcome::failed("unavailable", message, "run the command again")
        }
        None => {
            let message = format!("Node.js ended before the command did: {}", end.message);
            Outcome::failed("unavailable", message, "run the command again")
        }
    }
}

fn replaced(argv: &[String]) -> Option<Outcome> {
    let (words, new) = REPLACED.iter().find(|(words, _)| argv.starts_with(&words.map(str::to_owned)))?;
    Some(Outcome::failed("usage", format!("`circus {}` is gone", words.join(" ")), format!("use `{new}`")))
}

/// The commands that begin with these words, for someone who does not know the rest.
fn group(commands: &[Command], argv: &[String]) -> Option<Outcome> {
    let words: Vec<_> = argv.iter().filter(|word| !NEEDS_NO_COMMAND.contains(&word.as_str())).collect();
    let is_in = |command: &&Command| {
        command.words.iter().zip(&words).filter(|(have, want)| have == *want).count() == words.len()
    };
    let rows: Vec<_> = commands
        .iter()
        .filter(is_in)
        .map(|command| format!("  circus {}  {}", command.usage, command.description))
        .collect();
    (!words.is_empty() && !rows.is_empty()).then(|| Outcome::Help(format!("Commands:\n{}\n", rows.join("\n"))))
}

impl Outcome {
    fn failed(kind: &str, message: impl Into<String>, hint: impl Into<String>) -> Self {
        Self::Failed { kind: kind.to_owned(), message: message.into(), hint: hint.into() }
    }
}
