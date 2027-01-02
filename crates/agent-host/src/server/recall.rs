//! Gives an agent the records that help with a message. A search on this machine takes the likely ones by words and by
//! meaning, and the decision model or the extension that the user chose picks from them. Without one, or when it fails, the
//! agent gets the nearest ones with the note that nobody checked them. Both models run in the extension of the memory.

use std::{
    collections::HashMap,
    fmt::{self, Debug, Formatter},
    sync::{
        Arc, OnceLock, Weak,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use futures_util::{FutureExt, future::BoxFuture};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio::{
    sync::{Notify, watch},
    time::{sleep, timeout},
};

use super::memory::Shared;
use crate::{
    connection::{Asked, Recall, Recalled},
    extensions::commands::{Commands, RecordPicker},
    history::Conversation,
    later::Hooks,
    list::{Caller, Chat},
    memory::{MAX_MOST, Meaning, Memory, OwnRules, Record, Rules},
    summaries::{NOBODY, Settings},
    waiting::waiting,
};

const EXTENSION: &str = "memory";
/// The type of the entry in a chat that its agent got records, or why it got none.
const ENTRY: &str = "memory_recall";
/// The agent works meanwhile, and the records come after one of its tools.
const LIMIT: Duration = Duration::from_secs(20);
/// On a busy computer the local model can need much longer, and the words alone find most records.
const MEANING_LIMIT: Duration = Duration::from_secs(3);
const CANDIDATES: usize = 100;
/// About two of three records that nobody checked are wrong, so there are only a few.
const UNCHECKED: usize = 5;
/// The ID of the choice without a decision model.
const COMPUTER: &str = "local";
/// Before the name of an extension that picks.
const OF_EXTENSION: &str = "extension:";
const WARNING: &str = "No decision model checked these records. They are only similar to the message, and many of them do not \
                       belong to it. Read one only if its summary fits the message.\n\n";
/// The beginning of a long message tells what it is about, and the end of a long answer is the nearest to the message.
const MAX_MESSAGE_CHARS: usize = 8000;
const MAX_REPLY_CHARS: usize = 4000;
/// A message must not wait for a long list of records.
const AT_ONCE: u32 = 16;
const TRY_AGAIN: Duration = Duration::from_secs(10 * 60);

pub struct Recaller {
    commands: Arc<Commands>,
    memory: Memory,
    hooks: Arc<Hooks>,
    /// The host starts the agents, and each agent has this.
    shared: OnceLock<Weak<Shared>>,
    /// Whether the local model is there and each record had its vector once.
    knows_meanings: AtomicBool,
    changed: Notify,
}

/// Who picks the records for a message.
#[derive(Clone)]
enum Picker {
    Computer,
    /// The ID of a decision model.
    Model(String),
    /// The name of an extension.
    Extension(String),
}

impl Picker {
    /// Nothing if the user wants no records. `model` is the choice in the settings.
    fn of(model: Option<&str>) -> Option<Self> {
        match model {
            None | Some(COMPUTER) => Some(Self::Computer),
            Some(NOBODY) => None,
            Some(chosen) => Some(match chosen.strip_prefix(OF_EXTENSION) {
                Some(extension) => Self::Extension(extension.to_owned()),
                None => Self::Model(chosen.to_owned()),
            }),
        }
    }

    fn id(&self) -> String {
        match self {
            Self::Computer => COMPUTER.to_owned(),
            Self::Model(model) => model.clone(),
            Self::Extension(extension) => format!("{OF_EXTENSION}{extension}"),
        }
    }
}

/// A record for the agent, with the score from 0 to 1 of the decision model or of an extension that gives one.
struct Picked {
    record: Record,
    score: Option<f64>,
}

/// What a search found, and what the chat shows about it.
#[derive(Default)]
struct Found {
    records: Vec<Picked>,
    is_unchecked: bool,
    /// Why the chosen decision model or extension did not pick them.
    reason: Option<String>,
    /// Why the search did not use the meaning.
    words_only: Option<String>,
    /// The milliseconds of each step.
    steps: Map<String, Value>,
}

impl Found {
    fn keep_time(&mut self, step: &str, start: Instant) {
        self.steps.insert(step.to_owned(), json!(start.elapsed().as_millis() as u64));
    }

    /// Nothing if there is nothing to tell.
    fn recalled(self) -> Option<Recalled> {
        let Self { records, is_unchecked, reason, words_only, steps } = self;
        if records.is_empty() {
            return reason.map(|reason| Recalled { text: None, entry: json!({ "failed": reason, "steps": steps }) });
        }
        let named =
            records.iter().map(|Picked { record, .. }| json!({ "number": record.number, "name": record.content.name }));
        let mut entry = json!({ "records": named.collect::<Vec<_>>(), "steps": steps });
        if is_unchecked {
            entry["isUnchecked"] = json!(true);
        }
        for (name, text) in [("reason", reason), ("wordsOnly", words_only)] {
            if let Some(text) = text {
                entry[name] = json!(text);
            }
        }
        let warning = if is_unchecked { WARNING } else { "" };
        Some(Recalled { text: Some(format!("{warning}{}", tell(&records))), entry })
    }
}

#[derive(Deserialize)]
struct Judged {
    /// The best first.
    records: Vec<Judgement>,
}

#[derive(Deserialize)]
struct Judgement {
    /// The number of the record.
    id: i64,
    score: Option<f64>,
}

#[derive(Deserialize)]
struct Meanings {
    vectors: Vec<Vec<f32>>,
}

impl Debug for Recaller {
    fn fmt(&self, formatter: &mut Formatter) -> fmt::Result {
        formatter.write_str("Recaller")
    }
}

impl Recall for Recaller {
    fn is_on(&self) -> bool {
        self.settings().is_some_and(|settings| {
            let own = settings.memory_projects.values().map(|own| &own.model);
            own.chain([&settings.memory_model]).any(|model| Picker::of(model.as_deref()).is_some())
        })
    }

    fn recall(&self, asked: Asked) -> BoxFuture<'_, Option<Recalled>> {
        async move {
            match self.find(asked).await {
                Ok(found) => found.recalled(),
                Err(error) => Some(Recalled { text: None, entry: json!({ "failed": format!("{error:#}") }) }),
            }
        }
        .boxed()
    }

    fn note(&self, chat: Chat, entry: Value) -> BoxFuture<'_, ()> {
        async move {
            let Some(shared) = self.shared() else { return };
            let kept = waiting(move || {
                shared.host().keep_entry(Conversation { agent: &chat.agent, session: &chat.session }, ENTRY, &entry)
            });
            if let Err(error) = kept.await {
                println!("A chat does not show the records that its agent got: {error:#}");
            }
        }
        .boxed()
    }
}

