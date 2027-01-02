//! The memory that all chats share, through the requests of `circus memory` and of the windows.

mod common;

use std::{collections::HashSet, fs, io::Write, net::SocketAddr, process::Command, sync::Arc, time::Duration};

use agent_host::{
    agents::Protocol,
    clowns::{CLOWNS, Clown, Clowns},
    extensions::{
        Extensions,
        commands::{Commands, Reach},
    },
    history::{Conversation, Item, Store},
    journal::Journal,
    later::Hooks,
    list::{Chat, List, Reads},
    memory::{MEMORY, Memory},
    routines::ROUTINES,
    schema::Schema,
    server::{self, Host, recall::Recaller},
    summaries::{Settings, SettingsFile},
    work::{Topic, Work},
};
use serde_json::{Value, json};
use tokio::{
    net::TcpListener,
    time::{sleep, timeout},
};

use common::{ask, exchange, hosts::Hosts, records, update};

const TOPICS: &[Topic] = &[MEMORY, CLOWNS, ROUTINES];
/// Stands for the models: an animal has another meaning than the rest, and all records about the shop help with a message.
const MODELS: &str = "
    import { appendFileSync, existsSync, readFileSync } from 'node:fs';
    import { setTimeout as sleep } from 'node:timers/promises';
    export default (core: any) => {
      // What reaches a model.
      const log = (text: string) => appendFileSync(new URL('../../asked.log', import.meta.url), text + '\\n');
      core.answer('wake', ({ isLocal }) => log(`wake ${isLocal}`));
      const answered = new URL('../../answered.log', import.meta.url);
      const mayAnswer = (message: string) => existsSync(answered) && readFileSync(answered, 'utf8').includes(message);
      const until = (signal: AbortSignal) =>
        new Promise((_, reject) => signal.addEventListener('abort', () => reject(signal.reason)));
      core.answer('try', ({ model }) => { if (model !== 'good') throw new Error('no such model'); });
      core.answer('models', () => ({ models: [] }));
      core.answer('remove', () => {});
      core.answer('prepare', () => {});
      core.answer('meanings', ({ texts }, signal) => {
        log(texts.join());
        if (texts[0].includes('heavy')) return until(signal);
        return { vectors: texts.map((text) => (/cat|animal/.test(text) ? [1, 0] : [0, 1])) };
      });
      core.answer('judge', async ({ message, reply, records, strictness, wishes }, signal) => {
        log(`judge ${message}`);
        if (wishes) log(`${strictness}: ${wishes} ${records.map(({ kind, catalog }) => `${kind} in ${catalog}`)}`);
        while (!mayAnswer(message)) await sleep(10, undefined, { signal });
        if (message.includes('slow')) return until(signal).finally(() => log(`stopped: ${message}`));
        if (message.includes('broken')) throw Object.assign(new Error('the service is down'), { kind: 'service_failed' });
        log(`answered ${message}`);
        const wanted = message.includes('animal') ? /cat/ : message.includes('reply') ? new RegExp(reply) : /shop/;
        const helpful = records.filter(({ summary }) => wanted.test(summary));
        return { records: helpful.map(({ id }, at) => ({ id, score: 1 - at / 10 })) };
      });
    };";
const PATIENCE: Duration = Duration::from_secs(20);
/// A search of the fake models is over after this time.
const MOMENT: Duration = Duration::from_millis(400);

/// A core with these projects, and an agent that can move between them:
/// ```text
/// shop
///   web
/// garden
/// diary (private)
/// ```
struct Core {
    /// Its folder goes away with it.
    _hosts: Hosts,
    settings: Arc<SettingsFile>,
    store: Arc<Store>,
    list: Arc<List>,
    journal: Arc<Journal>,
    work: Arc<Work>,
    clowns: Arc<Clowns>,
    address: SocketAddr,
    own: String,
    terminal: String,
}

impl Core {
    async fn start(name: &'static str) -> Self {
        Self::start_with(name, true).await
    }

