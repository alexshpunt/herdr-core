//! Opt-in RPC accounting. A sample can finish only in the window it started in.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Instant;

pub(crate) const ENV: &str = "HC_RPC_STATS";
const METHOD: &str = "server.stats";
const MAX_DOC_PREFIXES: usize = 128;
const MAX_CALLERS: usize = 256;
const TOP_CALLERS: usize = 10;

#[derive(Default, Deserialize, JsonSchema)]
pub(crate) struct StatsParams {
    /// Enable a fresh counting window, or disable counting and freeze the snapshot. Omit to keep the current mode.
    pub enable: Option<bool>,
    /// Clear the current counts without changing whether counting is enabled.
    #[serde(default)]
    pub reset: bool,
}

#[derive(Serialize, JsonSchema)]
pub(crate) struct StatsResult {
    enabled: bool,
    methods: Vec<MethodStats>,
}

#[derive(Serialize, JsonSchema)]
struct MethodStats {
    method: &'static str,
    /// First dotted component for document RPCs; null when ungrouped or the prefix limit was reached.
    doc_prefix: Option<String>,
    #[serde(flatten)]
    counters: Counters,
    /// Up to 10 callers ranked by call count, with deterministic tie breaking.
    callers: Vec<CallerStats>,
    /// Calls from identities outside the reported top callers.
    other_calls: u64,
}

#[derive(Serialize, JsonSchema)]
struct CallerStats {
    /// Socket peer PID (pid:N), established peer or machine route (route:NAME), or unknown.
    caller: String,
    #[serde(flatten)]
    counters: Counters,
}

#[derive(Clone, Copy, Default, Serialize, JsonSchema)]
struct Counters {
    calls: u64,
    /// JSON payload bytes, excluding the line or frame delimiter.
    request_bytes: u64,
    /// JSON reply bytes produced, excluding the delimiter. No reply contributes zero.
    reply_bytes: u64,
    /// Elapsed handling time, including waits; not CPU time.
    total_handling_ns: u64,
    max_handling_ns: u64,
}

impl Counters {
    fn add(&mut self, request_bytes: usize, reply_bytes: usize, ns: u64) {
        self.calls = self.calls.saturating_add(1);
        self.request_bytes = self.request_bytes.saturating_add(request_bytes as u64);
        self.reply_bytes = self.reply_bytes.saturating_add(reply_bytes as u64);
        self.total_handling_ns = self.total_handling_ns.saturating_add(ns);
        self.max_handling_ns = self.max_handling_ns.max(ns);
    }
}

#[derive(Default)]
struct Bucket {
    counters: Counters,
    callers: BTreeMap<String, Counters>,
}

type Groups = BTreeMap<&'static str, BTreeMap<Option<String>, Bucket>>;

#[derive(Default)]
pub(crate) struct Stats {
    // Odd epochs count, even epochs do not. Control changes advance the epoch
    // under the groups lock, so a call finishing after reset cannot repopulate it.
    epoch: AtomicU64,
    groups: Mutex<Groups>,
}

pub(crate) struct Sample<'a> {
    stats: &'a Stats,
    epoch: u64,
    started: Instant,
    method: &'static str,
    doc_prefix: Option<&'a str>,
    caller: String,
    request_bytes: usize,
    reply_bytes: usize,
}

pub(crate) fn caller(route: Option<&str>, pid: Option<u32>) -> String {
    if let Some(name) = route {
        format!("route:{name:.64}")
    } else if let Some(pid) = pid {
        format!("pid:{pid}")
    } else {
        "unknown".into()
    }
}

impl Stats {
    #[inline]
    pub(crate) fn begin<'a>(
        &'a self,
        method: &str,
        request: &'a Value,
        source: impl FnOnce() -> (String, usize),
    ) -> Option<Sample<'a>> {
        let epoch = self.epoch.load(Relaxed);
        if epoch & 1 == 0 || method == METHOD {
            return None;
        }
        let method = match method {
            "$/cancelRequest" => "$/cancelRequest",
            "$/orphaned" => "$/orphaned",
            "notes" => "notes",
            method => crate::api::METHOD_NAMES.iter().copied().find(|&m| m == method).unwrap_or("<unknown>"),
        };
        let (caller, request_bytes) = source();
        let doc_prefix = if method.starts_with("doc.") {
            let key = if method == "doc.list" { "prefix" } else { "name" };
            request["params"][key].as_str().and_then(document_prefix)
        } else {
            None
        };
        Some(Sample {
            stats: self,
            epoch,
            started: Instant::now(),
            method,
            doc_prefix,
            caller,
            request_bytes,
            reply_bytes: 0,
        })
    }

    pub(crate) fn snapshot(&self, params: StatsParams) -> StatsResult {
        let mut groups = self.groups.lock().unwrap_or_else(|p| p.into_inner());
        let epoch = self.epoch.load(Relaxed);
        let was_enabled = epoch & 1 == 1;
        let enabled = params.enable.unwrap_or(was_enabled);
        if params.reset || (enabled && !was_enabled) {
            groups.clear();
        }
        if enabled != was_enabled || params.reset {
            self.epoch.store(epoch.wrapping_add(if enabled != was_enabled { 1 } else { 2 }), Relaxed);
        }
        let methods = groups
            .iter()
            .flat_map(|(&method, prefixes)| {
                prefixes.iter().map(move |(prefix, bucket)| bucket.snapshot(method, prefix.clone()))
            })
            .collect();
        StatsResult { enabled, methods }
    }
}