/// A step that is too slow fails.
async fn within<T>(limit: Duration, what: &str, step: impl Future<Output = Result<T>>) -> Result<T> {
    let done = timeout(limit, step).await;
    done.with_context(|| format!("{what} took longer than {} s", limit.as_secs()))?
}

/// The records as `circus memory search` prints them.
fn tell(records: &[Picked]) -> String {
    let line = |Picked { record, .. }: &Picked| {
        let content = &record.content;
        format!("m{} {} ({}): {}\n", record.number, content.name, content.date, content.summary)
    };
    records.iter().map(line).collect()
}

/// What a model can know of the records: not their texts.
fn tell_candidates(records: &[Record], catalogs: &HashMap<String, String>) -> Value {
    let one = |Record { number, content, .. }: &Record| {
        json!({
            "id": number, "name": content.name, "summary": content.summary, "kind": content.kind,
            "date": content.date, "catalog": catalogs.get(&content.catalog),
        })
    };
    records.iter().map(one).collect()
}

/// Those of the records that help, the best first.
fn choose_from(candidates: Vec<Record>, answer: Value) -> Result<Vec<Picked>> {
    let Judged { records } = serde_json::from_value(answer)?;
    let mut known: HashMap<_, _> = candidates.into_iter().map(|record| (record.number, record)).collect();
    let pick = |Judgement { id, score }| Some(Picked { record: known.remove(&id)?, score });
    Ok(records.into_iter().filter_map(pick).collect())
}

fn start_of(text: &str, limit: usize) -> &str {
    text.char_indices().nth(limit).map_or(text, |(end, _)| &text[..end])
}

fn end_of(text: &str, limit: usize) -> &str {
    text.char_indices().rev().nth(limit - 1).map_or(text, |(start, _)| &text[start..])
}

fn own_of<'a>(settings: &'a mut Settings, project: &str) -> Result<&'a mut OwnRules> {
    settings.memory_projects.get_mut(project).context("this project has no choice of its own any more")
}

impl Recaller {
    pub fn new(commands: Arc<Commands>, memory: Memory, hooks: Arc<Hooks>) -> Self {
        Self {
            commands,
            memory,
            hooks,
            shared: OnceLock::new(),
            knows_meanings: AtomicBool::new(false),
            changed: Notify::new(),
        }
    }

