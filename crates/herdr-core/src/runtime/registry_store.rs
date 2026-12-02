//! A full checkpoint and per-terminal overrides scoped to that checkpoint.
use crate::paths::{read_state, write_atomic};
use crate::terminals::{Registry, Terminal};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::collections::BTreeMap;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

pub(super) type Labels = BTreeMap<String, String>;

/// Facts emitted by a live program and the core's bookkeeping of those reports.
/// Never includes structural state such as the terminal's lifecycle or holder.
#[cfg_attr(test, derive(PartialEq))]
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct TerminalFacts {
    status: Option<crate::status::Status>,
    status_ms: Option<u64>,
    records: BTreeMap<String, crate::status::Status>,
    turn: u64,
    first_task_turn: Option<u64>,
    reported: bool,
    news: u64,
    seen: u64,
    noted: u64,
    told_parent: bool,
    seen_ms: Option<u64>,
    activity_ms: u64,
    title: String,
    cols: u16,
    rows: u16,
    foreground: Option<crate::foreground::Foreground>,
    last_cwd: Option<String>,
    printed: u64,
    full_screen: bool,
    win32_input: bool,
}

impl TerminalFacts {
    pub fn capture(t: &Terminal) -> Self {
        Self {
            status: t.status.clone(),
            status_ms: t.status_ms,
            records: t.records.clone(),
            turn: t.turn,
            first_task_turn: t.first_task_turn,
            reported: t.reported,
            news: t.news,
            seen: t.seen,
            noted: t.noted,
            told_parent: t.told_parent,
            seen_ms: t.seen_ms,
            activity_ms: t.activity_ms,
            title: t.title.clone(),
            cols: t.cols,
            rows: t.rows,
            foreground: t.foreground.clone(),
            last_cwd: t.last_cwd.clone(),
            printed: t.printed,
            full_screen: t.full_screen,
            win32_input: t.win32_input,
        }
    }

    fn apply(self, t: &mut Terminal) {
        t.status = self.status;
        t.status_ms = self.status_ms;
        t.records = self.records;
        t.turn = self.turn;
        t.first_task_turn = self.first_task_turn;
        t.reported = self.reported;
        t.news = self.news;
        t.seen = self.seen;
        t.noted = self.noted;
        t.told_parent = self.told_parent;
        t.seen_ms = self.seen_ms;
        t.activity_ms = self.activity_ms;
        t.title = self.title;
        t.cols = self.cols;
        t.rows = self.rows;
        t.foreground = self.foreground;
        t.last_cwd = self.last_cwd;
        t.printed = self.printed;
        t.full_screen = self.full_screen;
        t.win32_input = self.win32_input;
    }
}

#[derive(Serialize, Deserialize)]
struct Overlay<C, D> {
    checkpoint: C,
    #[serde(flatten)]
    data: D,
}

// The wrappers keep the existing label wire format readable by older cores.
#[derive(Serialize, Deserialize)]
struct LabelData<L> {
    labels: L,
}

#[derive(Serialize, Deserialize)]
struct FactData<F> {
    facts: F,
}

pub(super) struct RegistryStore {
    state: PathBuf,
    checkpoint: Option<String>,
}

impl RegistryStore {
    pub fn new(state: &Path, checkpoint: Option<String>) -> Self {
        Self { state: state.into(), checkpoint }
    }

    pub fn load(&self, reg: &mut Registry) -> io::Result<()> {
        self.load_overlays(reg, "labels", |t, data: LabelData<Labels>| t.labels = data.labels)?;
        self.load_overlays(reg, "facts", |t, data: FactData<TerminalFacts>| data.facts.apply(t))
    }

    fn load_overlays<D: DeserializeOwned>(
        &self,
        reg: &mut Registry,
        dir: &str,
        apply: impl Fn(&mut Terminal, D),
    ) -> io::Result<()> {
        let Some(checkpoint) = &self.checkpoint else { return Ok(()) };
        let entries = match std::fs::read_dir(self.state.join(dir)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            entries => entries?,
        };
        for entry in entries {
            let path = entry?.path();
            let id = path
                .file_stem()
                .filter(|_| path.extension().is_some_and(|ext| ext == "json"))
                .and_then(|stem| stem.to_str())
                .and_then(|stem| stem.parse::<u32>().ok());
            let Some(terminal) = id.and_then(|id| reg.terminals.get_mut(&id)) else { continue };
            if let Some(overlay) = read_state::<Option<Overlay<String, D>>>(&path)?
                && &overlay.checkpoint == checkpoint
            {
                apply(terminal, overlay.data);
            }
        }
        Ok(())
    }

