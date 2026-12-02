//! Ordered registry persistence, without disk IO on the core state lock.
use super::registry_store::{Labels, RegistryStore, TerminalFacts};
use crate::terminals::Registry;
use std::collections::BTreeMap;
use std::io::{self, Write};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use tokio::sync::watch;

const LABEL_BATCH_WINDOW: Duration = Duration::from_millis(20);
const FIRST_RETRY: Duration = Duration::from_millis(100);
const MAX_RETRY: Duration = Duration::from_secs(5);

pub(super) struct RegistryWriter {
    queue: Arc<(Mutex<Pending>, Condvar)>,
    completed: watch::Receiver<Completion>,
    worker: Option<JoinHandle<()>>,
}

#[derive(Default)]
struct Pending {
    latest: Option<Batch>,
    submitted: u64,
    closed: bool,
}

pub(super) struct Batch {
    version: u64,
    deadline: Instant,
    snapshot: Option<Registry>,
    labels: BTreeMap<u32, Labels>,
    facts: BTreeMap<u32, TerminalFacts>,
}

impl Batch {
    fn new(version: u64, deadline: Instant) -> Self {
        Self { version, deadline, snapshot: None, labels: BTreeMap::new(), facts: BTreeMap::new() }
    }

    fn retry(self, pending: &mut Option<Self>) {
        let Some(newer) = pending else {
            *pending = Some(self);
            return;
        };
        // A newer full snapshot includes the failed overrides.
        if newer.snapshot.is_none() {
            newer.snapshot = self.snapshot;
            for (id, labels) in self.labels {
                newer.labels.entry(id).or_insert(labels);
            }
            for (id, facts) in self.facts {
                newer.facts.entry(id).or_insert(facts);
            }
        }
    }
}

#[derive(Default)]
struct Completion {
    saved: u64,
    failed: Option<(u64, String)>,
}

impl RegistryWriter {
    pub fn new(mut store: RegistryStore) -> io::Result<Self> {
        Self::start(move |batch| {
            if let Some(snapshot) = &mut batch.snapshot {
                store.save_snapshot(snapshot)?;
                batch.snapshot = None; // An override failure must not redo this checkpoint.
            }
            let facts = store.save_facts(&batch.facts);
            if facts.is_ok() {
                batch.facts.clear();
            }
            let labels = store.save_labels(&batch.labels);
            if labels.is_ok() {
                batch.labels.clear();
            }
            facts.and(labels)
        })
    }

    pub(super) fn start(mut write: impl FnMut(&mut Batch) -> io::Result<()> + Send + 'static) -> io::Result<Self> {
        let queue = Arc::new((Mutex::new(Pending::default()), Condvar::new()));
        let (done, completed) = watch::channel(Completion::default());
        let work = queue.clone();
        let worker = std::thread::Builder::new().name("registry-writer".into()).spawn(move || {
            let (mutex, changed) = &*work;
            let mut pending = mutex.lock().unwrap();
            let mut retry = FIRST_RETRY;
            loop {
                if let Some(batch) = &pending.latest {
                    // A fixed window bounds latency even if new labels keep arriving.
                    let delay = batch.deadline.saturating_duration_since(Instant::now());
                    if batch.snapshot.is_none() && !pending.closed && !delay.is_zero() {
                        pending = changed.wait_timeout(pending, delay).unwrap().0;
                        continue;
                    }
                    let mut batch = pending.latest.take().expect("pending batch");
                    drop(pending);
                    let result = write(&mut batch);
                    if let Err(e) = &result {
                        let _ = writeln!(io::stderr(), "core: cannot save terminals: {e}");
                    }
                    pending = mutex.lock().unwrap();
                    match result {
                        Ok(()) => {
                            done.send_replace(Completion { saved: batch.version, failed: None });
                            retry = FIRST_RETRY;
                        }
                        Err(e) => {
                            done.send_modify(|done| done.failed = Some((batch.version, e.to_string())));
                            if !pending.closed {
                                batch.retry(&mut pending.latest);
                                pending = changed.wait_timeout_while(pending, retry, |p| !p.closed).unwrap().0;
                                retry = (retry * 2).min(MAX_RETRY);
                            }
                        }
                    }
                } else if pending.closed {
                    break;
                } else {
                    pending = changed.wait(pending).unwrap();
                }
            }
        })?;
        Ok(Self { queue, completed, worker: Some(worker) })
    }