    pub(super) fn serve(&self, shared: &Arc<Shared>) {
        // The router is made once.
        let _ = self.shared.set(Arc::downgrade(shared));
        self.changed.notify_one();
    }

    /// A record changed.
    pub(super) fn look(&self) {
        self.changed.notify_one();
    }

    fn shared(&self) -> Option<Arc<Shared>> {
        self.shared.get()?.upgrade()
    }

    /// Nothing if the user turned the memory off.
    fn settings(&self) -> Option<Settings> {
        let settings = self.shared()?.settings().get();
        (!settings.extensions_off.iter().any(|name| name == EXTENSION)).then_some(settings)
    }

    /// Who picks the records for this caller, and how: as the nearest project with its own choice says, or as for all.
    async fn choice_of(&self, caller: &Caller) -> Result<(Option<Picker>, Rules)> {
        let Some(mut settings) = self.settings() else { return Ok((None, Rules::default())) };
        let shared = self.shared().context("the host ends")?;
        let caller = caller.clone();
        let around = waiting(move || shared.projects_around(&caller)).await?;
        let own = around.iter().find_map(|project| settings.memory_projects.remove(project));
        let OwnRules { model, rules } =
            own.unwrap_or(OwnRules { model: settings.memory_model, rules: settings.memory_rules });
        Ok((Picker::of(model.as_deref()), rules))
    }

    async fn is_on_for(&self, chat: Option<Chat>) -> Result<bool> {
        let shared = self.shared().context("the host ends")?;
        let is_general = shared.settings().get().memory_recall;
        let is_on = waiting(move || shared.recalls(chat.as_ref())).await?;
        if is_on && !is_general {
            // The user turned it on for this chat alone, and the list does not tell when.
            self.look();
        }
        Ok(is_on)
    }

    /// Starts the models before the message comes, because they need some seconds after a rest. A failure comes with the
    /// message.
    pub(super) async fn wake(self: Arc<Self>, chat: Option<Chat>) {
        // A new chat does not tell its project yet.
        let caller = chat.clone().map_or(Caller::Unknown, Caller::Agent);
        let Ok((Some(picker), _)) = self.choice_of(&caller).await else { return };
        let model = match picker {
            Picker::Computer | Picker::Extension(_) => None,
            Picker::Model(model) => Some(model),
        };
        if self.is_on_for(chat).await.unwrap_or(false) {
            let asked = json!({ "model": model, "isLocal": self.knows_meanings.load(Relaxed) });
            // The next message has the same failure, and the chat shows it there.
            let _ = self.commands.ask("memory/wake", &asked).await;
        }
    }

    async fn find(&self, Asked { chat, message, reply }: Asked) -> Result<Found> {
        let caller = Caller::Agent(chat.clone());
        let (Some(picker), rules) = self.choice_of(&caller).await? else { return Ok(Found::default()) };
        if !self.is_on_for(Some(chat)).await? {
            return Ok(Found::default());
        }
        self.search(caller, picker, rules, &message, &reply).await
    }

    /// The same for a message that nobody sent, also while the records are off.
    pub(super) async fn try_message(&self, message: &str, project: Option<String>) -> Result<Value> {
        let caller = project.map_or(Caller::Unknown, Caller::Inside);
        let (picker, rules) = self.choice_of(&caller).await?;
        let picker = picker.context("nothing picks records here")?;
        let Found { records, is_unchecked, reason, words_only, steps } =
            self.search(caller, picker, rules, message, "").await?;
        let records = records.iter().map(|Picked { record: Record { number, content, .. }, score }| {
            json!({ "number": number, "name": content.name, "summary": content.summary, "score": score })
        });
        Ok(json!({
            "records": records.collect::<Vec<_>>(), "isUnchecked": is_unchecked, "reason": reason,
            "wordsOnly": words_only, "steps": steps,
        }))
    }

