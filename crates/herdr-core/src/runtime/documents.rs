//! Versioned documents with per-name writes and a legacy checkpoint for rollback.
use crate::api::{DocEntry, DocGetResult};
use crate::paths::{read_state, write_atomic, write_atomic_durable};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Write};
use std::ops::Bound::{Included, Unbounded};
use std::path::{Path, PathBuf};

#[derive(Default)]
pub(crate) struct Documents {
    records: BTreeMap<String, DocGetResult>,
    checkpoint_names: BTreeSet<String>,
    deleted_version_floor: u64,
    needs_checkpoint: bool,
}

impl Documents {
    pub fn load(state: &Path) -> io::Result<Self> {
        // Resetting this on corruption could let a pre-delete CAS succeed.
        let deleted_version_floor = read_state(&state.join("docs-floor.json"))?;
        let records: BTreeMap<String, DocGetResult> = read_or_quarantine(&state.join("docs.json"));
        let checkpoint_names = records.keys().cloned().collect();
        let mut docs = Self { records, checkpoint_names, deleted_version_floor, needs_checkpoint: false };
        let entries = match std::fs::read_dir(state.join("docs")) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(docs),
            entries => entries?,
        };
        for entry in entries {
            let entry = entry?;
            let file = entry.file_name();
            let Some(name) = file.to_str().and_then(|n| n.strip_prefix("doc-")?.strip_suffix(".json")) else {
                continue;
            };
            if crate::addr::check_name(name).is_err() {
                continue;
            }
            if let Some(record) = read_or_quarantine::<Option<DocGetResult>>(&entry.path())
                // On an equal version the legacy checkpoint wins, including after a downgrade.
                && docs.records.get(name).is_none_or(|old| record.version > old.version)
            {
                docs.records.insert(name.to_owned(), record);
                docs.needs_checkpoint = true;
            }
        }
        Ok(docs)
    }

    pub fn get(&self, name: &str) -> Option<&DocGetResult> {
        self.records.get(name)
    }

    pub fn deleted_version_floor(&self) -> u64 {
        self.deleted_version_floor
    }

    pub fn list(&self, prefix: &str) -> Vec<DocEntry> {
        self.records
            .range::<str, _>((Included(prefix), Unbounded))
            .take_while(|(name, _)| name.starts_with(prefix))
            .map(|(name, record)| DocEntry { name: name.clone(), version: record.version })
            .collect()
    }

    /// The caller validates the name and holds the core lock through CAS and event publication.
    pub fn save(&mut self, state: &Path, name: &str, record: DocGetResult) -> io::Result<()> {
        let directory = state.join("docs");
        std::fs::create_dir_all(&directory)?;
        write_atomic(&record_path(state, name), &serde_json::to_vec(&record)?)?;
        self.records.insert(name.to_owned(), record);
        self.needs_checkpoint = true;
        Ok(())
    }

    /// The caller has validated the name and confirmed its current version under the core lock.
    pub fn delete(&mut self, state: &Path, name: &str, version: u64) -> io::Result<()> {
        // Raise the shared floor first. Once neither copy exists, we no longer
        // have a per-name version to guard against a stale CAS.
        if version > self.deleted_version_floor {
            write_atomic_durable(&state.join("docs-floor.json"), &serde_json::to_vec(&version)?)?;
            self.deleted_version_floor = version;
        }

        // Prune the rollback checkpoint before unlinking the per-name copy,
        // so a restart after unlink cannot resurrect a checkpointed record.
        if self.checkpoint_names.contains(name) {
            let path = state.join("docs.json");
            let mut checkpoint: BTreeMap<String, DocGetResult> = read_state(&path)?;
            checkpoint.remove(name);
            write_atomic_durable(&path, &serde_json::to_vec(&checkpoint)?)?;
            self.checkpoint_names.remove(name);
            // If unlink fails, a clean stop must put the still-live entry back
            // in the checkpoint for older cores.
            self.needs_checkpoint = true;
        }

        match std::fs::remove_file(record_path(state, name)) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        self.records.remove(name);
        Ok(())
    }

    pub fn checkpoint(&mut self, state: &Path) -> io::Result<()> {
        if self.needs_checkpoint {
            write_atomic(&state.join("docs.json"), &serde_json::to_vec(&self.records)?)?;
            self.checkpoint_names = self.records.keys().cloned().collect();
            self.needs_checkpoint = false;
        }
        Ok(())
    }
}

fn record_path(state: &Path, name: &str) -> PathBuf {
    state.join("docs").join(format!("doc-{name}.json"))
}

fn read_or_quarantine<T: serde::de::DeserializeOwned + Default>(path: &Path) -> T {
    read_state(path).unwrap_or_else(|e| {
        let _ = writeln!(io::stderr(), "core: cannot load documents: {e}");
        if let Some(extension) = path.extension()
            && let Err(e) = std::fs::rename(path, path.with_extension(format!("{}.bad", extension.to_string_lossy())))
        {
            let _ = writeln!(io::stderr(), "core: cannot quarantine documents: {e}");
        }
        T::default()
    })
}