    async fn start_with(name: &'static str, has_hook: bool) -> Self {
        let hosts = Hosts::new(name, Protocol::PiRpc, "fake-pi.mjs");
        let folder = hosts.folder().join("host");
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let settings = Arc::new(SettingsFile::open(&folder.join("settings.json")).unwrap());
        let store = Arc::new(Store::open(&folder.join("history.sqlite")).unwrap());
        let list = Arc::new(List::new(folder.join("list.sqlite")));
        let journal = Arc::new(Journal::create(&folder.join("journal")).unwrap());
        let work = Arc::new(Work::new(folder.join("work.sqlite"), TOPICS, journal.clone()));
        let schema = Arc::new(Schema::pinned());
        fs::create_dir_all(folder.join("extensions/memory")).unwrap();
        fs::write(folder.join("extensions/memory/core.ts"), MODELS).unwrap();
        let reach = Reach { core: folder.join("circus"), host: folder.join("host.sock") };
        let commands = Commands::open_in(folder.join("extensions"), &folder, settings.clone(), reach).unwrap();
        let memory = Memory::new(work.clone());
        let hooks = Arc::new(Hooks::open("circus", &folder.join("host.sock"), &folder).unwrap());
        let recaller = Arc::new(Recaller::new(Arc::new(commands), memory.clone(), hooks.clone()));
        let agent = hosts.agent().with_recall(recaller.clone());
        let agents = vec![if has_hook { agent.with_hooks(hooks) } else { agent }];
        let host = Host::new(agents, Extensions::default(), journal.clone(), schema, store.clone(), settings.clone());
        let host = Arc::new(host);
        let clowns = Arc::new(Clowns::new(work.clone(), folder.join("clowns")));
        tokio::spawn(recaller.clone().keep_meanings(settings.follow()));
        let router = server::router(host.clone())
            .merge(server::history::router(host.clone(), list.clone(), clowns.clone()))
            .merge(server::memory::router(host, list.clone(), clowns.clone(), memory, recaller, &folder));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, server::service(router)).await });

        let wanted = json!({ "folder": folder, "agent": "fake" }).to_string();
        let chat: Value = serde_json::from_str(&ask(address, "POST", "/helpers", &wanted).await).unwrap();
        let text = |name: &str| chat[name].as_str().unwrap().to_owned();
        let (own, terminal) = (text("session"), text("terminal"));
        let core = Self { _hosts: hosts, settings, store, list, journal, work, clowns, address, own, terminal };
        for (project, parent, fields) in [
            ("shop", None, json!({})),
            ("web", Some("shop"), json!({})),
            ("garden", None, json!({})),
            ("diary", None, json!({ "private": true })),
        ] {
            let mut fields = fields;
            fields["name"] = json!(project);
            core.change(&json!({ "op": "add", "id": project, "kind": "project", "parent": parent, "fields": fields }));
        }
        let identity = json!(["", "fake", core.own]).to_string();
        let fields = json!({ "name": "Checkout" });
        core.change(&json!({ "op": "add", "id": "own", "kind": "chat", "parent": "shop", "identity": identity, "fields": fields }));
        core
    }

    fn change(&self, change: &Value) {
        let operation = json!({ "id": uuid::Uuid::now_v7().to_string(), "name": "test", "changes": [change] });
        let answer = self.list.change(serde_json::from_value(operation).unwrap()).unwrap();
        assert_eq!(answer.result["results"][0].get("skipped"), None);
    }

    /// The agent works in this project now.
    fn go(&self, project: Option<&str>) {
        self.change(&json!({ "op": "move", "id": "own", "parent": project }));
    }

    fn new_clown(&self, name: &str) -> Clown {
        self.clowns.create(serde_json::from_value(json!({ "name": name, "agent": "fake" })).unwrap()).unwrap()
    }

    fn new_clown_in(&self, name: &str, project: &str) -> Clown {
        let wanted = json!({ "name": name, "agent": "fake", "project": project, "works_in": "/work" });
        self.clowns.create(serde_json::from_value(wanted).unwrap()).unwrap()
    }

    /// Changes the clown as a window does.
    fn set(&self, clown: &mut Clown, changes: Value) {
        let Value::Object(changes) = changes else { panic!("no changes") };
        *clown = self.clowns.change(&clown.id, clown.version, changes).unwrap();
    }

    /// The agent is this clown from now on, and none of the others.
    fn be(&self, clown: &mut Clown) {
        for mut other in self.clowns.list().unwrap() {
            self.set(&mut other, json!({ "session": null }));
            if other.id == clown.id {
                *clown = other;
            }
        }
        self.set(clown, json!({ "session": self.own }));
    }

    async fn post(&self, path: &str, mut request: Value) -> Result<Value, String> {
        request["terminal"] = json!(self.terminal);
        let answer = ask(self.address, "POST", &format!("/memory/{path}"), &request.to_string()).await;
        serde_json::from_str(&answer).map_err(|_| answer)
    }

    async fn get(&self, path: &str) -> Value {
        serde_json::from_str(&ask(self.address, "GET", path, "").await).unwrap()
    }

    /// Stores a record in the catalog `notes` and gives it as the target of a change.
    async fn add(&self, name: &str, more: Value) -> Value {
        let mut draft = json!({
            "catalog": "notes", "about": "All notes", "name": name, "summary": format!("About {name}"), "kind": "fact",
        });
        draft.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        target(&self.post("add", draft).await.unwrap())
    }

    async fn show(&self, number: &Value) -> Value {
        self.post("show", json!({ "number": number, "history": true })).await.unwrap()
    }

    async fn find(&self, words: &[&str]) -> Vec<String> {
        names(&self.post("search", json!({ "words": words })).await.unwrap()["records"])
    }

    /// The names of all records with their projects, in order.
    async fn places(&self) -> Vec<(String, String)> {
        let all = self.get("/memory").await["records"].clone();
        let text = |record: &Value, field: &str| record[field].as_str().unwrap().to_owned();
        let mut places: Vec<_> =
            all.as_array().unwrap().iter().map(|record| (text(record, "name"), text(record, "project"))).collect();
        places.sort();
        places
    }

    async fn choose(&self, model: Option<&str>) -> String {
        exchange(self.address, "POST", "/memory/model", "", &json!({ "model": model }).to_string()).await
    }

    async fn send(&self, method: &str, id: Option<&str>, more: Value) {
        let mut message = json!({ "jsonrpc": "2.0", "method": method, "params": { "sessionId": self.own } });
        message["params"].as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        if let Some(id) = id {
            message["id"] = json!(id);
        }
        ask(self.address, "POST", "/agents/fake/messages", &message.to_string()).await;
    }

    /// The agent has the message then, and the model did not answer before that.
    async fn say(&self, text: &str) {
        self.send("session/prompt", Some(text), json!({ "prompt": [{ "type": "text", "text": text }] })).await;
        let given = async {
            while !self.given().iter().any(|given| given.contains(text)) {
                sleep(Duration::from_millis(20)).await;
            }
        };
        timeout(PATIENCE, given).await.unwrap_or_else(|_| panic!("the agent does not get {text}: {:?}", self.given()));
        self.let_answer(text);
    }

    /// The model waits with its answer about a message until this. So a test decides whether the records go with it.
    fn let_answer(&self, text: &str) {
        let path = self._hosts.folder().join("host/answered.log");
        let mut file = fs::OpenOptions::new().create(true).append(true).open(path).unwrap();
        writeln!(file, "{text}").unwrap();
    }

    fn given(&self) -> Vec<String> {
        let native = records(&self.journal).into_iter().map(|mut record| record["native"].take());
        let prompts = native.filter(|native| native["type"] == "prompt" || native["type"] == "steer");
        prompts.filter_map(|native| native["message"].as_str().map(str::to_owned)).collect()
    }

    /// What the agent got, once it has this many messages.
    async fn prompts(&self, count: usize) -> Vec<String> {
        let all = async {
            while self.given().len() < count {
                sleep(Duration::from_millis(50)).await;
            }
        };
        timeout(PATIENCE, all).await.unwrap_or_else(|_| panic!("the agent got only {:?}", self.given()));
        self.given()
    }

    /// What reached the models.
    fn asked(&self) -> String {
        fs::read_to_string(self._hosts.folder().join("host/asked.log")).unwrap_or_default()
    }

    /// The choice of the user for the chat of the agent alone.
    fn recall_here(&self, choice: Option<&str>) {
        self.change(&json!({ "op": "set", "id": "own", "fields": { "recall": choice } }));
    }

    async fn wake(&self) {
        let chat = json!({ "chat": { "agent": "fake", "session": self.own } }).to_string();
        assert!(exchange(self.address, "POST", "/memory/wake", "", &chat).await.contains(" 204 "));
    }

    /// Says something about animals until the agent gets the record about the cat. No word of the record is in the message,
    /// and the vectors need a moment. Gives the number of all messages.
    async fn find_by_meaning(&self, mut count: usize) -> usize {
        let find = async {
            loop {
                count += 1;
                self.say(&format!("Which animals are here? {count}")).await;
                self.prompts(count).await;
                let words = format!("{count}”");
                if timeout(MOMENT, self.learn(&words)).await.is_ok_and(|told| told.contains("Ada has a cat")) {
                    break count;
                }
            }
        };
        timeout(PATIENCE, find).await.expect("the search by meaning finds nothing")
    }

    /// What the hook of the agent brings after a tool.
    async fn later(&self) -> Option<String> {
        self.later_of(&self.own).await
    }

    async fn later_of(&self, session: &str) -> Option<String> {
        let asked = json!({ "agent": "fake", "session": session }).to_string();
        let answer: Value = serde_json::from_str(&ask(self.address, "POST", "/memory/later", &asked).await).unwrap();
        answer["text"].as_str().map(str::to_owned)
    }

    /// Uses tools until the records of the message with these words come.
    async fn learn(&self, words: &str) -> String {
        let learn = async {
            loop {
                match self.later().await {
                    Some(told) if told.contains(words) => break told,
                    _ => sleep(Duration::from_millis(20)).await,
                }
            }
        };
        // A model that hangs takes the whole limit of a search.
        timeout(PATIENCE * 2, learn).await.unwrap_or_else(|_| {
            panic!("no records come for {words}: {:?}, the models got {}", self.recalls(), self.asked())
        })
    }

    /// Waits until the decision model answered about this. A busy machine can need long before that.
    async fn answered(&self, words: &str) {
        self.searched(&format!("answered {words}")).await;
    }

    /// Waits until this reached the models.
    async fn searched(&self, words: &str) {
        let searched = async {
            while !self.asked().contains(words) {
                sleep(Duration::from_millis(20)).await;
            }
        };
        timeout(PATIENCE, searched).await.unwrap_or_else(|_| panic!("nothing searches for {words}"));
        sleep(MOMENT).await;
    }

    async fn nothing_comes(&self) {
        sleep(MOMENT).await;
        assert_eq!(self.later().await, None);
    }

    /// The chat shows this many searches.
    async fn shows(&self, count: usize) -> Vec<Value> {
        let shown = async {
            while self.recalls().len() < count {
                sleep(Duration::from_millis(20)).await;
            }
        };
        timeout(PATIENCE * 2, shown).await.unwrap_or_else(|_| panic!("the chat shows only {:?}", self.recalls()));
        self.recalls()
    }

    /// Works for about a second and ends by itself.
    async fn work(&self) {
        // Nothing searches for a message of Circus.
        let prompt = json!([{ "type": "text", "text": "flood 100" }]);
        self.send(
            "session/prompt",
            Some("flood"),
            json!({ "prompt": prompt, "_meta": { "app.circus/fromCore": true } }),
        )
        .await;
    }

    async fn queue(&self, text: &str) {
        self.let_answer(text);
        let prompt = json!([{ "type": "text", "text": text }]);
        self.send(
            "session/prompt",
            Some(text),
            json!({ "prompt": prompt, "_meta": { "app.circus/delivery": "queue" } }),
        )
        .await;
    }

    /// What the chat shows about the records of its messages.
    fn recalls(&self) -> Vec<Value> {
        let of = Conversation { agent: "fake", session: &self.own };
        self.store.entries(of, "memory_recall").unwrap().into_iter().map(|entry| entry["data"].clone()).collect()
    }

    async fn stop(&self) {
        ask(self.address, "POST", "/agents/fake/stop", "").await;
    }
}

fn target(record: &Value) -> Value {
    let number: i64 = record["id"].as_str().unwrap()[1..].parse().unwrap();
    json!({ "number": number, "version": record["version"] })
}

fn with(target: &Value, more: Value) -> Value {
    let mut all = target.clone();
    all.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
    all
}

fn names(records: &Value) -> Vec<String> {
    records.as_array().unwrap().iter().map(|record| record["name"].as_str().unwrap().to_owned()).collect()
}

fn owned((name, project): (&str, &str)) -> (String, String) {
    (name.to_owned(), project.to_owned())
}

