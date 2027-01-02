//! An agent that speaks ACP. Each session has its own process, so the end of one leaves the others alone. For the
//! interface, all of them are one ACP v2 agent.
//!
//! One more process has no session. It answers everything that belongs to no session, such as the list of the stored
//! ones, and ends with the host.

mod dialect;
mod facts;
mod login;
mod member;
mod members;
pub mod observer;

use std::{
    fs,
    path::Path,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
    },
};

use anyhow::{Context, Result};
use futures_util::future;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use uuid::Uuid;

pub use self::login::without_secrets;
use self::{
    login::Logins,
    member::{Member, Purpose},
    members::Members,
};
use crate::{
    agent_process::{self, Started},
    agents::{AgentSpec, Program},
    clowns::{self, CLOWN, FOLLOWS, Opening},
    codemode::Toolset,
    convert::{
        LETTER, folder_of, notice,
        opening::OpeningLocks,
        sink::{Failure, Outcome, Sink, Told},
    },
    extensions::Switches,
    instructions::{self, Origin, Part},
    journal::AgentLog,
    list::Chat,
    summaries::SettingsFile,
    waiting::waiting,
};

/// Takes ACP v2 messages of the interface and sends the ones of the agent to the sink.
pub struct AcpAgent {
    shared: Arc<Shared>,
    alive: AtomicBool,
}

struct Shared {
    agent: AgentSpec,
    log: AgentLog,
    sink: Sink,
    switches: Switches,
    settings: Arc<SettingsFile>,
    members: Arc<Members>,
    /// The process without a session.
    lobby: tokio::sync::Mutex<Arc<Member>>,
    /// The parameters of `initialize`. Each process gets the same ones.
    hello: Mutex<Value>,
    opening: OpeningLocks,
    logins: Logins,
}

impl AcpAgent {
    /// Starts the process without a session.
    pub fn start(
        agent: &AgentSpec,
        log: AgentLog,
        sender: mpsc::UnboundedSender<Told>,
        settings: Arc<SettingsFile>,
    ) -> Result<Self> {
        let (sink, members) = (Sink::new(sender), Arc::new(Members::default()));
        let started =
            agent_process::start_child(&agent.command, agent.lobby_folder().as_deref(), &agent.environment(), &log)?;
        let lobby = Member::new(agent, None, started, log.clone(), sink.clone(), members.clone());
        Ok(Self {
            shared: Arc::new(Shared {
                agent: agent.clone(),
                log,
                sink,
                switches: Switches::new(agent.extensions.clone(), settings.clone()),
                settings,
                members,
                lobby: tokio::sync::Mutex::new(lobby),
                hello: Mutex::default(),
                opening: OpeningLocks::default(),
                logins: Logins::default(),
            }),
            alive: AtomicBool::new(true),
        })
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }

    /// `cause` is the journal line of the message.
    pub fn receive(&self, message: Value, cause: Option<usize>) {
        self.shared.receive(message, cause);
    }

    /// The interface learns from the answer to `initialize` how the user can log in.
    pub fn offer_logins(&self, message: &mut Value) {
        // The login in a terminal of an agent of the user can want a terminal, and nobody sees here what it prints.
        if self.shared.agent.registered.is_none() {
            self.shared.logins.offer(message);
        }
    }

    /// What fills the context of an open session. `None` if only its total is known.
    pub async fn context(&self, session: &str) -> Result<Option<Value>> {
        let Some(source) = self.shared.agent.context.clone() else {
            return Ok(None);
        };
        if self.shared.members.of_session(session).is_none() {
            return Ok(None);
        }
        let session = session.to_owned();
        let report = waiting(move || source.read(&session)).await?;
        Ok(report.map(serde_json::to_value).transpose()?)
    }

    /// Nothing if the session has no process.
    pub fn has_record_hook(&self, session: &str) -> Option<bool> {
        Some(self.shared.members.of_session(session)?.has_record_hook())
    }

    pub async fn stop(&self) {
        self.alive.store(false, Ordering::Release);
        self.shared.logins.stop();
        let members = self.shared.members.all();
        future::join_all(members.iter().map(|member| member.stop())).await;
    }

    /// Stops only the processes that the next host cannot find.
    pub async fn leave(&self) {
        self.alive.store(false, Ordering::Release);
        self.shared.logins.stop();
        let members = self.shared.members.all().into_iter();
        let (left, ended): (Vec<_>, Vec<_>) = members.partition(|member| member.outlives_host());
        for member in left {
            member.leave();
        }
        future::join_all(ended.iter().map(|member| member.stop())).await;
    }
}