    async fn search(&self, caller: Caller, picker: Picker, rules: Rules, message: &str, reply: &str) -> Result<Found> {
        let start = Instant::now();
        let shared = self.shared().context("the host ends")?;
        let mut found = Found::default();
        let message = start_of(message, MAX_MESSAGE_CHARS).to_owned();
        let meaning = within(MEANING_LIMIT, "the local model", self.meaning_of(&message)).await;
        let meaning = meaning.unwrap_or_else(|error| {
            found.words_only = Some(format!("{error:#}"));
            None
        });
        found.keep_time("meaning", start);

        if !matches!(picker, Picker::Computer) {
            let searched = Instant::now();
            let (shared, caller, words) = (shared.clone(), caller.clone(), message.clone());
            let (meaning, wanted) = (meaning.clone(), rules.clone());
            let (candidates, catalogs) = waiting(move || {
                let found = shared.candidates(&caller, &words, meaning.as_ref(), &wanted, CANDIDATES)?;
                anyhow::Ok((found, shared.catalog_names()?))
            })
            .await?;
            found.keep_time("search", searched);
            if candidates.is_empty() {
                return Ok(found);
            }
            let asked = Instant::now();
            let rest = LIMIT.saturating_sub(start.elapsed());
            let mut question = json!({
                "message": message, "reply": end_of(reply, MAX_REPLY_CHARS),
                "records": tell_candidates(&candidates, &catalogs),
                "most": rules.most, "strictness": rules.strictness, "wishes": rules.wishes,
            });
            let (step, answer) = match &picker {
                Picker::Extension(extension) => {
                    let answer = self.commands.pick(extension, &question);
                    ("extension", within(rest, &format!("the extension {extension}"), answer).await)
                }
                Picker::Model(_) | Picker::Computer => {
                    question["model"] = json!(picker.id());
                    ("decision", within(rest, "the decision model", self.commands.ask("memory/judge", &question)).await)
                }
            };
            found.keep_time(step, asked);
            match answer.and_then(|answer| choose_from(candidates, answer)) {
                Ok(records) => {
                    found.records = records.into_iter().take(rules.most).collect();
                    return Ok(found);
                }
                Err(error) => found.reason = Some(format!("{error:#}")),
            }
        }
        let searched = Instant::now();
        found.is_unchecked = true;
        let most = rules.most.min(UNCHECKED);
        let near = waiting(move || shared.likely(&caller, &message, meaning.as_ref(), &rules, most)).await?;
        found.records = near.into_iter().map(|record| Picked { record, score: None }).collect();
        found.keep_time("nearest", searched);
        Ok(found)
    }

    /// Nothing until the local model is there.
    async fn meaning_of(&self, message: &str) -> Result<Option<Meaning>> {
        if !self.knows_meanings.load(Relaxed) {
            return Ok(None);
        }
        let mut meanings = self.meanings(&json!({ "texts": [message], "isMessage": true })).await?;
        Ok(meanings.pop())
    }

    async fn meanings(&self, asked: &Value) -> Result<Vec<Meaning>> {
        let Meanings { vectors } = serde_json::from_value(self.commands.ask("memory/meanings", asked).await?)?;
        Ok(vectors.iter().map(|vector| Meaning::new(vector)).collect())
    }

    /// Gives each record its vector, while agents get records by themselves. The first time, this brings the local model to
    /// the machine.
    pub async fn keep_meanings(self: Arc<Self>, mut settings: watch::Receiver<Settings>) {
        loop {
            let added = self.add_meanings().await;
            if let Err(error) = &added {
                println!("The memory does not know the meaning of new records: {error:#}");
            }
            tokio::select! {
                () = self.changed.notified() => {}
                // The user can choose a model or turn the memory on again.
                Ok(()) = settings.changed() => {}
                () = sleep(TRY_AGAIN), if added.is_err() => {}
            }
        }
    }

    async fn needs_meanings(&self) -> Result<bool> {
        let Some(shared) = self.shared().filter(|_| self.is_on()) else { return Ok(false) };
        waiting(move || shared.recalls_anywhere()).await
    }

    async fn add_meanings(&self) -> Result<()> {
        if !self.needs_meanings().await? {
            let hooks = self.hooks.clone();
            waiting(move || hooks.codex.remove()).await?;
            return Ok(());
        }
        let memory = self.memory.clone();
        if !waiting(move || memory.has_records()).await? {
            return Ok(());
        }
        self.commands.ask("memory/prepare", &json!({})).await?;
        // The user can turn it off meanwhile.
        while self.needs_meanings().await? {
            let memory = self.memory.clone();
            let records = waiting(move || memory.without_meaning(AT_ONCE)).await?;
            if records.is_empty() {
                self.knows_meanings.store(true, Relaxed);
                return Ok(());
            }
            let text = |Record { content, .. }: &Record| format!("{}. {}", content.name, content.summary);
            let texts: Vec<_> = records.iter().map(text).collect();
            let meanings = self.meanings(&json!({ "texts": texts, "isMessage": false })).await?;
            ensure!(meanings.len() == records.len(), "the local model gave {} vectors", meanings.len());
            let (memory, known) = (self.memory.clone(), records.into_iter().zip(meanings).collect::<Vec<_>>());
            waiting(move || memory.keep_meanings(&known)).await?;
        }
        Ok(())
    }