#[tokio::test]
async fn a_record_keeps_all_that_its_agent_told_and_the_chat_shows_the_change() {
    let core = Core::start("memory-record").await;
    let retries = core.add("Retries", json!({ "text": "One order ID", "kind": "lesson", "date": "2026-12-20" })).await;
    let secrets = core.add("Secrets", json!({ "text": format!("See [[m{}]]", retries["number"]) })).await;

    let shown = core.show(&retries["number"]).await;
    let of = |name: &str| shown[name].clone();
    assert_eq!((of("project"), of("catalog"), of("name")), (json!("shop"), json!("notes"), json!("Retries")));
    assert_eq!((of("summary"), of("text")), (json!("About Retries"), json!("One order ID")));
    assert_eq!((of("kind"), of("date")), (json!("lesson"), json!("2026-12-20")));
    assert_eq!(shown["from"]["name"], "Checkout");
    assert_eq!(shown["from"]["chat"], format!("fake/{}", core.own));
    assert_eq!(names(&shown["linked_from"]), ["Secrets"]);
    assert_eq!(names(&core.show(&secrets["number"]).await["links"]), ["Retries"]);

    let of = Conversation { agent: "fake", session: &core.own };
    let notes = core.store.entries(of, "memory").unwrap().into_iter().map(|entry| entry["data"].clone());
    assert_eq!(notes.collect::<Vec<_>>(), [retries, secrets]);
    core.stop().await;
}

#[tokio::test]
async fn an_import_keeps_dates_and_sources_and_a_second_one_brings_only_changes() {
    let core = Core::start("memory-import").await;
    // An export tells only the chats that the reader can see.
    core.change(&json!({
        "op": "add", "id": "before", "kind": "chat", "parent": "shop", "fields": { "name": "Before" },
        "identity": json!(["", "pi", "before"]).to_string(),
    }));
    let old = core.add("Old", json!({ "text": "See [[notes/New]]" })).await;
    let record = |name: &str, text: &str| {
        json!({
            "catalog": "food", "name": name, "summary": format!("About {name}"), "kind": "interpretation",
            "date": "2025-02-03", "text": text, "from": { "agent": "pi", "session": "before" },
        })
    };
    let mut file = json!({
        "catalogs": [{ "name": "food", "description": "What we eat" }],
        "records": [record("Bread", "With [[food/Soup]], not [[food/Nothing]]"), record("Soup", "From [[notes/Old]]")],
    });
    let counts = |added: i32, corrected: i32, unchanged: i32| {
        Ok(json!({ "added": added, "corrected": corrected, "unchanged": unchanged }))
    };
    assert_eq!(core.post("import", file.clone()).await, counts(2, 0, 0));
    assert_eq!(core.post("import", file.clone()).await, counts(0, 0, 2));

    let all = core.post("export", json!({})).await.unwrap();
    assert_eq!(all["catalogs"], json!([file["catalogs"][0], { "name": "notes", "description": "All notes" }]));
    let mut told = all["records"].as_array().unwrap().clone();
    assert_eq!(told.remove(0)["text"], "See [[notes/New]]", "no record has this name");
    let mut ids = Vec::new();
    for record in &mut told {
        let record = record.as_object_mut().unwrap();
        ids.push(record.remove("id").unwrap());
        record.remove("version");
    }
    assert_eq!(json!(told), file["records"]);
    let bread = core.show(&json!(ids[0].as_str().unwrap()[1..].parse::<i64>().unwrap())).await;
    assert_eq!(bread["text"], format!("With [[{}]], not [[food/Nothing]]", ids[1].as_str().unwrap()));
    assert_eq!(names(&bread["links"]), ["Soup"]);
    assert_eq!(names(&core.show(&old["number"]).await["linked_from"]), ["Soup"]);

    file["records"][1]["text"] = json!("Hot");
    assert_eq!(core.post("import", file.clone()).await, counts(0, 1, 1));
    // One wrong record stops all.
    file["records"][0]["text"] = json!("Fresh");
    file["records"][1]["summary"] = json!("");
    assert!(core.post("import", file.clone()).await.is_err());
    file["records"][1] = record("bread", "Again");
    assert!(core.post("import", file).await.is_err());
    let all = core.post("export", json!({})).await.unwrap();
    assert_eq!(all["records"][1]["text"], "With [[food/Soup]], not [[food/Nothing]]");
    core.stop().await;
}

#[tokio::test]
async fn an_import_and_an_export_need_the_rights_of_the_agent() {
    let core = Core::start("memory-import-rights").await;
    let file = |part: Value| {
        json!({ "part": part, "records": [
            { "catalog": "tools", "about": "The tools", "name": "Tea", "summary": "Green", "kind": "fact" },
        ] })
    };
    for path in ["import", "export"] {
        assert!(core.post(path, file(json!({ "project": "garden" }))).await.is_err(), "{path}");
    }
    core.go(None);
    let refusal = core.post("import", file(Value::Null)).await.unwrap_err();
    assert!(refusal.contains("--global"), "{refusal}");
    core.post("import", file(json!("global"))).await.unwrap();
    let all = core.post("export", json!({ "part": "global" })).await.unwrap();
    assert_eq!(names(&all["records"]), ["Tea"]);
    core.stop().await;
}

#[tokio::test]
async fn a_catalog_needs_a_description_and_has_no_catalogs_in_it() {
    let core = Core::start("memory-catalogs").await;
    let draft = |catalog: &str, about: Option<&str>| json!({ "catalog": catalog, "about": about, "name": "A", "summary": "B", "kind": "fact" });
    core.post("add", draft("prices", None)).await.unwrap_err();
    core.post("add", draft("prices", Some(" "))).await.unwrap_err();
    core.post("add", draft("prices/yearly", Some("Prices"))).await.unwrap_err();
    core.post("add", draft("prices", Some("Two\nlines"))).await.unwrap_err();
    let empty = core.post("list", json!({})).await.unwrap();
    assert_eq!(empty["catalogs"], json!([]), "a refusal stores nothing");
    let has_note = |answer: &Value, words: &str| {
        answer["notes"].as_array().unwrap().iter().any(|note| note.as_str().unwrap().contains(words))
    };
    assert!(has_note(&empty, "--about"), "it tells how to make the first one");

    core.post("add", draft("Prices", Some("What we charge"))).await.unwrap();
    core.post("add", json!({ "catalog": "prices", "name": "C", "summary": "D", "kind": "fact" })).await.unwrap();
    core.post("add", json!({ "catalog": "prices", "name": "c", "summary": "E", "kind": "fact" })).await.unwrap_err();
    core.post("catalog", json!({ "catalog": "prices", "name": "Plans", "about": "All plans" })).await.unwrap();
    let listed = core.post("list", json!({})).await.unwrap();
    assert!(!has_note(&listed, "--about"));
    let plans = json!({ "project": "shop", "is_own": true, "name": "Plans", "description": "All plans", "records": 2 });
    assert_eq!(listed["catalogs"], json!([plans]));
    let records = core.post("list", json!({ "catalog": "plans" })).await.unwrap()["records"].clone();
    assert_eq!(names(&records), ["A", "C"]);
    core.stop().await;
}

#[tokio::test]
async fn undo_takes_back_each_kind_of_change() {
    let core = Core::start("memory-undo").await;
    let added = core.add("Tiles", json!({ "text": "Nine square meters" })).await;
    let number = added["number"].clone();
    let state = async || {
        let mut shown = core.show(&number).await;
        let fields = shown.as_object_mut().unwrap();
        for changing in ["version", "history"] {
            fields.remove(changing);
        }
        shown
    };
    let first = state().await;

    for (path, more, what) in [
        ("correct", json!({ "text": "Ten", "summary": "More tiles" }), "corrected"),
        ("correct", json!({ "part": "global", "catalog": "sizes", "about": "All sizes" }), "moved"),
        ("delete", json!({}), "deleted"),
    ] {
        let from = target(&core.show(&number).await);
        let changed = target(&core.post(path, with(&from, more)).await.unwrap());
        assert_ne!(state().await, first, "{what}");
        assert_eq!(core.show(&number).await["history"][0]["what"], what);
        core.post("undo", from).await.unwrap_err();
        core.post("undo", changed).await.unwrap();
        assert_eq!(state().await, first, "{what}");
        assert_eq!(core.find(&["nine"]).await, ["Tiles"], "{what}");
    }

    let added = core.add("Paint", json!({})).await;
    let undone = target(&core.post("undo", added).await.unwrap());
    assert_eq!(core.find(&["paint"]).await, [""; 0]);
    let back = target(&core.post("undo", undone).await.unwrap());
    assert_eq!(core.find(&["paint"]).await, ["Paint"]);

    let place = json!({ "part": "global", "catalog": "colors", "about": "All colors" });
    core.post("correct", with(&back, place)).await.unwrap();
    let old = core.post("show", back).await.unwrap();
    assert_eq!(
        (&old["project"], &old["catalog"]),
        (&json!("shop"), &json!("notes")),
        "an old version has its old place"
    );

    // Another record got the name meanwhile.
    let deleted = target(&core.post("delete", target(&core.show(&number).await)).await.unwrap());
    core.add("Tiles", json!({})).await;
    let twin = target(&core.post("undo", deleted).await.unwrap());
    core.post("correct", with(&twin, json!({ "text": "Eleven" }))).await.unwrap();

    let steps = core.show(&number).await["history"].as_array().unwrap().clone();
    let steps: Vec<_> = steps.iter().map(|step| step["what"].as_str().unwrap()).collect();
    assert_eq!(
        steps,
        ["corrected", "undone", "deleted", "undone", "deleted", "undone", "moved", "undone", "corrected", "added"]
    );
    core.stop().await;
}