    /// Called under the core lock: snapshots enter the queue in state order.
    pub fn save(&self, snapshot: Registry) {
        let (mutex, changed) = &*self.queue;
        let mut pending = mutex.lock().unwrap();
        pending.submitted += 1;
        pending.latest = Some(Batch { snapshot: Some(snapshot), ..Batch::new(pending.submitted, Instant::now()) });
        changed.notify_one();
    }

    pub fn save_labels(&self, id: u32, labels: Labels) {
        let (mutex, changed) = &*self.queue;
        let mut pending = mutex.lock().unwrap();
        pending.submitted += 1;
        let version = pending.submitted;
        let batch = pending.latest.get_or_insert_with(|| Batch::new(version, Instant::now() + LABEL_BATCH_WINDOW));
        batch.version = version;
        batch.labels.insert(id, labels);
        changed.notify_one();
    }

    pub fn save_facts(&self, facts: BTreeMap<u32, TerminalFacts>) {
        if facts.is_empty() {
            return;
        }
        let (mutex, changed) = &*self.queue;
        let mut pending = mutex.lock().unwrap();
        pending.submitted += 1;
        let version = pending.submitted;
        let now = Instant::now();
        let batch = pending.latest.get_or_insert_with(|| Batch::new(version, now));
        batch.version = version;
        batch.deadline = now; // Never wait for the label batching window.
        batch.facts.extend(facts);
        changed.notify_one();
    }

    /// Wait for the current submission, not for unrelated future saves. Never hold the core lock.
    pub async fn flush(&self) -> io::Result<()> {
        let version = self.queue.0.lock().unwrap().submitted;
        let mut completed = self.completed.clone();
        let result = completed
            .wait_for(|done| done.saved >= version || done.failed.as_ref().is_some_and(|(v, _)| *v >= version))
            .await
            .map_err(|_| io::Error::other("registry writer stopped"))?;
        if result.saved >= version {
            Ok(())
        } else {
            Err(io::Error::other(result.failed.as_ref().expect("failed version").1.clone()))
        }
    }
}

