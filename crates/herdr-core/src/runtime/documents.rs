//! Versioned documents with per-name writes and a legacy checkpoint for clean rollback.
use crate::api::{DocEntry, DocGetResult};
use crate::paths::{read_state, write_atomic_durable};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Write};
use std::ops::Bound::{Included, Unbounded};
use std::path::{Path, PathBuf};

const CHECKPOINT: &str = "docs.json";
// Shared scratch names, neither of which the loader treats as a live record.
const RETIRED_CHECKPOINT: &str = ".docs-retired";
const RETIRED_DOC: &str = ".retired";

#[derive(serde::Serialize, serde::Deserialize)]
struct StoredDocument<T> {
    #[serde(flatten)]
    record: T,
    // Older writers synced file contents but not the rename that published them.
    #[serde(default)]
    durable: bool,
}

#[derive(Default)]
pub(crate) struct Documents {
    records: BTreeMap<String, DocGetResult>,
    has_checkpoint: bool,
    deleted_version_floor: u64,
    needs_checkpoint: bool,
}

impl Documents {
    pub fn load(state: &Path) -> io::Result<Self> {
        // Resetting this on corruption could let a pre-delete CAS succeed.
        let deleted_version_floor = read_state(&state.join("docs-floor.json"))?;
        let checkpoint_path = state.join(CHECKPOINT);
        let checkpoint = read_or_quarantine::<Option<BTreeMap<String, DocGetResult>>>(&checkpoint_path);
        let has_checkpoint = checkpoint.is_some() || checkpoint_path.try_exists()?;
        let mut records = checkpoint.unwrap_or_default();
        records.retain(|name, _| crate::addr::check_name(name).is_ok());
        let mut pending: BTreeSet<_> = records.keys().cloned().collect();
        let mut docs = Self { records, has_checkpoint, deleted_version_floor, needs_checkpoint: false };
        let directory = state.join("docs");
        std::fs::create_dir_all(&directory)?;
        // Sync the directory's own entry before relying on its contents.
        crate::platform::sync_dir(state)?;
        cleanup_retired(&state.join(RETIRED_CHECKPOINT));
        cleanup_retired(&directory.join(RETIRED_DOC));
        for entry in std::fs::read_dir(&directory)? {
            let entry = entry?;
            let file = entry.file_name();
            let Some(name) = file.to_str().and_then(|n| n.strip_prefix("doc-")?.strip_suffix(".json")) else {
                continue;
            };
            if crate::addr::check_name(name).is_err() {
                continue;
            }
            let Some(StoredDocument { record, durable }) =
                read_or_quarantine::<Option<StoredDocument<DocGetResult>>>(&entry.path())
            else {
                continue;
            };
            let legacy = docs.records.get(name);
            // On an equal version the legacy checkpoint wins, including after a downgrade.
            let overlay_wins = legacy.is_none_or(|old| record.version > old.version);
            if durable
                && (overlay_wins
                    || legacy.is_some_and(|old| old.version == record.version && old.value == record.value))
            {
                pending.remove(name);
            }
            if overlay_wins {
                docs.records.insert(name.to_owned(), record);
                docs.needs_checkpoint = true;
            }
        }
        // Every live checkpoint entry needs an independent durable copy before
        // delete can retire the entire checkpoint in one move. Startup (not the
        // first RPC) does the import, and only writes missing or changed records.
        import_checkpoint(state, &docs.records, pending)?;
        // A previous process may have published a file but died before syncing
        // its directory. Cover files we didn't have to rewrite as well.
        crate::platform::sync_dir(&directory)?;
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
        write_record(state, name, &record)?;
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

        if self.has_checkpoint {
            // Remove the checkpoint first; the current version stays accessible
            // in the per-name store if the second retirement fails.
            self.needs_checkpoint = true;
            retire(&state.join(CHECKPOINT), &state.join(RETIRED_CHECKPOINT))?;
            self.has_checkpoint = false;
        }
        retire(&record_path(state, name), &state.join("docs").join(RETIRED_DOC))?;
        self.records.remove(name);
        self.needs_checkpoint = true;
        Ok(())
    }

    pub fn checkpoint(&mut self, state: &Path) -> io::Result<()> {
        if self.needs_checkpoint {
            write_atomic_durable(&state.join(CHECKPOINT), &serde_json::to_vec(&self.records)?)?;
            self.has_checkpoint = true;
            self.needs_checkpoint = false;
        }
        Ok(())
    }
}

fn import_checkpoint(
    state: &Path,
    records: &BTreeMap<String, DocGetResult>,
    pending: BTreeSet<String>,
) -> io::Result<()> {
    // Let the filesystem coalesce flushes for different files in a large
    // import instead of making startup wait for each flush in isolation.
    let workers = std::thread::available_parallelism()
        .map_or(1, std::num::NonZeroUsize::get)
        .min(16)
        .min(pending.len().div_ceil(128));
    if workers < 2 {
        return pending.into_iter().try_for_each(|name| write_record(state, &name, &records[&name]));
    }
    let names: Vec<_> = pending.into_iter().collect();
    std::thread::scope(|scope| {
        let jobs: Vec<_> = names
            .chunks(names.len().div_ceil(workers))
            .map(|batch| {
                scope.spawn(move || batch.iter().try_for_each(|name| write_record(state, name, &records[name])))
            })
            .collect();
        for job in jobs {
            job.join().expect("document import worker panicked")?;
        }
        Ok(())
    })
}

fn record_path(state: &Path, name: &str) -> PathBuf {
    state.join("docs").join(format!("doc-{name}.json"))
}

fn write_record(state: &Path, name: &str, record: &DocGetResult) -> io::Result<()> {
    let stored = StoredDocument { record, durable: true };
    write_atomic_durable(&record_path(state, name), &serde_json::to_vec(&stored)?)
}

fn retire(path: &Path, scratch: &Path) -> io::Result<()> {
    match crate::platform::rename_durable(path, scratch) {
        // A prior rename may have succeeded but failed to sync the directory.
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            crate::platform::sync_dir(path.parent().expect("retired state file has a parent"))?;
        }
        result => result?,
    }
    cleanup_retired(scratch);
    Ok(())
}

fn cleanup_retired(path: &Path) {
    if let Err(e) = std::fs::remove_file(path)
        && e.kind() != io::ErrorKind::NotFound
    {
        let _ = writeln!(io::stderr(), "core: cannot clean up retired document state at {}: {e}", path.display());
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