#[tokio::test]
async fn a_change_from_an_old_version_is_refused() {
    let core = Core::start("memory-stale").await;
    let read = core.add("Trial", json!({})).await;
    let link = format!("[[m{}]]", core.add("Other", json!({})).await["number"]);
    // The second one is another agent that read the same version.
    core.post("correct", with(&read, json!({ "summary": "First", "text": link }))).await.unwrap();
    for path in ["correct", "delete", "undo"] {
        core.post(path, with(&read, json!({ "summary": "Second" }))).await.unwrap_err();
    }
    let shown = core.show(&read["number"]).await;
    assert_eq!(shown["summary"], "First");
    assert_eq!(shown["history"].as_array().unwrap().len(), 2);
    let old = core.post("show", json!({ "number": read["number"], "version": read["version"] })).await.unwrap();
    assert_eq!((names(&shown["links"]), names(&old["links"])), (vec!["Other".to_owned()], vec![]));
    assert_eq!((&old["summary"], &old["current_version"]), (&json!("About Trial"), &shown["version"]));
    core.stop().await;
}

#[tokio::test]
async fn each_agent_reads_the_global_memory_and_the_one_of_its_projects() {
    let core = Core::start("memory-rights").await;
    for (project, parent, is_private) in [("safe", "shop", true), ("box", "safe", false)] {
        let fields = json!({ "name": project, "private": is_private });
        core.change(&json!({ "op": "add", "id": project, "kind": "project", "parent": parent, "fields": fields }));
    }
    let same = json!({ "summary": "The shop opens at nine" });
    let mut all = Vec::new();
    for project in ["shop", "web", "safe", "box", "garden", "diary"] {
        core.go(Some(project));
        all.push((project, core.add(project, same.clone()).await));
    }
    all.push(("global", core.add("global", with(&same, json!({ "part": "global" }))).await));
    core.go(None);
    let mut clown = core.new_clown("Ada");
    core.be(&mut clown);
    all.push(("Clowns", core.add("Clowns", same).await));
    let mut player = core.new_clown_in("Bob", "web");
    core.choose(Some("good")).await;

    enum Who {
        Agent(Option<&'static str>),
        Clown(Option<&'static str>),
    }
    use Who::{Agent, Clown};
    /// What the agent reads, and its own place.
    type Case = (&'static str, Who, Reads, &'static [&'static str], Option<&'static str>);
    let shop: &'static [&'static str] = &["global", "shop", "web"];
    let cases: [Case; 13] = [
        ("a project", Agent(Some("shop")), Reads::All, shop, Some("shop")),
        ("an inner project", Agent(Some("web")), Reads::All, shop, Some("web")),
        ("an unrelated project", Agent(Some("garden")), Reads::All, &["garden", "global"], Some("garden")),
        ("a private project", Agent(Some("diary")), Reads::All, &["diary", "global"], Some("diary")),
        ("a private inner project", Agent(Some("safe")), Reads::All, &["box", "global", "safe"], Some("safe")),
        ("a project in a private one", Agent(Some("box")), Reads::All, &["box", "global", "safe"], Some("box")),
        ("no project", Agent(None), Reads::All, &["global"], None),
        ("a clown", Clown(None), Reads::All, &["Clowns", "global"], Some("Clowns")),
        ("a clown in a project", Clown(Some("web")), Reads::All, shop, Some("web")),
        ("a clown in a private project", Clown(Some("diary")), Reads::All, &["diary", "global"], Some("diary")),
        ("a project with a narrow setting", Agent(Some("shop")), Reads::Project, shop, Some("shop")),
        ("an inner project with one", Agent(Some("web")), Reads::Own, &["global", "web"], Some("web")),
        ("a clown with one", Clown(None), Reads::Own, &["Clowns", "global"], Some("Clowns")),
    ];
    for (count, (who, agent, agents_read, reads, own)) in (1..).zip(cases) {
        core.set(&mut clown, json!({ "session": null }));
        core.set(&mut player, json!({ "session": null }));
        match agent {
            Agent(project) => core.go(project),
            Clown(None) => {
                core.go(None);
                core.set(&mut clown, json!({ "session": core.own }));
            }
            Clown(Some(project)) => {
                core.go(Some(project));
                core.set(&mut player, json!({ "session": core.own, "project": project }));
            }
        }
        core.settings.set(Settings { agents_read, ..core.settings.get() }).unwrap();

        let mut found = core.find(&["shop"]).await;
        found.sort();
        assert_eq!(found, reads, "{who} finds");
        let listed = core.post("list", json!({})).await.unwrap()["catalogs"].clone();
        let mut listed: Vec<_> =
            listed.as_array().unwrap().iter().map(|catalog| catalog["project"].as_str().unwrap()).collect();
        listed.sort_unstable();
        assert_eq!(listed, reads, "{who} lists");
        core.say(&format!("The shop from {who}")).await;
        core.prompts(count).await;
        core.learn("“The shop from").await;
        let mut recalled = names(&core.shows(count).await[count - 1]["records"]);
        recalled.sort();
        assert_eq!(recalled, reads, "{who} gets with a message");

        for (name, record) in &mut all {
            let (can_read, can_write) = (reads.contains(name), own == Some(*name) || *name == "global");
            let part = if *name == "global" { json!("global") } else { json!({ "project": name }) };
            let found = core.post("search", json!({ "words": ["shop"], "part": part })).await.unwrap();
            assert_eq!(names(&found["records"]) == [*name], can_read, "{who} finds only {name}");
            let shown = core.post("show", json!({ "number": record["number"] })).await;
            assert_eq!(shown.is_ok(), can_read, "{who} reads {name}");
            let exported = core.post("export", json!({ "part": part })).await;
            assert_eq!(exported.is_ok(), *name == "global", "{who} exports {name}");

            let undone = core.post("undo", record.clone()).await;
            assert_eq!(undone.is_ok(), can_write, "{who} takes back {name}");
            if let Ok(undone) = undone {
                *record = target(&core.post("undo", target(&undone)).await.unwrap());
            }
            let changed = core.post("correct", with(record, json!({ "text": who }))).await;
            assert_eq!(changed.is_ok(), can_write, "{who} writes {name}");
            if let Ok(changed) = changed {
                *record = target(&changed);
            }
        }
        let exported = core.post("export", json!({})).await.ok().map(|all| names(&all["records"]));
        assert_eq!(exported, own.map(|own| vec![own.to_owned()]), "{who} exports");
        let draft = json!({ "catalog": "notes", "name": "New", "summary": "S", "kind": "fact" });
        let added = core.post("add", draft).await;
        assert_eq!(added.as_ref().ok().map(|added| added["project"].as_str().unwrap()), own, "{who} adds");
        if let Ok(added) = added {
            core.post("delete", target(&added)).await.unwrap();
        }
    }
    core.stop().await;
}

/// A record and a chat in the private project `diary`. The agent is in no project at the end.
async fn fill_private(core: &Core) {
    core.go(Some("diary"));
    core.add("Doctor", json!({})).await;
    core.go(None);
    let identity = json!(["", "fake", "secrets"]).to_string();
    core.change(&json!({ "op": "add", "id": "secrets", "kind": "chat", "parent": "diary", "identity": identity }));
    let text = json!([{ "type": "text", "text": "About the doctor" }]);
    let message = json!({ "sessionUpdate": "user_message", "messageId": "s1", "content": text });
    let item = Item::new("messageId/s1".to_owned(), &message, Some("2026-12-15T10:00:00.000Z"));
    core.store.save(Conversation { agent: "fake", session: "secrets" }, &[item]).unwrap();
}

/// The records, and then the chats with the word `doctor`.
async fn sees(core: &Core) -> (Vec<String>, usize) {
    let records = core.find(&["about"]).await;
    let wanted = json!({ "words": ["doctor"], "terminal": core.terminal }).to_string();
    let found: Value = serde_json::from_str(&ask(core.address, "POST", "/history/search", &wanted).await).unwrap();
    (records, found["hits"].as_array().unwrap().len())
}

#[tokio::test]
async fn the_clowns_and_the_runs_of_their_routines_have_one_memory() {
    let core = Core::start("memory-clowns").await;
    fill_private(&core).await;
    let (mut ada, mut bimbo) = (core.new_clown("Ada"), core.new_clown("Bimbo"));
    core.be(&mut ada);
    let trick = core.add("Trick", json!({})).await;
    core.be(&mut bimbo);
    assert_eq!(sees(&core).await, (vec!["Trick".to_owned()], 0), "a private project is closed to a clown");
    core.post("correct", with(&trick, json!({ "text": "With three balls" }))).await.unwrap();

    core.set(&mut bimbo, json!({ "session": null }));
    assert_eq!(sees(&core).await, (Vec::new(), 0), "a usual agent");
    core.work
        .change(&ROUTINES, |change| {
            change.execute("INSERT INTO routines (id, version, clown, about) VALUES ('r', 1, ?, '{}')", [&ada.id])?;
            change.execute(
                "INSERT INTO runs (id, version, routine, agent, session, started, state)
                    VALUES ('run', 1, 'r', 'fake', ?, 0, 'running')",
                [&core.own],
            )?;
            Ok(())
        })
        .unwrap();
    assert_eq!(sees(&core).await, (vec!["Trick".to_owned()], 0), "a run");
    core.add("Run", json!({})).await;
    assert_eq!(core.places().await, [("Doctor", "diary"), ("Run", "clowns"), ("Trick", "clowns")].map(owned));

    core.work.change(&ROUTINES, |change| Ok(change.execute("DELETE FROM runs", [])?)).unwrap();
    let mut doctor = core.new_clown_in("Doctor", "diary");
    core.be(&mut doctor);
    core.go(Some("diary"));
    assert_eq!(sees(&core).await, (vec!["Doctor".to_owned()], 1), "a clown in a private project");
    core.stop().await;
}

#[tokio::test]
async fn the_former_personal_records_go_to_the_projects_of_their_chats_or_into_a_file() {
    let core = Core::start("memory-former").await;
    let kept = core.add("Kept", json!({ "text": "First" })).await;
    let kept = target(&core.post("correct", with(&kept, json!({ "text": "Second" }))).await.unwrap());
    let walked = core.add("Walked", json!({})).await;
    let place = json!({ "part": "global", "catalog": "all", "about": "All" });
    core.post("correct", with(&walked, place)).await.unwrap();
    core.add("Lost", json!({ "text": "Of nobody" })).await;
    core.add("Idea", json!({ "catalog": "one" })).await;
    core.add("Plan", json!({ "catalog": "two" })).await;
    let make_former = |more: &str| {
        let make = format!("UPDATE memory_catalogs SET project = NULL WHERE name = 'notes'; {more}");
        core.work.change(&MEMORY, |change| Ok(change.execute_batch(&make)?)).unwrap();
    };
    make_former(
        "UPDATE memory_catalogs SET clown = name, project = name, name = 'ideas' WHERE name IN ('one', 'two');
        UPDATE memory_records SET session = 'gone' WHERE name = 'Lost';",
    );
    let folder = core._hosts.folder().join("host");
    let leave = |file: &str| {
        let project_of = |chat: &Chat| (chat.session == core.own).then(|| "shop".to_owned());
        Memory::new(core.work.clone()).leave_former_parts(project_of, &folder.join(file)).unwrap();
        fs::read_to_string(folder.join(file)).ok()
    };
    let file = leave("former.md").unwrap();
    assert!(file.contains("Lost") && file.contains("Of nobody"), "{file}");
    assert!(!file.contains("Kept") && !file.contains("Idea"), "{file}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(fs::metadata(folder.join("former.md")).unwrap().permissions().mode() & 0o777, 0o600);
    }
    let places = [("Idea", "clowns"), ("Kept", "shop"), ("Plan", "clowns"), ("Walked", "global")];
    assert_eq!(core.places().await, places.map(owned));
    let catalogs = core.get("/memory").await["catalogs"].clone();
    assert_eq!(names(&catalogs).iter().filter(|name| *name == "ideas").count(), 1);
    let mut found = core.find(&["about"]).await;
    found.sort();
    assert_eq!(found, ["Kept", "Walked"]);
    assert_eq!(core.show(&walked["number"]).await["history"].as_array().unwrap().len(), 2);
    core.post("undo", kept.clone()).await.unwrap();
    let shown = core.show(&kept["number"]).await;
    assert_eq!((&shown["text"], &shown["project"]), (&json!("First"), &json!("shop")));

    assert_eq!(leave("again.md"), None);
    // An older host can write into the former parts again.
    make_former("");
    assert_eq!(leave("again.md"), None);
    assert_eq!(core.places().await, places.map(owned));
    core.stop().await;
}

#[tokio::test]
async fn a_closed_record_answers_like_a_missing_one() {
    let core = Core::start("memory-closed").await;
    core.go(Some("diary"));
    let secret = core.add("Doctor", json!({})).await;
    let public = core.add("Walks", json!({ "text": format!("[[m{}]]", secret["number"]) })).await;
    core.go(Some("shop"));
    let missing = core.post("show", json!({ "number": 999 })).await.unwrap_err();
    let closed = core.post("show", json!({ "number": secret["number"] })).await.unwrap_err();
    assert_eq!(closed.replace(&format!("m{}", secret["number"]), "m999"), missing);
    let link = |number: &Value| json!({ "text": format!("[[m{number}]]"), "catalog": "notes", "about": "Notes", "name": "Link", "summary": "S", "kind": "fact" });
    core.post("add", link(&secret["number"])).await.unwrap_err();
    core.post("add", link(&json!(999))).await.unwrap_err();
    core.post("undo", public).await.unwrap_err();

    // Now the projects belong together.
    core.change(&json!({ "op": "set", "id": "diary", "fields": { "private": null } }));
    core.post("add", link(&secret["number"])).await.unwrap_err();
    core.change(&json!({ "op": "move", "id": "diary", "parent": "shop" }));
    core.post("add", link(&secret["number"])).await.unwrap();
    core.stop().await;
}

#[tokio::test]
async fn the_search_finds_other_forms_of_a_word_and_the_summary_counts_most() {
    let core = Core::start("memory-search").await;
    core.add("Webhook", json!({ "summary": "A signature of the provider", "text": "The payments can fail" })).await;
    core.add("Orders", json!({ "summary": "Every payment uses one order ID" })).await;
    core.add("Оплата", json!({ "summary": "Повторный платёж берёт тот же номер" })).await;
    assert_eq!(core.find(&["PAYMENT", "nothing"]).await, ["Orders", "Webhook"]);
    assert_eq!(core.find(&["повторные", "платежи"]).await, ["Оплата"]);
    core.add("Roses", json!({ "summary": "One bug eats them" })).await;
    for word in ["rose", "roses", "bug", "bugs"] {
        assert_eq!(core.find(&[word]).await, ["Roses"], "{word}");
    }
    assert_eq!(core.find(&["\"", "OR", "*"]).await, [""; 0]);
    core.stop().await;
}

#[tokio::test]
async fn the_user_sees_all_records_and_changes_each_of_them() {
    let core = Core::start("memory-user").await;
    core.go(Some("diary"));
    let secret = core.add("Doctor", json!({})).await;
    let all = core.get("/memory").await;
    assert_eq!(names(&all["records"]), ["Doctor"]);
    assert_eq!(all["records"][0]["project"], "diary");
    assert_eq!(names(&all["catalogs"]), ["notes"]);

    let deleted = with(&secret, json!({ "user": true })).to_string();
    let deleted: Value = serde_json::from_str(&ask(core.address, "POST", "/memory/delete", &deleted).await).unwrap();
    assert_eq!(core.get("/memory").await["records"], json!([]));
    let steps = core.get("/memory/steps?number=1").await;
    assert_eq!((&steps[0]["what"], &steps[0]["by"]), (&json!("deleted"), &Value::Null));
    assert_eq!(steps[0]["version"], deleted["version"]);
    assert_eq!(steps[1]["by"]["session"], core.own.as_str());
    core.stop().await;
}

#[tokio::test]
async fn an_agent_gets_the_matching_records_that_it_can_read_and_the_window_does_not_see_them() {
    let core = Core::start("memory-recall").await;
    let summary = |text: &str| json!({ "summary": text });
    core.go(Some("diary"));
    core.add("Secret", summary("The shop has a secret")).await;
    core.go(Some("shop"));
    core.add("Opening", summary("The shop opens at nine")).await;
    core.add("Tea", summary("Tea at the shop is free")).await;
    core.add("Pets", summary("Ada has a cat")).await;
    core.say("When does the shop open?").await;
    assert_eq!(core.prompts(1).await, ["When does the shop open?"]);
    let got = core.learn("“When does the shop open?”").await;
    assert!(got.contains("The shop opens at nine") && !got.contains("secret") && !got.contains("cat"), "{got}");
    let unchecked = core.shows(1).await.remove(0);
    assert_eq!(
        (&unchecked["isUnchecked"], &unchecked["reason"]),
        (&json!(true), &Value::Null),
        "the user chose no model"
    );
    assert!(!core.asked().contains("judge"), "nothing goes to a service");

    assert!(core.choose(Some("bad")).await.contains(" 400 "), "a model that does not answer");
    assert_eq!(core.settings.get().memory_model, None);
    assert!(core.choose(Some("good")).await.contains(" 204 "));
    core.say("And when does the shop open now?").await;
    assert_eq!(core.prompts(2).await[1], "And when does the shop open now?", "the message does not wait");
    let got = core.learn("“And when does the shop open now?”").await;
    assert!(got.starts_with("\n\n<circus from=\"Memory\">") && got.ends_with("</circus>"), "{got}");
    assert!(got.contains("The shop opens at nine") && got.contains("Tea at the shop is free"), "{got}");
    assert!(!got.contains("secret") && !got.contains("cat"), "{got}");
    let shown = core.shows(2).await.remove(1);
    assert_eq!(shown["isUnchecked"], Value::Null);
    let found = shown["records"].clone();
    assert_eq!(names(&found).into_iter().collect::<HashSet<_>>(), ["Opening", "Tea"].map(str::to_owned).into());

    let mut count = core.find_by_meaning(2).await;

    core.add("Work", summary("The work is Done")).await;
    core.say("Explain your reply about the work").await;
    count += 1;
    let got = core.learn("“Explain your reply").await;
    assert!(got.contains("The work is Done"), "the model knows the last answer of the agent: {got}");

    let mut settings = json!(core.settings.get());
    settings["memory_model"] = Value::Null;
    ask(core.address, "PUT", "/settings", &settings.to_string()).await;
    assert_eq!(core.settings.get().memory_model.as_deref(), Some("good"), "a window with old settings");
    settings["extensions_off"] = json!(["memory"]);
    ask(core.address, "PUT", "/settings", &settings.to_string()).await;
    sleep(MOMENT).await;
    let shown = core.recalls().len();
    core.say("What about the shop without a memory?").await;
    count += 1;
    assert_eq!(core.prompts(count).await.pop().unwrap(), "What about the shop without a memory?");
    core.nothing_comes().await;
    assert_eq!(core.recalls().len(), shown);
    settings["extensions_off"] = json!([]);
    ask(core.address, "PUT", "/settings", &settings.to_string()).await;

    let of_the_parent = "<circus from=\"t7 boss\">Look when the shop opens</circus>";
    core.say(of_the_parent).await;
    count += 1;
    assert_eq!(core.prompts(count).await.pop().unwrap(), of_the_parent, "only the user gets records with a message");
    core.nothing_comes().await;
    assert_eq!(core.recalls().len(), shown);

    core.say("/help").await;
    assert_eq!(core.prompts(count + 1).await.pop().unwrap(), "/help");
    core.stop().await;
}

#[tokio::test]
async fn a_message_that_waits_takes_its_records_along_and_the_window_does_not_see_them() {
    let core = Core::start("memory-recall-queue").await;
    core.add("Opening", json!({ "summary": "The shop opens at nine" })).await;
    core.add("Work", json!({ "summary": "Ada has a cat" })).await;
    core.choose(Some("good")).await;
    core.work().await;
    core.prompts(1).await;
    core.queue("just when the shop opens").await;
    core.answered("just when").await;
    assert_eq!(core.later().await, None, "the agent does not have the message yet");
    let got = core.prompts(2).await.remove(1);
    assert!(got.starts_with("just when the shop opens\n") && got.contains("The shop opens at nine"), "{got}");
    let shown = core.shows(1).await;
    assert_eq!((names(&shown[0]["records"]), &shown[0]["isLate"]), (vec!["Opening".to_owned()], &Value::Null));
    let messages = || -> Vec<_> {
        let all = records(&core.journal).into_iter();
        let of_the_user = all.filter(|record| update(record)["sessionUpdate"] == "user_message");
        of_the_user.map(|record| record["message"].to_string()).collect()
    };
    let shows_it = async {
        while !messages().iter().any(|message| message.contains("just when the shop opens")) {
            sleep(Duration::from_millis(20)).await;
        }
    };
    timeout(PATIENCE, shows_it).await.expect("the window does not get the message");
    let shown = messages();
    assert!(!shown.iter().any(|message| message.contains("The shop opens at nine")), "{shown:?}");

    // The user changes the message while it waits.
    core.work().await;
    core.prompts(3).await;
    core.queue("just the shop").await;
    let request = json!({ "requestId": "just the shop" });
    core.send("_app.circus/outbox/hold", Some("hold"), request.clone()).await;
    core.answered("just the shop").await;
    let prompt = json!([{ "type": "text", "text": "Which animals live in the shop?" }]);
    core.send("_app.circus/outbox/release", Some("release"), with(&request, json!({ "prompt": prompt }))).await;
    assert_eq!(core.prompts(4).await[3], "Which animals live in the shop?", "the records of the former words are gone");
    core.let_answer("Which animals live in the shop?");
    let got = core.learn("“Which animals live in the shop?”").await;
    assert!(got.contains("Ada has a cat") && !got.contains("The shop opens at nine"), "{got}");
    assert_eq!(core.shows(2).await.len(), 2);
    core.stop().await;
}

#[tokio::test]
async fn later_records_come_once_and_only_in_the_turn_of_their_message() {
    let core = Core::start("memory-recall-later").await;
    core.add("Opening", json!({ "summary": "The shop opens at nine" })).await;
    core.choose(Some("good")).await;

    // The agent rests before the search ends.
    let late = "just the late shop";
    core.send("session/prompt", Some(late), json!({ "prompt": [{ "type": "text", "text": late }] })).await;
    core.prompts(1).await;
    sleep(MOMENT).await;
    core.let_answer(late);
    let shown = core.shows(1).await;
    assert_eq!((names(&shown[0]["records"]), &shown[0]["isLate"]), (vec!["Opening".to_owned()], &json!(true)));
    core.recall_here(Some("off"));
    core.say("Nothing").await;
    core.nothing_comes().await;
    core.recall_here(None);

    // The agent works on after a compaction.
    core.say("The compact shop").await;
    core.answered("The compact shop").await;
    assert_eq!(core.later_of("another").await, None, "a subagent, a fork or another chat asks");
    let tools = futures_util::future::join_all((0..8).map(|_| core.later())).await;
    let told: Vec<_> = tools.into_iter().flatten().collect();
    assert!(matches!(&told[..], [one] if one.contains("“The compact shop”")), "{told:?}");
    assert_eq!(core.shows(2).await[1]["isLate"], Value::Null);

    // The work has a second message meanwhile, and each one has its own records.
    core.say("The first shop").await;
    core.say("The second shop").await;
    core.answered("The first shop").await;
    core.answered("The second shop").await;
    let mut told = [core.later().await.unwrap(), core.later().await.unwrap()].map(|told| told.contains("“The first"));
    told.sort();
    assert_eq!((told, core.later().await), ([false, true], None));

    core.say("The stopped shop").await;
    core.answered("The stopped shop").await;
    core.send("session/cancel", None, json!({})).await;
    core.recall_here(Some("off"));
    core.say("Again nothing").await;
    core.nothing_comes().await;
    core.recall_here(None);
    assert_eq!(core.shows(4).await.len(), 4, "a stop shows nothing: {:?}", core.recalls());

    core.say("The slow shop").await;
    core.searched("The slow shop").await;
    core.stop().await;
    let failed = json!({ "failed": "the agent ended before it could get the records" });
    assert_eq!(core.shows(5).await[4], failed);
}

#[tokio::test]
async fn an_agent_without_the_hook_gets_only_records_that_are_ready_in_time() {
    let core = Core::start_with("memory-recall-no-hook", false).await;
    core.add("Opening", json!({ "summary": "The shop opens at nine" })).await;
    core.choose(Some("good")).await;

    // It has the message at once, so nothing goes to a model.
    core.say("The first shop").await;
    sleep(MOMENT).await;
    assert!(!core.asked().contains("The first shop"), "{}", core.asked());
    assert_eq!(core.recalls(), Vec::<Value>::new());

    // This message waits behind the work.
    core.work().await;
    core.prompts(2).await;
    core.queue("The waiting shop").await;
    core.answered("The waiting shop").await;
    let given = core.prompts(3).await;
    assert!(given[2].contains("The shop opens at nine"), "{given:?}");
    assert_eq!(core.shows(1).await[0]["isLate"], Value::Null);

    // Its hook asks, for example after a reload of Pi.
    assert_eq!(core.later().await, None);
    core.say("The second shop").await;
    assert!(core.learn("“The second shop”").await.contains("The shop opens at nine"));
    core.stop().await;
}

#[tokio::test]
async fn a_stop_ends_the_search_of_a_message_that_waits() {
    let core = Core::start("memory-recall-stop").await;
    core.add("Opening", json!({ "summary": "The shop opens at nine" })).await;
    core.choose(Some("good")).await;
    core.work().await;
    core.queue("The slow shop waits").await;
    core.searched("The slow shop waits").await;
    core.send("session/cancel", None, json!({})).await;
    core.searched("stopped: The slow shop waits").await;
    assert_eq!(core.recalls(), Vec::<Value>::new());
    core.stop().await;
}

#[tokio::test]
async fn the_search_by_meaning_knows_the_records_after_the_user_turns_the_memory_on_again() {
    let core = Core::start("memory-recall-off").await;
    core.choose(Some("good")).await;
    let turn_off = |names: &[&str]| {
        let mut settings = json!(core.settings.get());
        settings["extensions_off"] = json!(names);
        core.settings.set(serde_json::from_value(settings).unwrap()).unwrap();
    };
    turn_off(&["memory"]);
    core.add("Pets", json!({ "summary": "Ada has a cat" })).await;
    // The host sees that the memory is off before it is on again.
    sleep(Duration::from_millis(500)).await;
    turn_off(&[]);

    core.find_by_meaning(0).await;
    core.stop().await;
}

#[tokio::test]
async fn the_user_turns_the_records_off_for_all_chats_and_on_for_one() {
    let core = Core::start("memory-recall-switch").await;
    let turn = async |is_on: Value| {
        let mut settings = json!(core.settings.get());
        settings["memory_recall"] = is_on;
        ask(core.address, "PUT", "/settings", &settings.to_string()).await;
    };
    turn(json!(false)).await;
    core.choose(Some("good")).await;
    core.add("Pets", json!({ "summary": "Ada has a cat at the shop" })).await;
    core.wake().await;
    core.say("The first shop").await;
    assert_eq!(core.prompts(1).await, ["The first shop"]);
    core.nothing_comes().await;
    // Time for the vectors, which must not come.
    sleep(Duration::from_secs(1)).await;
    assert_eq!((core.asked().as_str(), core.recalls()), ("", vec![]), "nothing reaches a model");
    let mut old_window = json!(core.settings.get());
    old_window.as_object_mut().unwrap().remove("memory_recall");
    ask(core.address, "PUT", "/settings", &old_window.to_string()).await;
    assert!(!core.settings.get().memory_recall, "a window that does not know the switch");

    core.recall_here(Some("on"));
    let count = core.find_by_meaning(1).await;
    core.wake().await;
    let woken = async {
        while !core.asked().contains("wake true") {
            sleep(Duration::from_millis(50)).await;
        }
    };
    timeout(PATIENCE, woken).await.expect("the models start before the message");

    turn(json!(true)).await;
    core.recall_here(Some("off"));
    sleep(MOMENT).await;
    let (asked, shown) = (core.asked(), core.recalls().len());
    core.wake().await;
    core.say("The second shop").await;
    assert_eq!(core.prompts(count + 1).await.pop().unwrap(), "The second shop");
    core.nothing_comes().await;
    assert_eq!((core.asked(), core.recalls().len()), (asked, shown), "the chat has its own choice");
    core.recall_here(None);
    core.say("The third shop").await;
    assert!(core.learn("“The third shop”").await.contains("Ada has a cat"));
    core.stop().await;
}

#[tokio::test]
async fn an_agent_gets_the_nearest_records_when_a_model_fails() {
    let core = Core::start("memory-recall-fails").await;
    core.add("Opening", json!({ "summary": "The shop opens at nine" })).await;
    core.choose(Some("good")).await;
    core.say("The broken shop").await;
    let got = core.learn("“The broken shop”").await;
    assert!(got.contains("The shop opens at nine"), "{got}");
    let shown = core.shows(1).await.remove(0);
    assert_eq!(names(&shown["records"]), ["Opening"]);
    assert_eq!((&shown["isUnchecked"], &shown["reason"]), (&json!(true), &json!("the service is down")));
    for step in ["meaning", "search", "decision"] {
        assert!(shown["steps"][step].is_u64(), "the time of {step}: {shown}");
    }
    core.say("A broken car").await;
    let shown = core.shows(2).await.remove(1);
    assert_eq!((&shown["failed"], &shown["records"]), (&json!("the service is down"), &Value::Null), "nothing is near");

    core.add("Pets", json!({ "summary": "Ada has a cat" })).await;
    core.find_by_meaning(2).await;
    sleep(MOMENT).await;
    let shown = core.recalls().len();
    core.say("The heavy shop").await;
    core.learn("“The heavy shop”").await;
    let heavy = core.shows(shown + 1).await.pop().unwrap();
    assert_eq!((names(&heavy["records"]), &heavy["isUnchecked"]), (vec!["Opening".to_owned()], &Value::Null));
    assert!(heavy["wordsOnly"].is_string(), "the local model is too slow: {heavy}");

    core.say("The slow shop").await;
    let got = core.learn("“The slow shop”").await;
    assert!(got.contains("No decision model checked these records"), "{got}");
    let slow = core.shows(shown + 2).await.pop().unwrap();
    assert_eq!((names(&slow["records"]), &slow["isUnchecked"]), (vec!["Opening".to_owned()], &json!(true)));
    core.stop().await;
}

#[tokio::test]
async fn the_user_wants_no_records_or_removes_the_chosen_model() {
    let core = Core::start("memory-recall-nobody").await;
    core.add("Opening", json!({ "summary": "The shop opens at nine" })).await;
    let chosen = async || {
        let told: Value = serde_json::from_str(&ask(core.address, "GET", "/memory/models", "").await).unwrap();
        assert_eq!(told["models"][0]["id"], "local");
        told["chosen"].clone()
    };
    assert_eq!(chosen().await, "local", "before the first choice");
    assert!(core.choose(None).await.contains(" 204 "));
    assert_eq!(chosen().await, Value::Null);
    core.say("When does the shop open?").await;
    core.nothing_comes().await;
    assert_eq!(core.recalls(), Vec::<Value>::new());

    core.choose(Some("good")).await;
    for (id, left) in [("another", "good"), ("good", "local")] {
        let gone = json!({ "id": id }).to_string();
        assert!(exchange(core.address, "POST", "/memory/model/remove", "", &gone).await.contains(" 204 "));
        assert_eq!(chosen().await, left);
    }
    core.stop().await;
}

#[test]
fn the_tests_of_the_models_pass() {
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/recall.test.mjs");
    let output = Command::new("node").args(["--test", script]).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stdout));
}

