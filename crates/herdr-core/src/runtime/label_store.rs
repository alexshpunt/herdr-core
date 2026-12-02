//! Per-terminal label overrides for the current full snapshot.
use crate::paths::{read_state, write_atomic};
use crate::terminals::Registry;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

pub(super) type Labels = BTreeMap<String, String>;

#[derive(Serialize, Deserialize)]
struct Overlay<T, L> {
    checkpoint: T,
    labels: L,
}

pub(super) struct LabelStore {
    snapshot: PathBuf,
    overlays: PathBuf,
    checkpoint: Option<String>,
}

impl LabelStore {
    pub fn new(state: &Path, checkpoint: Option<String>) -> Self {
        Self { snapshot: state.join("terminals.json"), overlays: state.join("labels"), checkpoint }
    }

    pub fn load(&self, reg: &mut Registry) -> io::Result<()> {
        let Some(checkpoint) = &self.checkpoint else { return Ok(()) };
        let entries = match std::fs::read_dir(&self.overlays) {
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
            if let Some(overlay) = read_state::<Option<Overlay<String, Labels>>>(&path)?
                && &overlay.checkpoint == checkpoint
            {
                terminal.labels = overlay.labels;
            }
        }
        Ok(())
    }

    pub fn save_snapshot(&mut self, snapshot: &mut Registry) -> io::Result<()> {
        // Unlike a counter, this cannot reuse a checkpoint after an old core
        // rewrites the registry without the field.
        let checkpoint = crate::platform::random_hex();
        snapshot.label_checkpoint = Some(checkpoint.clone());
        write_atomic(&self.snapshot, &serde_json::to_vec(snapshot)?)?;
        self.checkpoint = Some(checkpoint);
        // A crash before cleanup is harmless: old overlays no longer match.
        if let Err(e) = std::fs::remove_dir_all(&self.overlays)
            && e.kind() != io::ErrorKind::NotFound
        {
            let _ = writeln!(io::stderr(), "core: cannot clean up checkpointed labels: {e}");
        }
        Ok(())
    }

    pub fn save_labels(&self, labels: &BTreeMap<u32, Labels>) -> io::Result<()> {
        if labels.is_empty() {
            return Ok(());
        }
        let checkpoint = self.checkpoint.as_deref().ok_or_else(|| io::Error::other("label checkpoint missing"))?;
        std::fs::create_dir_all(&self.overlays)?;
        for (id, labels) in labels {
            let bytes = serde_json::to_vec(&Overlay { checkpoint, labels })?;
            write_atomic(&self.overlays.join(format!("{id}.json")), &bytes)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replays_only_the_overlay_for_the_current_checkpoint() {
        let root = std::env::temp_dir().join(format!("hc-labels-{}", crate::platform::random_hex()));
        std::fs::create_dir_all(&root).unwrap();
        let mut store = LabelStore::new(&root, None);
        let mut reg = Registry::default();
        let id =
            reg.create(crate::terminals::NewTerminal { argv: vec!["sh".into()], ..Default::default() }, 0).unwrap();
        store.save_snapshot(&mut reg).unwrap();
        let labels = |value: &str| Labels::from([("app".into(), value.into())]);
        store.save_labels(&BTreeMap::from([(id, labels("first"))])).unwrap();
        store.save_labels(&BTreeMap::from([(id, labels("second"))])).unwrap();
        let file = root.join("labels").join(format!("{id}.json"));
        let stale = std::fs::read(&file).unwrap();
        let load = || read_state::<Registry>(&root.join("terminals.json")).unwrap();
        let mut saved = load();
        LabelStore::new(&root, saved.label_checkpoint.clone()).load(&mut saved).unwrap();
        assert_eq!(saved.terminals[&id].labels, labels("second"));

        saved.terminals.get_mut(&id).unwrap().labels = labels("checkpointed");
        store.save_snapshot(&mut saved).unwrap();
        // A crash between saving the base snapshot and deleting the old files.
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, stale).unwrap();
        let mut saved = load();
        LabelStore::new(&root, saved.label_checkpoint.clone()).load(&mut saved).unwrap();
        assert_eq!(saved.terminals[&id].labels, labels("checkpointed"));
        std::fs::remove_dir_all(root).unwrap();
    }
}