impl Shared {
    fn receive(self: &Arc<Self>, message: Value, cause: Option<usize>) {
        let Some(method) = message["method"].as_str() else {
            let mut members = self.members.all().into_iter();
            if !members.any(|member| member.answer(&message, cause)) {
                self.log.note(format!("Nobody waits for the answer {}", message["id"]));
            }
            return;
        };
        match method {
            "$/cancel_request" => {
                if self.logins.cancel(&message["params"]["requestId"]) {
                    return;
                }
                // A request with an answer needs no cancellation any more.
                let mut members = self.members.all().into_iter();
                members.any(|member| member.cancel_request(&message, cause));
            }
            "initialize" => {
                *self.hello() = message["params"].clone();
                self.handle(message, cause);
            }
            "session/new" | "session/fork" | "session/resume" => self.handle(message, cause),
            "session/close" | "session/delete" if !self.is_of_subagent(session_of(&message)) => {
                self.handle(message, cause);
            }
            _ if message["params"]["sessionId"].is_string() => self.pass_on(&message, cause),
            _ => self.handle(message, cause),
        }
    }

    fn is_of_subagent(&self, session: &str) -> bool {
        let member = self.members.of_session(session);
        member.is_some_and(|member| !member.is_of(session))
    }

    /// Passes a message to its session at once, so that the messages keep their order.
    fn pass_on(&self, message: &Value, cause: Option<usize>) {
        let session = session_of(message);
        if message["method"] == "session/prompt"
            && let Err(error) = self.write_instructions()
        {
            self.log.note(format!("{} works with its former instructions: {error:#}", self.agent.name));
        }
        if let Some(member) = self.members.of_session(session) {
            let id = message["id"].as_str().unwrap_or_default();
            let purpose = match id.strip_prefix(LETTER) {
                Some(letter) => Purpose::Letter(letter.to_owned()),
                None => Purpose::Interface,
            };
            member.forward(message, cause, purpose);
        } else if let Some(id) = message.get("id") {
            self.sink.answer(id, Err(Failure::no_session(session)));
        }
    }

    /// Handles a message that can start a process.
    fn handle(self: &Arc<Self>, message: Value, cause: Option<usize>) {
        let agent = self.clone();
        tokio::spawn(async move {
            let handled = match message["method"].as_str().unwrap_or_default() {
                "session/new" | "session/fork" => agent.open_new(&message, cause).await,
                "session/resume" => agent.resume(&message, cause).await,
                "session/close" | "session/delete" => agent.close(&message, cause).await,
                "auth/login" => agent.log_in(&message, cause).await,
                "quota/status" => agent.ask_for_limits(&message, cause).await,
                _ => agent.ask_lobby(&message, cause).await,
            };
            if let Err(failure) = handled
                && let Some(id) = message.get("id")
            {
                agent.sink.answer(id, Err(failure));
            }
        });
    }

    /// The agent names the session only in its answer. Until then, the process has a key of its own.
    async fn open_new(&self, message: &Value, cause: Option<usize>) -> Result<(), Failure> {
        let key = Uuid::now_v7().to_string();
        let member = self.start_process(&key, &message["params"]).await?;
        member.open(self.instruct(&member, None, message).await, cause);
        Ok(())
    }

    async fn resume(&self, message: &Value, cause: Option<usize>) -> Result<(), Failure> {
        let session = session_of(message);
        let _opening = self.opening.lock(session).await;
        self.agent.resumes_after_others(session, &message["params"]).await?;
        if let Some(member) = self.members.of_session(session) {
            member.open(without_ours(message), cause);
            return Ok(());
        }
        let member = self.start_process(session, &message["params"]).await?;
        let message = self.instruct(&member, Some(session), message).await;
        // From now on the session gets its messages, and the first one has to open it. So nothing waits in between.
        self.members.learn_session(session, &member);
        member.open(message, cause);
        Ok(())
    }