fn document_prefix(name: &str) -> Option<&str> {
    let prefix = name.split('.').next()?;
    (prefix.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && prefix.len() <= 32
        && prefix.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_')))
    .then_some(prefix)
}

impl Bucket {
    fn snapshot(&self, method: &'static str, doc_prefix: Option<String>) -> MethodStats {
        let mut ranked: Vec<_> = self.callers.iter().collect();
        ranked.sort_unstable_by_key(|(name, counters)| (std::cmp::Reverse(counters.calls), *name));
        let callers: Vec<_> = ranked
            .into_iter()
            .take(TOP_CALLERS)
            .map(|(caller, &counters)| CallerStats { caller: caller.clone(), counters })
            .collect();
        let other_calls = callers.iter().map(|c| c.counters.calls).fold(self.counters.calls, u64::saturating_sub);
        MethodStats { method, doc_prefix, counters: self.counters, callers, other_calls }
    }
}

impl Sample<'_> {
    pub(crate) fn reply(&mut self, bytes: usize) {
        self.reply_bytes = bytes;
    }
}

impl Drop for Sample<'_> {
    fn drop(&mut self) {
        let ns = u64::try_from(self.started.elapsed().as_nanos()).unwrap_or(u64::MAX);
        let mut groups = self.stats.groups.lock().unwrap_or_else(|p| p.into_inner());
        if self.stats.epoch.load(Relaxed) != self.epoch {
            return;
        }
        let prefixes = groups.entry(self.method).or_default();
        let prefix = self.doc_prefix.map(str::to_owned);
        let known = prefixes.contains_key(&prefix);
        let named_prefixes = prefixes.len() - usize::from(prefixes.contains_key(&None));
        let prefix = prefix.filter(|_| known || named_prefixes < MAX_DOC_PREFIXES);
        let bucket = prefixes.entry(prefix).or_default();
        bucket.counters.add(self.request_bytes, self.reply_bytes, ns);
        if bucket.callers.len() < MAX_CALLERS || bucket.callers.contains_key(&self.caller) {
            bucket.callers.entry(std::mem::take(&mut self.caller)).or_default().add(
                self.request_bytes,
                self.reply_bytes,
                ns,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_does_not_inspect_the_source_and_old_calls_cannot_leak_into_a_new_window() {
        let stats = Stats::default();
        let params = Value::Null;
        assert!(stats.begin("hello", &params, || panic!("off must not inspect the caller or payload")).is_none());
        stats.snapshot(StatsParams { enable: Some(true), reset: false });
        let pending = stats.begin("hello", &params, || (caller(None, Some(1)), 40)).unwrap();
        stats.snapshot(StatsParams { enable: None, reset: true });
        drop(pending);
        assert!(stats.snapshot(StatsParams::default()).methods.is_empty());

        let mut done = stats.begin("hello", &params, || (caller(None, Some(2)), 30)).unwrap();
        done.reply(60);
        drop(done);
        let pending = stats.begin("hello", &params, || (caller(None, Some(3)), 20)).unwrap();
        let frozen = stats.snapshot(StatsParams { enable: Some(false), reset: false });
        drop(pending);
        let after = stats.snapshot(StatsParams::default());
        assert!(!after.enabled);
        assert_eq!(after.methods[0].counters.calls, frozen.methods[0].counters.calls);
        assert_eq!(after.methods[0].counters.calls, 1);
        assert_eq!(after.methods[0].counters.request_bytes, 30);
        assert_eq!(after.methods[0].counters.reply_bytes, 60);
    }

    #[test]
    fn top_callers_are_bounded_without_losing_method_totals() {
        let stats = Stats::default();
        stats.snapshot(StatsParams { enable: Some(true), reset: false });
        for pid in 1..=MAX_CALLERS as u32 + 3 {
            drop(stats.begin("hello", &Value::Null, || (caller(None, Some(pid)), 1)).unwrap());
        }
        drop(stats.begin("hello", &Value::Null, || (caller(None, Some(9)), 1)).unwrap());
        let snapshot = stats.snapshot(StatsParams::default());
        let hello = &snapshot.methods[0];
        assert_eq!(hello.counters.calls, MAX_CALLERS as u64 + 4);
        assert_eq!(hello.callers.len(), TOP_CALLERS);
        assert_eq!(hello.callers[0].caller, "pid:9");
        assert_eq!(hello.callers[0].counters.calls, 2);
        assert_eq!(hello.other_calls, hello.counters.calls - TOP_CALLERS as u64 - 1);
    }
}
