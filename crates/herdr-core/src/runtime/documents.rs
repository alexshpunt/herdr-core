//! Versioned documents with per-name writes and a legacy checkpoint for clean rollback.
use super::Core;
use crate::api::{DocEntry, DocGetResult};
use crate::paths::{read_state, write_atomic_durable, write_synced_temp};
use crate::rpc::RpcError;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Write};
use std::ops::Bound::{Included, Unbounded};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::watch;

const CHECKPOINT: &str = "docs.json";
// Shared scratch names, none of which the loader treats as a live record.
const RETIRED_CHECKPOINT: &str = ".docs-retired";
const RETIRED_DOC: &str = ".retired";
const MAX_IMPORT_WORKERS: usize = 16;

#[derive(Default)]
enum Import {
    #[default]
    None,
    Pending(Vec<String>),
    Running(watch::Receiver<Option<io::Result<()>>>),
}

#[derive(serde::Serialize, serde::Deserialize)]
struct StoredDocument<T> {
    #[serde(flatten)]
    record: T,
    // On Windows, older writers did not publish with MOVEFILE_WRITE_THROUGH.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    durable: bool,
}

#[derive(Default)]
pub(crate) struct Documents {
    records: BTreeMap<String, DocGetResult>,
    has_checkpoint: bool,
    deleted_version_floor: u64,
    needs_checkpoint: bool,
    import: Import,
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
        let mut docs = Self { records, has_checkpoint, deleted_version_floor, ..Default::default() };
        let directory = state.join("docs");
        std::fs::create_dir_all(&directory)?;
        // Sync the directory's own entry before relying on its contents.
        crate::platform::sync_dir(state)?;
        cleanup_scratch(&state.join(RETIRED_CHECKPOINT));
        cleanup_scratch(&directory.join(RETIRED_DOC));
        for worker in 0..MAX_IMPORT_WORKERS {
            cleanup_scratch(&import_temp(state, worker));
        }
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
            // Unix syncs the whole directory before retiring the checkpoint.
            if (!cfg!(windows) || durable)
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
        // Reads and writes can use the merged map immediately. The worker
        // copies missing records before delete may retire the checkpoint.
        if !pending.is_empty() {
            docs.import = Import::Pending(pending.into_iter().collect());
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
            // in the per-name store if the second retirement fails. On Unix
            // this sync covers both the imported files and regular doc.set writes.
            crate::platform::sync_dir(&state.join("docs"))?;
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

impl Core {
    pub(crate) fn start_document_import(self: &Arc<Self>) -> Option<ImportWorker> {
        self.start_document_import_with(|_| {})
    }

    pub(super) fn start_document_import_with(
        self: &Arc<Self>,
        staged: impl Fn(&str) + Send + Sync + 'static,
    ) -> Option<ImportWorker> {
        let (ready, rx) = watch::channel(None);
        let names = {
            let mut st = self.lock();
            let Import::Pending(names) = &mut st.docs.import else { return None };
            let names = std::mem::take(names);
            st.docs.import = Import::Running(rx);
            names
        };
        let core = self.clone();
        let cancelled = Arc::new(AtomicBool::new(false));
        let flag = cancelled.clone();
        let task = tokio::task::spawn_blocking(move || {
            let result = core.import_checkpoint(names, &flag, staged);
            if let Err(e) = &result
                && e.kind() != io::ErrorKind::Interrupted
            {
                let _ = writeln!(io::stderr(), "core: cannot import legacy documents: {e}");
            }
            ready.send_replace(Some(result));
        });
        Some(ImportWorker { cancelled, task: Some(task) })
    }

    pub(crate) async fn wait_for_document_import(&self) -> Result<(), RpcError> {
        let unavailable = |reason: &dyn std::fmt::Display| {
            RpcError::new(
                "unavailable",
                format!("legacy document migration did not finish: {reason}"),
                "check the core log and restart after resolving any disk error",
            )
        };
        let mut rx = match &self.lock().docs.import {
            Import::None => return Ok(()),
            Import::Pending(_) => return Err(unavailable(&"worker not started")),
            Import::Running(rx) => rx.clone(),
        };
        let ready = rx.wait_for(Option::is_some).await.map_err(|e| unavailable(&e))?;
        ready.as_ref().unwrap().as_ref().map(|_| ()).map_err(|e| unavailable(e))
    }

    fn import_checkpoint(
        &self,
        names: Vec<String>,
        cancelled: &AtomicBool,
        staged: impl Fn(&str) + Sync,
    ) -> io::Result<()> {
        // With several writes in flight the filesystem can coalesce flushes.
        let workers = std::thread::available_parallelism()
            .map_or(1, std::num::NonZeroUsize::get)
            .min(MAX_IMPORT_WORKERS)
            .min(names.len().div_ceil(128));
        if workers < 2 {
            return self.import_batch(&names, 0, cancelled, &staged);
        }
        let staged = &staged;
        std::thread::scope(|scope| {
            let jobs: Vec<_> = names
                .chunks(names.len().div_ceil(workers))
                .enumerate()
                .map(|(worker, batch)| scope.spawn(move || self.import_batch(batch, worker, cancelled, staged)))
                .collect();
            for job in jobs {
                job.join().expect("document import worker panicked")?;
            }
            Ok(())
        })
    }

    fn import_batch(
        &self,
        names: &[String],
        worker: usize,
        cancelled: &AtomicBool,
        staged: &impl Fn(&str),
    ) -> io::Result<()> {
        let state = &self.paths.state;
        let temp = import_temp(state, worker);
        let result = names.iter().try_for_each(|name| {
            check_import_cancelled(cancelled)?;
            let record = self.lock().docs.records[name].clone();
            write_synced_temp(&temp, &record_bytes(&record)?)?;
            staged(name);
            check_import_cancelled(cancelled)?;

            // A successful CAS published its own file. Never replace that
            // file with the snapshot taken before writing this temp file.
            let st = self.lock();
            if st.docs.records[name].version == record.version {
                let path = record_path(state, name);
                if cfg!(windows) {
                    crate::platform::rename_durable(&temp, &path)?;
                } else {
                    std::fs::rename(&temp, path)?;
                }
            }
            Ok(())
        });
        cleanup_scratch(&temp);
        result
    }
}

pub(crate) struct ImportWorker {
    cancelled: Arc<AtomicBool>,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl ImportWorker {
    pub(crate) async fn stop(mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
    }
}

impl Drop for ImportWorker {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

fn check_import_cancelled(cancelled: &AtomicBool) -> io::Result<()> {
    if cancelled.load(Ordering::Relaxed) {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "core is stopping"));
    }
    Ok(())
}

fn import_temp(state: &Path, worker: usize) -> PathBuf {
    state.join("docs").join(format!(".import-{worker}"))
}

fn record_path(state: &Path, name: &str) -> PathBuf {
    state.join("docs").join(format!("doc-{name}.json"))
}

fn record_bytes(record: &DocGetResult) -> io::Result<Vec<u8>> {
    Ok(serde_json::to_vec(&StoredDocument { record, durable: cfg!(windows) })?)
}

fn write_record(state: &Path, name: &str, record: &DocGetResult) -> io::Result<()> {
    let path = record_path(state, name);
    let bytes = record_bytes(record)?;
    if cfg!(windows) { write_atomic_durable(&path, &bytes) } else { crate::paths::write_atomic(&path, &bytes) }
}

fn retire(path: &Path, scratch: &Path) -> io::Result<()> {
    match crate::platform::rename_durable(path, scratch) {
        // A prior rename may have succeeded but failed to sync the directory.
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            crate::platform::sync_dir(path.parent().expect("retired state file has a parent"))?;
        }
        result => result?,
    }
    cleanup_scratch(scratch);
    Ok(())
}

fn cleanup_scratch(path: &Path) {
    if let Err(e) = std::fs::remove_file(path)
        && e.kind() != io::ErrorKind::NotFound
    {
        let _ = writeln!(io::stderr(), "core: cannot clean up document scratch file at {}: {e}", path.display());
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