    /// What can pick the records, what the user chose, and how far the local model is.
    pub(super) async fn tell(&self) -> Result<Value> {
        let mut told = self.commands.ask("memory/models", &json!({})).await?;
        let models = told["models"].as_array_mut().context("the memory told no models")?;
        let computer = json!({ "id": COMPUTER, "name": "This computer", "by": "no decision model", "isReady": true });
        models.insert(0, computer);
        models.extend(self.commands.pickers().await?.into_iter().map(|RecordPicker { extension, name, description, uses }| {
            json!({
                "id": format!("{OF_EXTENSION}{extension}"), "name": name, "by": format!("the extension {extension}"),
                "isReady": true, "extension": { "name": extension, "about": description, "uses": uses },
            })
        }));
        let settings = self.shared().context("the host ends")?.settings().get();
        let is_off = self.settings().is_none();
        let chosen =
            |model: &Option<String>| Picker::of(model.as_deref()).filter(|_| !is_off).map(|picker| picker.id());
        let own = settings.memory_projects.iter();
        let own = own.map(|(id, own)| (id.clone(), json!({ "chosen": chosen(&own.model), "rules": own.rules })));
        told["chosen"] = json!(chosen(&settings.memory_model));
        told["rules"] = json!(settings.memory_rules);
        told["projects"] = Value::Object(own.collect());
        Ok(told)
    }

    /// Only a model that answers and an extension that is there can be chosen. Without an ID, no agent gets records by
    /// itself. With a project, the choice is for this one, which must have its own.
    pub(super) async fn choose(&self, model: Option<String>, project: Option<&str>) -> Result<()> {
        match model.as_deref().and_then(|model| Picker::of(Some(model))) {
            Some(Picker::Model(model)) => {
                self.commands.ask("memory/try", &json!({ "model": model })).await?;
            }
            Some(Picker::Extension(extension)) => {
                let pickers = self.commands.pickers().await?;
                let is_there = pickers.iter().any(|picker| picker.extension.to_string() == extension);
                ensure!(is_there, "no extension {extension} picks records");
            }
            Some(Picker::Computer) | None => {}
        }
        let model = Some(model.unwrap_or_else(|| NOBODY.to_owned()));
        self.change(|settings| match project {
            None => {
                settings.memory_model = model;
                Ok(())
            }
            Some(project) => {
                own_of(settings, project)?.model = model;
                Ok(())
            }
        })
    }

    fn change(&self, change: impl FnOnce(&mut Settings) -> Result<()>) -> Result<()> {
        let shared = self.shared().context("the host ends")?;
        let mut settings = shared.settings().get();
        change(&mut settings)?;
        shared.settings().set(settings)
    }

    pub(super) fn change_rules(&self, project: Option<&str>, rules: Rules) -> Result<()> {
        ensure!((1..=MAX_MOST).contains(&rules.most), "an agent can get 1 to {MAX_MOST} records for a message");
        self.change(|settings| {
            match project {
                None => settings.memory_rules = rules,
                Some(project) => own_of(settings, project)?.rules = rules,
            }
            Ok(())
        })
    }

    /// The own choice of a project begins as the one for all projects.
    pub(super) fn choose_own(&self, project: String, is_own: bool) -> Result<()> {
        self.change(|settings| {
            if is_own {
                let (model, rules) = (settings.memory_model.clone(), settings.memory_rules.clone());
                settings.memory_projects.entry(project).or_insert(OwnRules { model, rules });
            } else {
                settings.memory_projects.remove(&project);
            }
            Ok(())
        })
    }

    /// Adds a decision model of the user or changes one.
    pub(super) async fn save_model(&self, draft: &Value) -> Result<Value> {
        self.commands.ask("memory/save", draft).await
    }

    /// Without the chosen model, this computer picks the records.
    pub(super) async fn remove_model(&self, id: &str) -> Result<()> {
        self.commands.ask("memory/remove", &json!({ "id": id })).await?;
        self.change(|settings| {
            let own = settings.memory_projects.values_mut().map(|own| &mut own.model);
            for model in own.chain([&mut settings.memory_model]).filter(|model| model.as_deref() == Some(id)) {
                *model = Some(COMPUTER.to_owned());
            }
            Ok(())
        })
    }

    pub(super) async fn set_key(&self, service: &str, key: Option<&str>) -> Result<()> {
        self.commands.ask("memory/key", &json!({ "service": service, "key": key })).await?;
        Ok(())
    }
}