    pub fn save_snapshot(&mut self, snapshot: &mut Registry) -> io::Result<()> {
        // Unlike a counter, this cannot reuse a checkpoint after an old core
        // rewrites the registry without the field.
        let checkpoint = crate::platform::random_hex();
        snapshot.label_checkpoint = Some(checkpoint.clone());
        write_atomic(&self.state.join("terminals.json"), &serde_json::to_vec(snapshot)?)?;
        self.checkpoint = Some(checkpoint);
        // A crash before cleanup is harmless: old overlays no longer match.
        for dir in ["labels", "facts"] {
            if let Err(e) = std::fs::remove_dir_all(self.state.join(dir))
                && e.kind() != io::ErrorKind::NotFound
            {
                let _ = writeln!(io::stderr(), "core: cannot clean up checkpointed {dir}: {e}");
            }
        }
        Ok(())
    }

    pub fn save_labels(&self, labels: &BTreeMap<u32, Labels>) -> io::Result<()> {
        self.save_overlays("labels", labels.iter().map(|(id, labels)| (*id, LabelData { labels })))
    }

    pub fn save_facts(&self, facts: &BTreeMap<u32, TerminalFacts>) -> io::Result<()> {
        self.save_overlays("facts", facts.iter().map(|(id, facts)| (*id, FactData { facts })))
    }

    fn save_overlays<D: Serialize>(
        &self,
        dir: &str,
        entries: impl ExactSizeIterator<Item = (u32, D)>,
    ) -> io::Result<()> {
        if entries.len() == 0 {
            return Ok(());
        }
        let checkpoint = self.checkpoint.as_deref().ok_or_else(|| io::Error::other("registry checkpoint missing"))?;
        let dir = self.state.join(dir);
        std::fs::create_dir_all(&dir)?;
        for (id, data) in entries {
            let bytes = serde_json::to_vec(&Overlay { checkpoint, data })?;
            write_atomic(&dir.join(format!("{id}.json")), &bytes)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replays_labels_and_facts_only_for_the_current_checkpoint() {
        let root = std::env::temp_dir().join(format!("hc-labels-{}", crate::platform::random_hex()));
        std::fs::create_dir_all(&root).unwrap();
        let mut store = RegistryStore::new(&root, None);
        let mut reg = Registry::default();
        let id =
            reg.create(crate::terminals::NewTerminal { argv: vec!["sh".into()], ..Default::default() }, 0).unwrap();
        store.save_snapshot(&mut reg).unwrap();
        let labels = |value: &str| Labels::from([("app".into(), value.into())]);
        store.save_labels(&BTreeMap::from([(id, labels("first"))])).unwrap();
        store.save_labels(&BTreeMap::from([(id, labels("second"))])).unwrap();
        let file = root.join("labels").join(format!("{id}.json"));
        let stale = std::fs::read(&file).unwrap();
        reg.terminals.get_mut(&id).unwrap().turn = 7;
        store.save_facts(&BTreeMap::from([(id, TerminalFacts::capture(&reg.terminals[&id]))])).unwrap();
        let fact_file = root.join("facts").join(format!("{id}.json"));
        let stale_facts = std::fs::read(&fact_file).unwrap();
        let load = || read_state::<Registry>(&root.join("terminals.json")).unwrap();
        let mut saved = load();
        RegistryStore::new(&root, saved.label_checkpoint.clone()).load(&mut saved).unwrap();
        assert_eq!(saved.terminals[&id].labels, labels("second"));
        assert_eq!(saved.terminals[&id].turn, 7);

        let t = saved.terminals.get_mut(&id).unwrap();
        t.labels = labels("checkpointed");
        t.turn = 8;
        store.save_snapshot(&mut saved).unwrap();
        // A crash between saving the base snapshot and deleting the old files.
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, stale).unwrap();
        std::fs::create_dir_all(fact_file.parent().unwrap()).unwrap();
        std::fs::write(fact_file, stale_facts).unwrap();
        let mut saved = load();
        RegistryStore::new(&root, saved.label_checkpoint.clone()).load(&mut saved).unwrap();
        assert_eq!(saved.terminals[&id].labels, labels("checkpointed"));
        assert_eq!(saved.terminals[&id].turn, 8);
        std::fs::remove_dir_all(root).unwrap();
    }
}
