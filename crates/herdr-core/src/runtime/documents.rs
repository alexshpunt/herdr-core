//! Versioned documents with per-name writes and a legacy checkpoint for rollback.
use crate::api::{DocEntry, DocGetResult};
use crate::paths::{read_state, write_atomic, write_atomic_durable};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Write};
use std::ops::Bound::{Included, Unbounded};
use std::path::{Path, PathBuf};

// One scratch name for the whole store, outside the doc-*.json namespace.
const RETIRED_DOC: &str = ".retired";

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
        let directory = state.join("docs");
        let entries = match std::fs::read_dir(&directory) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(docs),
            entries => entries?,
        };
        cleanup_retired(&directory);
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

        let path = state.join("docs.json");
        let mut checkpoint = if self.checkpoint_names.contains(name) {
            Some(read_state::<BTreeMap<String, DocGetResult>>(&path)?)
        } else {
            None
        };
        // Remove the older copy first. Either copy can be newer after a downgrade.
        // On interruption the surviving copy must not expose an older CAS version.
        let retire_first =
            checkpoint.as_ref().and_then(|records| records.get(name)).is_some_and(|r| r.version == version);
        if retire_first {
            retire(state, name)?;
        }
        if let Some(checkpoint) = checkpoint.as_mut() {
            checkpoint.remove(name);
            // Even a failed durable write may have replaced the checkpoint.
            // A clean stop must put the still-live entry back if deletion fails.
            self.needs_checkpoint = true;
            write_atomic_durable(&path, &serde_json::to_vec(checkpoint)?)?;
            self.checkpoint_names.remove(name);
        }
        if !retire_first {
            retire(state, name)?;
        }
        self.records.remove(name);
        cleanup_retired(&state.join("docs"));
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

fn retire(state: &Path, name: &str) -> io::Result<()> {
    let directory = state.join("docs");
    match crate::platform::rename_durable(&record_path(state, name), &directory.join(RETIRED_DOC)) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            // A legacy-only record has no file. On Unix this may also be a retry
            // after rename succeeded but the directory sync failed.
            #[cfg(unix)]
            match std::fs::File::open(directory) {
                Ok(dir) => dir.sync_all()?,
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
            Ok(())
        }
        result => result,
    }
}

fn cleanup_retired(directory: &Path) {
    if let Err(e) = std::fs::remove_file(directory.join(RETIRED_DOC))
        && e.kind() != io::ErrorKind::NotFound
    {
        let _ = writeln!(io::stderr(), "core: cannot clean up retired document: {e}");
    }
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