    /// Adds the instructions of the extensions to a request that opens a session. A process that already works keeps
    /// the ones from its start, because Codex refuses others during a turn.
    async fn instruct(&self, member: &Member, session: Option<&str>, message: &Value) -> Value {
        let params = &message["params"];
        let outfit = self.agent.outfit_of_clown(session, params).await;
        let (clown, far_home) = outfit.map(|outfit| (outfit.instructions, outfit.far_home)).unzip();
        let mut message = without_ours(message);
        if let Some(home) = far_home.flatten()
            && member.takes_folders()
        {
            message["params"]["additionalDirectories"] = json!([home]);
        }
        let takes_instructions = member.takes_instructions() && !self.agent.hears_all_in_messages();
        if session.is_none()
            && let Some(clowns) = &self.agent.clowns
        {
            // A fork keeps the instructions of its source.
            let is_new = message["method"] == "session/new" && takes_instructions;
            let opening = Opening::new(params, clown.as_deref().filter(|_| is_new));
            clowns.opens(&self.agent.id, &message["id"], opening);
        }
        let parts = self.instructions_for(session, params).await;
        if session.is_none()
            && let Some(instructions) = &self.agent.instructions
        {
            // See above. Without the capability, all of them come with the first message.
            let is_new = message["method"] == "session/new";
            let began = is_new.then_some(if takes_instructions { &*parts } else { &[] });
            if let Err(error) = instructions.opens(&self.agent.id, &message["id"], params, began) {
                self.log.note(format!("The instructions of a new chat can come twice: {error:#}"));
            }
        }
        let for_projects = instructions::for_projects(&parts);
        let switches = self.switches.telling(clowns::NAME, clown).within(move || for_projects.clone());
        if takes_instructions && let Some(text) = switches.instructions() {
            let content = json!([{ "type": "text", "text": text }]);
            message["params"]["systemPrompt"] = json!({ "mode": "append", "content": content });
        }
        message
    }

    /// Without them the agent still works.
    async fn instructions_for(&self, session: Option<&str>, params: &Value) -> Vec<Part> {
        let Some(instructions) = self.agent.instructions.clone() else { return Vec::new() };
        let agent = self.agent.id.clone();
        let (is_known, params) = (session.is_some(), params.clone());
        let found = waiting(move || {
            // A fork begins in the projects of its source.
            let chat = params["sessionId"].as_str().map(|session| Chat { agent, session: session.to_owned() });
            if let Some(chat) = chat.as_ref().filter(|_| is_known) {
                instructions.opened(&chat.agent, &chat.session, &params)?;
            }
            instructions.for_chat(chat.as_ref(), chat.is_none().then(|| Origin::new(&params)).as_ref())
        });
        found.await.unwrap_or_else(|error| {
            self.log.note(format!("{} gets no instructions of its project: {error:#}", self.agent.name));
            Vec::new()
        })
    }

    /// Ends the process of the session, also one that a former host left.
    async fn close(&self, message: &Value, cause: Option<usize>) -> Result<(), Failure> {
        let session = session_of(message);
        let _opening = self.opening.lock(session).await;
        self.agent.hand_over(&message["params"]).await?;
        if let Some(member) = self.members.of_session(session) {
            member.close(session, cause).await;
        } else if let Some(keepers) = &self.agent.keepers {
            keepers.close(session).await?;
        }

        if message["method"] == "session/delete" {
            return self.ask_lobby(message, cause).await;
        }
        // A session without a process is closed already.
        let result = json!({});
        self.sink.answer(&message["id"], Ok(Outcome { result, cause }));
        Ok(())
    }

    async fn log_in(&self, message: &Value, cause: Option<usize>) -> Result<(), Failure> {
        let Some(outcome) = self.logins.run(&self.agent, message).await else {
            return self.ask_lobby(message, cause).await;
        };
        self.sink.answer(&message["id"], Ok(Outcome { cause, ..outcome? }));
        // The process without a session did not see the login, and every chat of the agent waits for it.
        let status = json!({ "state": "authenticated" });
        self.sink.send(json!({ "jsonrpc": "2.0", "method": "auth/status_update", "params": status }), cause);
        Ok(())
    }

    /// The limits belong to no session, but Claude Code can read them only in a process with one.
    async fn ask_for_limits(&self, message: &Value, cause: Option<usize>) -> Result<(), Failure> {
        let Some(member) = self.members.newest_open() else {
            return self.ask_lobby(message, cause).await;
        };
        member.forward(message, cause, Purpose::Interface);
        Ok(())
    }

    async fn ask_lobby(&self, message: &Value, cause: Option<usize>) -> Result<(), Failure> {
        let mut lobby = self.lobby.lock().await;
        if !lobby.is_alive() {
            let (command, folder) = (&self.agent.command, self.agent.lobby_folder());
            let started = agent_process::start_child(command, folder.as_deref(), &self.agent.environment(), &self.log)?;
            *lobby = self.add(None, started);
        }
        if message["method"] != "initialize" {
            let hello = self.hello().clone();
            lobby.initialize(&hello).await?;
        }
        lobby.forward(message, cause, Purpose::Interface);
        Ok(())
    }