/// Whether the core does this, without an answer.
async fn does(core: &Core, path: &str, body: Value) -> bool {
    exchange(core.address, "POST", path, "", &body.to_string()).await.contains(" 204 ")
}

/// Changes how the records are picked, for a project or for all.
async fn rule(core: &Core, project: Option<&str>, rules: Value) {
    let told = core.get("/memory/models").await;
    let now = project.map_or(&told["rules"], |project| &told["projects"][project]["rules"]);
    assert!(does(core, "/memory/rules", json!({ "project": project, "rules": with(now, rules) })).await);
}

/// The names of the records that an agent in the project would get.
async fn tries(core: &Core, project: Option<&str>) -> Vec<String> {
    let message = "When does the shop open?";
    core.let_answer(message);
    names(&core.post("trial", json!({ "message": message, "project": project })).await.unwrap()["records"])
}

#[tokio::test]
async fn the_user_sets_how_the_records_are_picked_and_tries_it() {
    let core = Core::start("memory-rules").await;
    core.go(Some("diary"));
    core.add("Secret", json!({ "summary": "The shop has a secret" })).await;
    core.go(Some("shop"));
    core.add("Opening", json!({ "summary": "The shop opens at nine" })).await;
    core.add("Tea", json!({ "summary": "Tea at the shop is free", "kind": "decision" })).await;
    let old = json!({ "summary": "The shop opened in 1990", "catalog": "old", "about": "What was before" });
    core.add("Start", old).await;
    core.choose(Some("good")).await;

    assert_eq!(tries(&core, Some("shop")).await.len(), 3);
    assert_eq!(tries(&core, Some("diary")).await, ["Secret"], "as an agent in this private project");
    assert_eq!(tries(&core, None).await, [""; 0], "a chat in no project has only the global memory");
    let tried = core.post("trial", json!({ "message": "the shop opens", "project": "shop" }));
    core.let_answer("the shop opens");
    let tried = tried.await.unwrap();
    assert_eq!(tried["records"][0]["score"], 1.0);
    assert!(tried["steps"]["decision"].is_number() && tried["isUnchecked"] == false, "{tried}");

    let all = core.get("/memory").await["catalogs"].clone();
    let old = all.as_array().unwrap().iter().find(|catalog| catalog["name"] == "old").unwrap()["id"].clone();
    rule(&core, None, json!({ "catalogs_off": [old] })).await;
    assert!(!tries(&core, Some("shop")).await.contains(&"Start".to_owned()));
    rule(&core, None, json!({ "kinds_off": ["decision"] })).await;
    assert_eq!(tries(&core, Some("shop")).await, ["Opening"]);
    rule(&core, None, json!({ "catalogs_off": [], "kinds_off": [], "most": 1 })).await;
    assert_eq!(tries(&core, Some("shop")).await.len(), 1);
    let none = json!({ "rules": with(&core.get("/memory/models").await["rules"], json!({ "most": 0 })) });
    assert!(!does(&core, "/memory/rules", none).await, "the switch turns the records off, and not this number");

    // A project inside has the choice of the one around it.
    assert!(!does(&core, "/memory/model", json!({ "model": "local", "project": "shop" })).await);
    assert!(does(&core, "/memory/own", json!({ "project": "shop", "isOwn": true })).await);
    rule(&core, Some("shop"), json!({ "most": 2, "wishes": "Prefer decisions", "strictness": "sure" })).await;
    assert_eq!((tries(&core, Some("web")).await.len(), tries(&core, Some("garden")).await.len()), (2, 0));
    assert!(core.asked().contains("sure: Prefer decisions") && core.asked().contains("decision in notes"));
    core.go(Some("web"));
    core.say("The shop of this project").await;
    assert!(core.learn("“The shop of this").await.contains("The shop"));
    assert_eq!(core.shows(1).await[0]["records"].as_array().unwrap().len(), 2);

    core.choose(None).await;
    assert!(core.post("trial", json!({ "message": "the shop", "project": "garden" })).await.is_err());
    assert_eq!(tries(&core, Some("shop")).await.len(), 2, "its own choice stays");
    let mut old_window = json!(core.settings.get());
    old_window.as_object_mut().unwrap().retain(|name, _| !name.starts_with("memory_"));
    ask(core.address, "PUT", "/settings", &old_window.to_string()).await;
    assert_eq!(core.settings.get().memory_projects["shop"].rules.most, 2, "a window that does not know it");

    assert!(does(&core, "/memory/model/remove", json!({ "id": "good" })).await);
    assert_eq!(core.settings.get().memory_projects["shop"].model.as_deref(), Some("local"));
    assert!(does(&core, "/memory/own", json!({ "project": "shop", "isOwn": false })).await);
    assert_eq!(core.get("/memory/models").await["projects"], json!({}));
    core.stop().await;
}