impl Drop for RegistryWriter {
    fn drop(&mut self) {
        let (mutex, changed) = &*self.queue;
        mutex.lock().unwrap().closed = true;
        changed.notify_one();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn snapshot(next_id: u32) -> Registry {
        Registry { next_id, ..Default::default() }
    }

    #[test]
    fn a_slow_write_keeps_only_the_newest_pending_snapshot_and_drop_flushes_it() {
        let (started, writes) = mpsc::channel();
        let (release, blocked) = mpsc::channel();
        let writer = RegistryWriter::start(move |batch| {
            started.send(batch.snapshot.as_ref().unwrap().next_id).unwrap();
            blocked.recv_timeout(Duration::from_secs(5)).unwrap();
            Ok(())
        })
        .unwrap();
        writer.save(snapshot(1));
        assert_eq!(writes.recv_timeout(Duration::from_secs(5)).unwrap(), 1);
        writer.save(snapshot(2));
        writer.save(snapshot(3));
        let (finished, done) = mpsc::channel();
        let closing = std::thread::spawn(move || {
            drop(writer);
            finished.send(()).unwrap();
        });
        assert!(done.try_recv().is_err());
        release.send(()).unwrap();
        assert_eq!(writes.recv_timeout(Duration::from_secs(5)).unwrap(), 3);
        assert!(done.try_recv().is_err());
        release.send(()).unwrap();
        done.recv_timeout(Duration::from_secs(5)).unwrap();
        closing.join().unwrap();
        assert!(writes.try_recv().is_err());
    }

    #[tokio::test]
    async fn flush_waits_for_the_atomic_replacement() {
        let root = std::env::temp_dir().join(format!("hc-writer-{}", crate::platform::random_hex()));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("terminals.json");
        let writer = RegistryWriter::new(RegistryStore::new(&root, None)).unwrap();
        writer.save(snapshot(1));
        writer.save(snapshot(2));
        writer.flush().await.unwrap();
        assert_eq!(crate::paths::read_state::<Registry>(&path).unwrap().next_id, 2);
        assert!(!path.with_extension("tmp").exists());
        drop(writer);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn a_flush_does_not_wait_for_later_snapshots() {
        let (started, writes) = mpsc::channel();
        let (release, blocked) = mpsc::channel();
        let writer = RegistryWriter::start(move |batch| {
            started.send(batch.snapshot.as_ref().unwrap().next_id).unwrap();
            blocked.recv_timeout(Duration::from_secs(5)).unwrap();
            Ok(())
        })
        .unwrap();
        writer.save(snapshot(1));
        assert_eq!(writes.recv_timeout(Duration::from_secs(5)).unwrap(), 1);
        {
            let waiting = writer.flush();
            tokio::pin!(waiting);
            assert!(tokio::time::timeout(Duration::from_millis(10), &mut waiting).await.is_err());
            writer.save(snapshot(2));
            release.send(()).unwrap();
            assert_eq!(writes.recv_timeout(Duration::from_secs(5)).unwrap(), 2);
            tokio::time::timeout(Duration::from_secs(1), &mut waiting).await.unwrap().unwrap();
        }
        release.send(()).unwrap();
        drop(writer);
    }

    #[tokio::test]
    async fn a_failed_flush_reports_the_error_and_retries_the_newest_snapshot() {
        let (started, writes) = mpsc::channel();
        let (release, blocked) = mpsc::channel();
        let writer = RegistryWriter::start(move |batch| {
            started.send(batch.snapshot.as_ref().unwrap().next_id).unwrap();
            blocked.recv_timeout(Duration::from_secs(5)).unwrap()
        })
        .unwrap();
        writer.save(snapshot(1));
        assert_eq!(writes.recv_timeout(Duration::from_secs(5)).unwrap(), 1);
        let first = writer.flush();
        tokio::pin!(first);
        assert!(tokio::time::timeout(Duration::from_millis(10), &mut first).await.is_err());
        writer.save(snapshot(2));
        writer.save(snapshot(3));
        release.send(Err(io::Error::other("disk failed"))).unwrap();
        assert_eq!(first.await.unwrap_err().to_string(), "disk failed");
        assert_eq!(writes.recv_timeout(Duration::from_secs(5)).unwrap(), 3);
        release.send(Ok(())).unwrap();
        writer.flush().await.unwrap();
    }

    #[tokio::test]
    async fn a_failed_label_batch_merges_untouched_ids_and_keeps_newer_values() {
        let labels = |value: &str| Labels::from([("app".into(), value.into())]);
        let (started, writes) = mpsc::channel();
        let (release, blocked) = mpsc::channel();
        let writer = RegistryWriter::start(move |batch| {
            assert!(batch.snapshot.is_none());
            started.send(batch.labels.clone()).unwrap();
            blocked.recv_timeout(Duration::from_secs(5)).unwrap()
        })
        .unwrap();

        writer.save_labels(1, labels("old"));
        assert_eq!(writes.recv_timeout(Duration::from_secs(5)).unwrap(), BTreeMap::from([(1, labels("old"))]));
        let first = writer.flush();
        tokio::pin!(first);
        assert!(tokio::time::timeout(Duration::from_millis(5), &mut first).await.is_err());
        writer.save_labels(2, labels("discarded"));
        writer.save_labels(2, labels("latest"));
        release.send(Err(io::Error::other("disk failed"))).unwrap();
        assert_eq!(first.await.unwrap_err().to_string(), "disk failed");
        assert_eq!(
            writes.recv_timeout(Duration::from_secs(5)).unwrap(),
            BTreeMap::from([(1, labels("old")), (2, labels("latest"))])
        );
        release.send(Ok(())).unwrap();
        writer.flush().await.unwrap();
    }

    #[tokio::test]
    async fn a_snapshot_supersedes_earlier_label_updates_but_not_later_ones() {
        let labels = |value: &str| Labels::from([("app".into(), value.into())]);
        let (started, writes) = mpsc::channel();
        let (release, blocked) = mpsc::channel();
        let writer = RegistryWriter::start(move |batch| {
            started.send((batch.snapshot.as_ref().map(|r| r.next_id), batch.labels.clone())).unwrap();
            blocked.recv_timeout(Duration::from_secs(5)).unwrap();
            Ok(())
        })
        .unwrap();

        writer.save(snapshot(1));
        assert_eq!(writes.recv_timeout(Duration::from_secs(5)).unwrap(), (Some(1), BTreeMap::new()));
        writer.save_labels(1, labels("included in snapshot"));
        writer.save(snapshot(2));
        writer.save_labels(2, labels("older"));
        writer.save_labels(2, labels("latest"));
        writer.save_labels(3, labels("other"));
        release.send(()).unwrap();
        assert_eq!(
            writes.recv_timeout(Duration::from_secs(5)).unwrap(),
            (Some(2), BTreeMap::from([(2, labels("latest")), (3, labels("other"))]))
        );
        release.send(()).unwrap();
        writer.flush().await.unwrap();
    }

    fn fact(turn: u64) -> TerminalFacts {
        let mut reg = Registry::default();
        let id =
            reg.create(crate::terminals::NewTerminal { argv: vec!["sh".into()], ..Default::default() }, 0).unwrap();
        let t = reg.terminals.get_mut(&id).unwrap();
        t.turn = turn;
        TerminalFacts::capture(t)
    }

    #[tokio::test]
    async fn failed_facts_keep_other_ids_and_do_not_replace_newer_facts_or_labels() {
        let (started, writes) = mpsc::channel();
        let (release, blocked) = mpsc::channel();
        let writer = RegistryWriter::start(move |batch| {
            assert!(batch.snapshot.is_none());
            started.send((batch.facts.clone(), batch.labels.clone())).unwrap();
            blocked.recv_timeout(Duration::from_secs(5)).unwrap()
        })
        .unwrap();
        writer.save_facts(BTreeMap::from([(1, fact(1)), (2, fact(2))]));
        assert_eq!(
            writes.recv_timeout(Duration::from_secs(5)).unwrap(),
            (BTreeMap::from([(1, fact(1)), (2, fact(2))]), BTreeMap::new())
        );
        let first = writer.flush();
        tokio::pin!(first);
        assert!(tokio::time::timeout(Duration::from_millis(10), &mut first).await.is_err());
        let labels = Labels::from([("app".into(), "latest".into())]);
        writer.save_labels(2, labels.clone());
        writer.save_facts(BTreeMap::from([(2, fact(3))]));
        release.send(Err(io::Error::other("facts failed"))).unwrap();
        assert_eq!(first.await.unwrap_err().to_string(), "facts failed");
        assert_eq!(
            writes.recv_timeout(Duration::from_secs(5)).unwrap(),
            (BTreeMap::from([(1, fact(1)), (2, fact(3))]), BTreeMap::from([(2, labels)]))
        );
        release.send(Ok(())).unwrap();
        writer.flush().await.unwrap();
    }

    #[tokio::test]
    async fn a_new_checkpoint_supersedes_failed_facts_but_keeps_later_facts() {
        let (started, writes) = mpsc::channel();
        let (release, blocked) = mpsc::channel();
        let writer = RegistryWriter::start(move |batch| {
            started.send((batch.snapshot.as_ref().map(|r| r.next_id), batch.facts.clone())).unwrap();
            blocked.recv_timeout(Duration::from_secs(5)).unwrap()
        })
        .unwrap();
        writer.save_facts(BTreeMap::from([(1, fact(1))]));
        assert_eq!(writes.recv_timeout(Duration::from_secs(5)).unwrap(), (None, BTreeMap::from([(1, fact(1))])));
        writer.save_facts(BTreeMap::from([(2, fact(2))]));
        writer.save(snapshot(4));
        writer.save_facts(BTreeMap::from([(3, fact(3))]));
        release.send(Err(io::Error::other("facts failed"))).unwrap();
        assert_eq!(writes.recv_timeout(Duration::from_secs(5)).unwrap(), (Some(4), BTreeMap::from([(3, fact(3))])));
        release.send(Ok(())).unwrap();
        writer.flush().await.unwrap();
    }
}