    /// Finds the process with this name or starts one, ready for its first request.
    async fn start_process(&self, name: &str, params: &Value) -> Result<Arc<Member>, Failure> {
        let folder = folder_of(params)?;
        let member = self.open_process(name, &folder).await?;
        let hello = self.hello().clone();
        if let Err(failure) = member.initialize(&hello).await {
            member.stop().await;
            return Err(failure);
        }
        Ok(member)
    }

    async fn open_process(&self, name: &str, folder: &Path) -> Result<Arc<Member>> {
        let keepers = self.agent.keepers.as_ref();
        if let Some(found) = agent_process::find(keepers, name, &self.log).await? {
            return Ok(self.add(Some(name), found));
        }
        let toolset = self.choose_toolset(folder).await;
        let failure = toolset.as_ref().err().map(|error| format!("{error:#}"));
        let mut toolset = toolset.unwrap_or_default();
        if let Some(agent) = &self.agent.registered {
            toolset.environment.extend(agent.registration.env.clone());
        }
        if let Err(error) = self.instruct_by_file(&mut toolset) {
            self.log.note(format!("{} gets no instructions of the extensions: {error:#}", self.agent.name));
        }
        if let Some(hooks) = &self.agent.hooks
            && let Err(error) = hooks.add_to(&self.agent.id, &mut toolset)
        {
            self.log.note(format!("{} gets no records after its tools: {error:#}", self.agent.name));
        }
        let mut program = Program { toolset, ..self.agent.program(&[], folder) };
        self.trust_hook(&mut program).await;
        let member = self.add(Some(name), agent_process::start(keepers, name, &program, &self.log).await?);
        if let Some(failure) = failure {
            let title = format!("{} works with its own tools", self.agent.name);
            member.tell_when_open(notice("warning", &title, Some(&failure)));
        }
        Ok(member)
    }

    /// Codex reads this when it starts. It runs a hook only after somebody trusts it.
    async fn trust_hook(&self, program: &mut Program) {
        let is_wanted = self.agent.id == "codex" && self.agent.recall.as_ref().is_some_and(|recall| recall.is_on());
        let Some(hooks) = self.agent.hooks.as_ref().filter(|_| is_wanted) else { return };
        match hooks.codex.give(program, &hooks.codex_command()).await {
            Ok(()) => program.toolset.has_record_hook = true,
            Err(error) => self.log.note(format!("Codex does not run the hook for the records: {error:#}")),
        }
    }

    /// An error means that the user wants codemode and it does not work.
    async fn choose_toolset(&self, folder: &Path) -> Result<Toolset> {
        match &self.agent.codemode {
            Some(codemode) if self.settings.get().codemode_agents.contains(&self.agent.id) => {
                codemode.toolset(folder, &self.log).await
            }
            _ => Ok(Toolset::default()),
        }
    }

    fn instruct_by_file(&self, toolset: &mut Toolset) -> Result<()> {
        match self.write_instructions()? {
            Some(file) => toolset.add_settings("OPENCODE_CONFIG_CONTENT", &json!({ "instructions": [file] })),
            None => Ok(()),
        }
    }

    /// All sessions share the file, and OpenCode reads it before each turn. Nothing if the agent needs no file.
    fn write_instructions(&self) -> Result<Option<&Path>> {
        let Some(file) = self.agent.instructions_file.as_deref() else { return Ok(None) };
        let text = self.switches.instructions().unwrap_or_default();
        if fs::read_to_string(file).ok().as_ref() != Some(&text) {
            fs::write(file, &text).with_context(|| format!("write {}", file.display()))?;
        }
        Ok((!text.is_empty()).then_some(file))
    }

    fn add(&self, name: Option<&str>, started: Started) -> Arc<Member> {
        Member::new(&self.agent, name, started, self.log.clone(), self.sink.clone(), self.members.clone())
    }

    fn hello(&self) -> MutexGuard<'_, Value> {
        self.hello.lock().expect("no code panics while it holds the parameters")
    }
}

/// The request without what is only for the host.
fn without_ours(message: &Value) -> Value {
    let mut message = message.clone();
    if let Some(meta) = message["params"]["_meta"].as_object_mut() {
        meta.remove(CLOWN);
        meta.remove(FOLLOWS);
        meta.remove(instructions::PROJECT);
    }
    message
}

fn session_of(message: &Value) -> &str {
    message["params"]["sessionId"].as_str().unwrap_or_default()
}