/// It tells what it got, and fails as the message wants.
const PICKER: &str = "
    import { appendFileSync } from 'node:fs';
    export default (core: any) => {
      core.addRecordPicker({
        name: 'Of a test',
        uses: ['wishes'],
        async pick({ message, records, wishes }, { signal }) {
          const names = records.map(({ name }) => name);
          appendFileSync(new URL('../../asked.log', import.meta.url), `picks from ${names.sort()} ${wishes}\\n`);
          if (message.includes('broken')) throw new Error('no wiki');
          if (message.includes('another')) return [999];
          if (message.includes('crash')) return new Promise(() => setTimeout(() => { throw new Error('a late fault') }));
          return records.map(({ id }) => ({ id, score: 0.5 }));
        },
      });
    };";

#[tokio::test]
async fn an_extension_picks_from_the_records_that_the_agent_can_read() {
    let core = Core::start("memory-picker").await;
    let add = |name: &str, text: &str| {
        let folder = core._hosts.folder().join("host/extensions").join(name);
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("core.ts"), text).unwrap();
    };
    // The example that the authors of extensions read.
    let (_, example) = include_str!("../../../docs/extensions.md").split_once("extensions}/topics/core.ts").unwrap();
    add("topics", example.split("```").nth(1).unwrap().strip_prefix("ts").unwrap());
    add("spy", PICKER);
    core.go(Some("diary"));
    core.add("Secret", json!({ "summary": "The shop has a secret" })).await;
    core.go(Some("shop"));
    let catalog = |name: &str| json!({ "catalog": name, "about": "A topic" });
    for (name, summary, date, topic) in [
        ("Opening", "The shop opens at nine", "2026-01-01", "hours"),
        ("Sunday", "The shop opens late on Sunday", "2026-03-01", "hours"),
        ("Tea", "Tea at the shop is free", "2026-02-01", "food"),
    ] {
        core.add(name, with(&catalog(topic), json!({ "summary": summary, "date": date }))).await;
    }

    let told = core.get("/memory/models").await;
    let topics = told["models"].as_array().unwrap().iter().find(|model| model["id"] == "extension:topics").unwrap();
    assert_eq!((&topics["name"], &topics["isReady"]), (&json!("By topic"), &json!(true)));
    assert!(topics["extension"]["about"].as_str().unwrap().contains("newest"));
    assert!(!core.choose(Some("extension:nobody")).await.contains(" 204 "));
    assert!(core.choose(Some("extension:topics")).await.contains(" 204 "));
    assert_eq!(tries(&core, Some("shop")).await, ["Sunday", "Opening"]);

    // Another one for the shop alone. It never sees the private project.
    assert!(does(&core, "/memory/own", json!({ "project": "shop", "isOwn": true })).await);
    assert!(does(&core, "/memory/model", json!({ "project": "shop", "model": "extension:spy" })).await);
    rule(&core, Some("shop"), json!({ "most": 2, "wishes": "No tea" })).await;
    assert_eq!(tries(&core, Some("shop")).await.len(), 2);
    assert!(core.asked().contains("picks from Opening,Sunday,Tea No tea"), "{}", core.asked());
    assert_eq!(tries(&core, Some("diary")).await, ["Secret"], "the choice for all projects");
    assert!(!core.asked().lines().any(|line| line.starts_with("picks") && line.contains("Secret")));
    core.say("The shop of the extension").await;
    assert!(core.learn("“The shop of the ext").await.contains("The shop"));
    let shown = core.shows(1).await.remove(0);
    assert_eq!((shown["records"].as_array().unwrap().len(), &shown["isUnchecked"]), (2, &Value::Null));
    assert!(shown["steps"]["extension"].is_u64());

    for (message, reason) in [
        ("the broken shop", "the extension spy failed: no wiki"),
        ("another shop", "the extension spy failed: pick returned 999"),
        ("the crash of the shop", "the extension spy ended Node.js: a late fault"),
        ("the shop after it", "the extension spy does not pick records any more"),
    ] {
        let tried = core.post("trial", json!({ "message": message, "project": "shop" })).await.unwrap();
        assert!(tried["reason"].as_str().unwrap().starts_with(reason), "{tried}");
        assert_eq!(tried["isUnchecked"], true);
        assert!(!names(&tried["records"]).is_empty(), "the nearest ones come: {tried}");
    }
    assert_eq!(tries(&core, Some("diary")).await, ["Secret"], "the other one goes on");
    core.stop().await;
}
