//! Framed mode: `[channel u32 LE][kind u8][len u32 LE][payload]`.
//! Channel 0 carries JSON-RPC messages; attach streams get their own channels.

use std::collections::{BTreeMap, VecDeque};
use tokio::io::{AsyncRead, AsyncReadExt};

pub const HEADER: usize = 9;
pub const MAX_PAYLOAD: usize = 16 << 20;

/// Payload bytes: JSON-RPC on channel 0, terminal bytes on streams.
pub const DATA: u8 = 0;
/// u32 LE: the receiver consumed this many bytes; the sender may send more.
pub const CREDIT: u8 = 1;
/// The channel is over (JSON reason from the core, empty from a client).
pub const CLOSE: u8 = 2;
/// u16 LE cols, u16 LE rows: viewer → core, core → observer.
pub const RESIZE: u8 = 3;
/// Viewer → core: 1 = gained focus, 0 = lost it.
pub const FOCUS: u8 = 4;
/// Viewer → core: JSON display facts (colors, cell size).
pub const FACTS: u8 = 5;
/// Viewer → core: terminal-generated replies, not human activity.
pub const AUTOMATIC_INPUT: u8 = 6;
/// Core → viewer: an input packet was not delivered, with a UTF-8 explanation.
pub const INPUT_REJECTED: u8 = 7;
/// Core → viewer: output was replaced by a repaint; empty payload.
pub const OUTPUT_LOST: u8 = 8;
/// Core → viewer: another viewer's human input was delivered; empty payload.
pub const INPUT_ELSEWHERE: u8 = 9;
/// Core → viewer: the preceding paint is complete; empty payload.
pub const PAINT_END: u8 = 10;

/// Credit a stream starts with before the viewer acknowledges anything.
pub const WINDOW: usize = 256 * 1024;
/// Output kept for a viewer that stopped reading; past it, it gets a repaint instead.
pub const MAX_PENDING: usize = 4 << 20;
/// Replies kept for a client that stopped reading; past it, it is dropped.
pub const MAX_CONTROL: usize = 64 << 20;
const CHUNK: usize = 16 * 1024;

pub fn encode(channel: u32, kind: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(HEADER + payload.len());
    out.extend_from_slice(&channel.to_le_bytes());
    out.push(kind);
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(payload);
    out
}

pub fn decode_header(h: &[u8; HEADER]) -> Result<(u32, u8, usize), String> {
    let channel = u32::from_le_bytes(h[0..4].try_into().unwrap());
    let len = u32::from_le_bytes(h[5..9].try_into().unwrap()) as usize;
    if len > MAX_PAYLOAD {
        return Err(format!("frame of {len} bytes exceeds {MAX_PAYLOAD}"));
    }
    Ok((channel, h[4], len))
}

/// Reads one frame; `Ok(None)` on a clean end of stream between frames.
pub async fn read_frame(r: &mut (impl AsyncRead + Unpin)) -> std::io::Result<Option<(u32, u8, Vec<u8>)>> {
    let mut header = [0u8; HEADER];
    match r.read_exact(&mut header).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let (channel, kind, len) = decode_header(&header).map_err(std::io::Error::other)?;
    let mut payload = vec![0; len];
    r.read_exact(&mut payload).await?;
    Ok(Some((channel, kind, payload)))
}

/// When bytes last came in on the readers it watches.
pub struct Heard {
    since: tokio::time::Instant,
    ms: std::sync::atomic::AtomicU64,
}

impl Default for Heard {
    fn default() -> Heard {
        Heard { since: tokio::time::Instant::now(), ms: Default::default() }
    }
}

impl Heard {
    pub fn watch<'a, R: AsyncRead + Unpin>(&'a self, inner: &'a mut R) -> Watched<'a, R> {
        Watched { inner, heard: self }
    }

    /// Returns once nothing came for `quiet`.
    pub async fn silent_for(&self, quiet: std::time::Duration) {
        loop {
            let ms = self.ms.load(std::sync::atomic::Ordering::Relaxed);
            let until = self.since + std::time::Duration::from_millis(ms) + quiet;
            if tokio::time::Instant::now() >= until {
                return;
            }
            tokio::time::sleep_until(until).await;
        }
    }
}

pub struct Watched<'a, R> {
    inner: &'a mut R,
    heard: &'a Heard,
}

impl<R: AsyncRead + Unpin> AsyncRead for Watched<'_, R> {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let before = buf.filled().len();
        let polled = std::pin::Pin::new(&mut *self.inner).poll_read(cx, buf);
        if buf.filled().len() > before {
            let ms = self.heard.since.elapsed().as_millis() as u64;
            self.heard.ms.store(ms, std::sync::atomic::Ordering::Relaxed);
        }
        polled
    }
}

/// A framed connection as the rest of the core sees it: queue frames, wake the writer.
#[derive(Default)]
pub struct Conn {
    outbox: std::sync::Mutex<Outbox>,
    /// Route name assigned by the core when a framed peer joins.
    pub(crate) peer_name: std::sync::OnceLock<String>,
    peer_pid: Option<u32>,
    pub wake: tokio::sync::Notify,
    /// The writer put out what was ready: queues may have shrunk (readers that wait for room).
    pub drained: tokio::sync::Notify,
    /// It fell too far behind (`MAX_CONTROL`): the connection must end.
    pub overflowed: tokio::sync::Notify,
    next_channel: std::sync::atomic::AtomicU32,
    /// Its reader ended: calls still running for it must not leave state behind.
    pub gone: std::sync::atomic::AtomicBool,
    /// Puts whose begin was read here and hasn't finished: how many such
    /// begins, and whether an abort for it came meanwhile (calls run side by side).
    pub puts_pending: std::sync::Mutex<std::collections::HashMap<String, (usize, bool)>>,
    /// The core ends it: it misbehaved.
    pub end: tokio::sync::Notify,
    /// A viewer on it may have a resize repaint waiting, so its writer must look in the state.
    pub repaints: std::sync::atomic::AtomicBool,
}

impl Conn {
    pub(crate) fn for_peer(peer_pid: Option<u32>) -> Self {
        Self { peer_pid, ..Self::default() }
    }

    pub(crate) fn subscriber(&self) -> String {
        crate::rpc_stats::caller(self.peer_name.get().map(String::as_str), self.peer_pid)
    }
    pub fn outbox(&self) -> std::sync::MutexGuard<'_, Outbox> {
        self.outbox.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn new_channel(&self) -> u32 {
        self.next_channel.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1
    }

    /// Queue frames under the outbox lock, then wake the writer.
    pub fn with(&self, f: impl FnOnce(&mut Outbox)) {
        let mut out = self.outbox();
        f(&mut out);
        if out.overflowed {
            self.overflowed.notify_one();
        }
        drop(out);
        self.wake.notify_one();
    }
}

struct Stream {
    pending: VecDeque<u8>,
    /// Ordered non-DATA markers, indexed by bytes ahead of each marker.
    markers: VecDeque<(usize, u8, Vec<u8>)>,
    loss_notifications: bool,
    paint_end: bool,
    /// DATA delivered on a relayed stream but not yet credited by its viewer.
    relay_uncredited: usize,
    paused: bool,
    credit: usize,
    /// The program ended: CLOSE (with this reason) once `pending` is out.
    ending: Option<Vec<u8>>,
    /// This channel is relayed to another core.
    relayed: bool,
    terminal: Option<Box<str>>,
}

impl Stream {
    /// A completed paint still needs its boundary even when later output is replaced.
    fn preserve_completed_paints(&mut self) {
        let complete = self.markers.iter().take_while(|(at, kind, _)| *at == 0 && *kind == PAINT_END).count();
        let pending_input = self.markers.iter().any(|(_, kind, _)| *kind == INPUT_ELSEWHERE);
        self.markers.truncate(complete);
        if pending_input {
            self.markers.push_back((0, INPUT_ELSEWHERE, Vec::new()));
        }
    }
}

/// What one connection still has to send. Control frames always go first;
/// streams share what's left in turn, each limited by its own credit, so a
/// viewer that stops reading never holds up typing, replies or other viewers.
#[derive(Default)]
pub struct Outbox {
    control: VecDeque<Vec<u8>>,
    control_bytes: usize,
    /// Past `MAX_CONTROL`: everything dropped, nothing more taken or sent.
    overflowed: bool,
    streams: BTreeMap<u32, Stream>,
    turn: u32,
}

impl Outbox {
    pub fn control(&mut self, frame: Vec<u8>) {
        if self.overflowed {
            return;
        }
        self.control_bytes += frame.len();
        if self.control_bytes > MAX_CONTROL {
            *self = Outbox { overflowed: true, ..Outbox::default() };
            return;
        }
        self.control.push_back(frame);
    }

    pub fn open(&mut self, channel: u32) {
        self.streams.insert(
            channel,
            Stream {
                pending: VecDeque::new(),
                markers: VecDeque::new(),
                loss_notifications: false,
                paint_end: false,
                relay_uncredited: 0,
                paused: false,
                credit: WINDOW,
                ending: None,
                relayed: false,
                terminal: None,
            },
        );
    }

    pub(crate) fn set_terminal(&mut self, channel: u32, address: &str) {
        if let Some(s) = self.streams.get_mut(&channel) {
            s.terminal = Some(address.into());
        }
    }

    pub(crate) fn has_stream(&self, channel: u32) -> bool {
        self.streams.contains_key(&channel)
    }

    pub fn set_relayed(&mut self, channel: u32, relayed: bool) {
        if let Some(s) = self.streams.get_mut(&channel) {
            s.relayed = relayed;
        }
    }

    pub fn is_relayed(&self, channel: u32) -> bool {
        self.streams.get(&channel).is_some_and(|s| s.relayed)
    }

    /// Attach output must wait until the reply installs the receiver's channel mapping.
    pub fn open_paused(&mut self, channel: u32) {
        self.open(channel);
        self.streams.get_mut(&channel).unwrap().paused = true;
    }

    pub fn resume(&mut self, channel: u32) {
        if let Some(s) = self.streams.get_mut(&channel) {
            s.paused = false;
        }
    }

    pub fn can_send(&self, channel: u32) -> bool {
        self.streams.get(&channel).is_some_and(|s| !s.paused && s.credit > 0)
    }

    pub(crate) fn set_loss_notifications(&mut self, channel: u32, enabled: bool) {
        if let Some(s) = self.streams.get_mut(&channel) {
            s.loss_notifications = enabled;
        }
    }

    pub(crate) fn set_paint_end(&mut self, channel: u32, enabled: bool) {
        if let Some(s) = self.streams.get_mut(&channel) {
            s.paint_end = enabled;
        }
    }

    /// Queue a complete local paint and its optional boundary as one operation.
    pub(crate) fn paint(&mut self, channel: u32, bytes: &[u8]) -> bool {
        if !self.data(channel, bytes) {
            return false;
        }
        if let Some(s) = self.streams.get_mut(&channel)
            && s.paint_end
        {
            s.markers.push_back((s.pending.len(), PAINT_END, Vec::new()));
        }
        true
    }

    /// Relay a paint boundary behind all bytes already received from upstream.
    pub(crate) fn ordered_paint_end(&mut self, channel: u32) {
        if let Some(s) = self.streams.get_mut(&channel) {
            s.markers.push_back((s.pending.len(), PAINT_END, Vec::new()));
        }
    }

    /// Supersede pending output with a new grid and an authoritative repaint.
    /// A partly delivered escape sequence is cancelled by the repaint's CAN.
    pub fn resize(&mut self, channel: u32, size: &[u8]) {
        if let Some(s) = self.streams.get_mut(&channel) {
            let lost =
                s.loss_notifications && (!s.pending.is_empty() || s.markers.iter().any(|(_, k, _)| *k == OUTPUT_LOST));
            s.pending.clear();
            s.preserve_completed_paints();
            if lost {
                s.markers.push_back((0, OUTPUT_LOST, Vec::new()));
            }
            s.markers.push_back((0, RESIZE, size.to_vec()));
        }
    }

    /// Relay boundaries keep bytes already charged to the upstream credit window.
    pub fn ordered_resize(&mut self, channel: u32, size: &[u8]) {
        if let Some(s) = self.streams.get_mut(&channel) {
            s.markers.push_back((s.pending.len(), RESIZE, size.to_vec()));
        }
    }

    /// Before reattaching an opted-in relay, replace its old queued bytes with
    /// a loss marker; the remote attach supplies the replacement paint.
    pub(crate) fn prepare_reattach(&mut self, channel: u32) {
        if let Some(s) = self.streams.get_mut(&channel)
            && s.loss_notifications
        {
            s.pending.clear();
            s.preserve_completed_paints();
            s.markers.push_back((0, OUTPUT_LOST, Vec::new()));
        }
    }

    /// Output skipped while a replacement resize paint is pending is lost too.
    pub(crate) fn loss_before_paint(&mut self, channel: u32) {
        if let Some(s) = self.streams.get_mut(&channel)
            && s.loss_notifications
            && !s.markers.iter().any(|(at, kind, _)| *at == 0 && *kind == OUTPUT_LOST)
        {
            // A later unsent loss is subsumed by this earlier replacement.
            s.markers.retain(|(_, kind, _)| *kind != OUTPUT_LOST);
            let completed = s.markers.iter().take_while(|(at, kind, _)| *at == 0 && *kind == PAINT_END).count();
            s.markers.insert(completed, (0, OUTPUT_LOST, Vec::new()));
        }
    }

    /// Queue another viewer's input notification in stream order.
    pub(crate) fn ordered_input_elsewhere(&mut self, channel: u32) {
        if let Some(s) = self.streams.get_mut(&channel)
            && !s.markers.iter().any(|(_, kind, _)| *kind == INPUT_ELSEWHERE)
        {
            s.markers.push_back((s.pending.len(), INPUT_ELSEWHERE, Vec::new()));
        }
    }

    /// Relay an ordered loss marker without overtaking already queued DATA.
    pub(crate) fn ordered_loss(&mut self, channel: u32) {
        if let Some(s) = self.streams.get_mut(&channel)
            && !s.markers.iter().any(|(_, kind, _)| *kind == OUTPUT_LOST)
        {
            s.markers.push_back((s.pending.len(), OUTPUT_LOST, Vec::new()));
        }
    }

    /// Discard a stream that was never returned to its caller.
    pub(crate) fn discard(&mut self, channel: u32) {
        self.streams.remove(&channel);
    }

    /// Ends a stream now (the viewer detached): whatever is queued is dropped.
    pub fn close(&mut self, channel: u32, reason: &[u8]) {
        self.streams.remove(&channel);
        self.control(encode(channel, CLOSE, reason));
    }

    /// Ends a stream once its queued output is delivered (the program ended:
    /// its last screen is what the viewer most wants to see).
    pub fn finish(&mut self, channel: u32, reason: &[u8]) {
        match self.streams.get_mut(&channel) {
            Some(s) => {
                s.relayed = false;
                s.ending = Some(reason.to_vec());
            }
            None => self.control(encode(channel, CLOSE, reason)),
        }
    }

    /// Finish an existing stream only if it has no earlier close reason.
    pub(crate) fn finish_if_open(&mut self, channel: u32) {
        if let Some(s) = self.streams.get_mut(&channel)
            && s.ending.is_none()
        {
            s.relayed = false;
            s.ending = Some(Vec::new());
        }
    }

    /// Queues stream output. Returns false (and drops the backlog) when the
    /// viewer is too far behind: the caller replaces it with a repaint.
    pub fn data(&mut self, channel: u32, bytes: &[u8]) -> bool {
        let Some(s) = self.streams.get_mut(&channel) else { return true };
        if s.pending.len() + bytes.len() > MAX_PENDING {
            s.pending.clear();
            let latest = s.markers.iter().rev().find(|(_, kind, _)| *kind == RESIZE).map(|(_, _, size)| size.clone());
            s.preserve_completed_paints();
            if s.loss_notifications {
                s.markers.push_back((0, OUTPUT_LOST, Vec::new()));
            }
            if let Some(size) = latest {
                s.markers.push_back((0, RESIZE, size));
            }
            return false;
        }
        s.pending.extend(bytes);
        true
    }

    /// `data` for a stream of whole lines (events): too far behind, it keeps
    /// the rest of a line whose start may be out already, so what replaces
    /// the backlog starts on a line of its own.
    pub fn data_lines(&mut self, channel: u32, bytes: &[u8]) -> bool {
        let Some(s) = self.streams.get_mut(&channel) else { return true };
        if s.pending.len() + bytes.len() > MAX_PENDING {
            let rest = s.pending.iter().position(|b| *b == b'\n').map_or(s.pending.len(), |at| at + 1);
            s.pending.truncate(rest);
            return false;
        }
        s.pending.extend(bytes);
        true
    }

    pub fn queued(&self, channel: u32) -> usize {
        self.streams.get(&channel).map_or(0, |s| s.pending.len())
    }

    pub fn credit(&mut self, channel: u32, bytes: usize) {
        if let Some(s) = self.streams.get_mut(&channel) {
            s.credit = s.credit.saturating_add(bytes);
        }
    }

    /// Only credit bytes actually delivered downstream. Forwarding an excess
    /// credit to another core would defeat the relay's bounded receive window.
    pub(crate) fn relay_credit(&mut self, channel: u32, bytes: usize) -> usize {
        let Some(s) = self.streams.get_mut(&channel) else { return 0 };
        let accepted = bytes.min(s.relay_uncredited);
        s.relay_uncredited -= accepted;
        s.credit = s.credit.saturating_add(accepted);
        accepted
    }

    #[cfg(test)]
    pub fn next_frame(&mut self) -> Option<Vec<u8>> {
        self.take_frame(|_, _| {})
    }

    pub(crate) fn next_frame_tracked(&mut self, stats: &crate::rpc_stats::Stats) -> Option<Vec<u8>> {
        self.take_frame(|terminal, bytes| stats.record_output(|| Some((terminal, bytes))))
    }

    fn take_frame(&mut self, count: impl FnOnce(&str, usize)) -> Option<Vec<u8>> {
        if let Some(frame) = self.control.pop_front() {
            self.control_bytes -= frame.len();
            return Some(frame);
        }
        if let Some((&channel, _)) = self
            .streams
            .iter()
            .find(|(_, s)| !s.paused && s.ending.is_some() && s.pending.is_empty() && s.markers.is_empty())
        {
            let reason = self.streams.remove(&channel).and_then(|s| s.ending).unwrap_or_default();
            return Some(encode(channel, CLOSE, &reason));
        }
        let ready: Vec<u32> = self
            .streams
            .iter()
            .filter(|(_, s)| {
                !s.paused
                    && ((s.credit > 0 && !s.pending.is_empty())
                        || s.markers
                            .front()
                            .is_some_and(|(at, kind, _)| *at == 0 && (*kind == PAINT_END || *kind == INPUT_ELSEWHERE))
                        || (s.ending.is_some()
                            && s.pending.is_empty()
                            && s.markers.front().is_some_and(|(at, _, _)| *at == 0)))
            })
            .map(|(ch, _)| *ch)
            .collect();
        let channel = *ready.iter().find(|ch| **ch > self.turn).or(ready.first())?;
        self.turn = channel;
        let s = self.streams.get_mut(&channel).expect("ready stream");
        if s.markers.front().is_some_and(|(at, _, _)| *at == 0) {
            let (_, kind, payload) = s.markers.pop_front().unwrap();
            return Some(encode(channel, kind, &payload));
        }
        let boundary = s.markers.front().map_or(usize::MAX, |(at, _, _)| *at);
        let n = s.pending.len().min(s.credit).min(CHUNK).min(boundary);
        for (at, _, _) in &mut s.markers {
            *at -= n;
        }
        s.credit -= n;
        if s.relayed {
            s.relay_uncredited += n;
        }
        let chunk: Vec<u8> = s.pending.drain(..n).collect();
        if let Some(terminal) = &s.terminal {
            count(terminal, n);
        }
        Some(encode(channel, DATA, &chunk))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn traffic_counts_actual_viewer_data_frames_not_resize_replaced_or_other_streams() {
        use crate::rpc_stats::{Stats, StatsParams};
        use serde_json::json;
        let stats = Stats::default();
        stats.snapshot(StatsParams { enable: Some(true), reset: false });
        let mut out = Outbox::default();
        for channel in [1, 2] {
            out.open(channel);
            out.set_terminal(channel, "t7");
        }
        out.data(1, b"superseded");
        out.resize(1, &[80, 0, 24, 0]);
        out.data(1, &vec![b'a'; CHUNK + 1]);
        out.data(2, b"other viewer");
        out.open(3);
        out.data(3, b"event or exec stream");
        while out.next_frame_tracked(&stats).is_some() {}
        let snapshot = serde_json::to_value(stats.snapshot(StatsParams::default())).unwrap();
        assert_eq!(
            snapshot["traffic"]["terminal_output"],
            json!([
                {"terminal": "t7", "count": 3, "bytes": CHUNK + 1 + b"other viewer".len()}
            ])
        );
    }

    #[test]
    fn paint_boundaries_separate_paints_from_live_data_and_do_not_need_credit() {
        let mut out = Outbox::default();
        out.open(1);
        out.set_paint_end(1, true);
        out.paint(1, &vec![b'p'; WINDOW]);
        out.data(1, b"live");
        for _ in 0..WINDOW / CHUNK {
            assert_eq!(out.next_frame().unwrap()[4], DATA);
        }
        let end = out.next_frame().unwrap();
        assert_eq!((end[4], end.len()), (PAINT_END, HEADER));
        assert!(out.next_frame().is_none());
        out.credit(1, 4);
        assert_eq!(&out.next_frame().unwrap()[HEADER..], b"live");
        assert!(out.next_frame().is_none());

        out.open(2);
        out.paint(2, b"legacy paint");
        assert_eq!(&out.next_frame().unwrap()[HEADER..], b"legacy paint");
        assert!(out.next_frame().is_none());
    }

    #[test]
    fn resize_preserves_a_completed_boundary_and_marks_replacement_paint() {
        let mut out = Outbox::default();
        out.open(1);
        out.set_loss_notifications(1, true);
        out.set_paint_end(1, true);
        out.paint(1, b"first");
        out.data(1, b"superseded");
        assert_eq!(&out.next_frame().unwrap()[HEADER..], b"first");
        out.resize(1, &[80, 0, 24, 0]);
        out.paint(1, b"repaint");
        out.data(1, b"live");
        assert_eq!(out.next_frame().unwrap()[4], PAINT_END);
        assert_eq!(out.next_frame().unwrap()[4], OUTPUT_LOST);
        assert_eq!(out.next_frame().unwrap()[4], RESIZE);
        assert_eq!(&out.next_frame().unwrap()[HEADER..], b"repaint");
        assert_eq!(out.next_frame().unwrap()[4], PAINT_END);
        assert_eq!(&out.next_frame().unwrap()[HEADER..], b"live");
        assert!(out.next_frame().is_none());
    }

    #[test]
    fn input_notifications_coalesce_survive_repaint_and_need_no_credit() {
        let mut out = Outbox::default();
        out.open(1);
        out.set_loss_notifications(1, true);
        out.data(1, &vec![b'x'; WINDOW]);
        while out.next_frame().is_some() {}
        out.data(1, b"dropped");
        for _ in 0..100 {
            out.ordered_input_elsewhere(1);
            out.ordered_loss(1);
        }
        out.resize(1, &[80, 0, 24, 0]);
        out.data(1, b"paint");
        out.ordered_input_elsewhere(1);
        let event = out.next_frame().unwrap();
        assert_eq!((event[4], event.len()), (INPUT_ELSEWHERE, HEADER));
        // The replacement paint waits for credit, but the one input event does not.
        assert!(out.next_frame().is_none());
        out.credit(1, 100);
        assert_eq!(out.next_frame().unwrap()[4], OUTPUT_LOST);
        assert_eq!(out.next_frame().unwrap()[4], RESIZE);
        assert_eq!(&out.next_frame().unwrap()[HEADER..], b"paint");
        assert!(out.next_frame().is_none());
    }

    #[test]
    fn relayed_paint_boundary_follows_upstream_bytes() {
        let mut out = Outbox::default();
        out.open(1);
        out.data(1, b"paint");
        out.ordered_paint_end(1);
        out.data(1, b"live");
        assert_eq!(&out.next_frame().unwrap()[HEADER..], b"paint");
        assert_eq!(out.next_frame().unwrap()[4], PAINT_END);
        assert_eq!(&out.next_frame().unwrap()[HEADER..], b"live");
    }

    #[test]
    fn reconnect_loss_is_sent_before_close_even_without_data_or_credit() {
        let mut out = Outbox::default();
        out.open(1);
        out.set_relayed(1, true);
        out.set_loss_notifications(1, true);
        out.data(1, &vec![b'x'; WINDOW]);
        while out.next_frame().is_some() {}
        out.prepare_reattach(1);
        out.finish(1, b"ended while disconnected");
        let loss = out.next_frame().unwrap();
        assert_eq!(loss[4], OUTPUT_LOST);
        assert_eq!(loss.len(), HEADER);
        let close = out.next_frame().unwrap();
        assert_eq!(close[4], CLOSE);
        assert_eq!(&close[HEADER..], b"ended while disconnected");
        assert!(out.next_frame().is_none());
    }

    #[test]
    fn resize_only_reports_loss_when_it_supersedes_output() {
        let mut out = Outbox::default();
        out.open(1);
        out.set_loss_notifications(1, true);

        out.resize(1, &[80, 0, 24, 0]);
        out.data(1, b"paint");
        assert_eq!(out.next_frame().unwrap()[4], RESIZE);
        assert_eq!(out.next_frame().unwrap()[4], DATA);
        assert!(out.next_frame().is_none());

        out.data(1, b"unread output");
        out.resize(1, &[90, 0, 30, 0]);
        out.data(1, b"new paint");
        assert_eq!(out.next_frame().unwrap()[4], OUTPUT_LOST);
        assert_eq!(out.next_frame().unwrap()[4], RESIZE);
        assert_eq!(&out.next_frame().unwrap()[HEADER..], b"new paint");
        assert!(out.next_frame().is_none());
    }

    #[test]
    fn resize_replaces_stalled_and_partially_sent_paints_atomically() {
        let mut out = Outbox::default();
        out.open(1);
        out.data(1, &vec![b'a'; WINDOW + 10]);
        while out.next_frame().is_some() {}
        out.resize(1, &[80, 0, 24, 0]);
        out.data(1, b"paint A");
        out.resize(1, &[90, 0, 30, 0]);
        out.data(1, &vec![b'b'; CHUNK * 2]);
        assert!(out.next_frame().is_none(), "no size transition ahead of stalled DATA");
        out.credit(1, CHUNK);
        let size = out.next_frame().unwrap();
        assert_eq!(size[4], RESIZE);
        assert_eq!(&size[HEADER..], &[90, 0, 30, 0]);
        assert_eq!(out.next_frame().unwrap()[4], DATA);
        out.resize(1, &[100, 0, 40, 0]);
        assert!(!out.data(1, &vec![0; MAX_PENDING + 1]));
        out.data(1, b"\x18latest");
        assert!(out.next_frame().is_none());
        out.credit(1, 100);
        let size = out.next_frame().unwrap();
        assert_eq!(size[4], RESIZE);
        assert_eq!(&size[HEADER..], &[100, 0, 40, 0]);
        assert_eq!(&out.next_frame().unwrap()[HEADER..], b"\x18latest");
        assert!(out.next_frame().is_none());
    }

    #[test]
    fn a_relay_keeps_charged_bytes_before_their_resize_boundary() {
        let mut out = Outbox::default();
        out.open(1);
        out.data(1, &vec![b'a'; WINDOW + 10]);
        while out.next_frame().is_some() {}
        out.ordered_resize(1, &[90, 0, 30, 0]);
        out.data(1, b"paint");
        assert_eq!(out.queued(1), 15, "upstream bytes must not lose their eventual CREDIT");
        assert!(out.next_frame().is_none());
        out.credit(1, 15);
        assert_eq!(&out.next_frame().unwrap()[HEADER..], &[b'a'; 10]);
        assert_eq!(out.next_frame().unwrap()[4], RESIZE);
        assert_eq!(&out.next_frame().unwrap()[HEADER..], b"paint");
        assert!(out.next_frame().is_none());
    }

    #[test]
    fn attach_stream_waits_for_its_reply_before_announcing_the_grid() {
        let mut out = Outbox::default();
        out.open_paused(1);
        out.resize(1, &[80, 0, 24, 0]);
        out.data(1, b"paint");
        assert!(out.next_frame().is_none());
        out.control(encode(0, DATA, b"attach reply"));
        out.resume(1);
        assert_eq!(&out.next_frame().unwrap()[HEADER..], b"attach reply");
        assert_eq!(out.next_frame().unwrap()[4], RESIZE);
        assert_eq!(out.next_frame().unwrap()[4], DATA);
    }

    #[test]
    fn round_trips_and_rejects_oversized_frames() {
        let frame = encode(7, DATA, b"hi");
        let (channel, kind, len) = decode_header(frame[..HEADER].try_into().unwrap()).unwrap();
        assert_eq!((channel, kind, len, &frame[HEADER..]), (7, DATA, 2, &b"hi"[..]));

        let mut huge = [0u8; HEADER];
        huge[5..9].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(decode_header(&huge).is_err());
    }

    #[test]
    fn replies_past_the_cap_drop_everything_and_take_nothing_more() {
        let mut out = Outbox::default();
        out.control(vec![0; MAX_CONTROL / 2]);
        assert!(out.next_frame().is_some(), "what is sent stops counting");
        out.control(vec![0; MAX_CONTROL / 2]);
        out.control(vec![0; MAX_CONTROL / 2]);
        assert!(!out.overflowed);
        out.control(vec![0; 1]);
        out.control(vec![0; 1]);
        assert!(out.overflowed && out.next_frame().is_none());
    }

    #[test]
    fn a_program_that_ends_still_delivers_its_last_output_first() {
        let mut out = Outbox::default();
        out.open(1);
        assert!(out.data(1, &vec![b'a'; WINDOW]));
        assert!(out.data(1, b"FINAL"));
        out.finish(1, b"{}");
        let kinds = |out: &mut Outbox| {
            std::iter::from_fn(|| out.next_frame()).map(|f| (f[4], f.len() - HEADER)).collect::<Vec<_>>()
        };
        let first = kinds(&mut out);
        assert!(first.iter().all(|(kind, _)| *kind == DATA), "no CLOSE while output waits for credit");
        out.credit(1, 5);
        let rest = kinds(&mut out);
        assert_eq!(rest, [(DATA, 5), (CLOSE, 2)], "the last output, then the end");
    }

    #[test]
    fn a_line_stream_that_falls_behind_still_delivers_whole_lines() {
        let mut out = Outbox::default();
        out.open(1);
        let line = [vec![b'x'; 99], b"\n".to_vec()].concat();
        let mut overflowed = false;
        let mut sent = Vec::new();
        for _ in 0..MAX_PENDING / line.len() + 10_000 {
            if !out.data_lines(1, &line) {
                overflowed = out.data(1, b"MISSED\n");
                break;
            }
            while let Some(f) = out.next_frame() {
                sent.extend(&f[HEADER..]); // the window, ending mid-line
            }
        }
        assert!(overflowed);
        out.credit(1, usize::MAX / 2);
        while let Some(f) = out.next_frame() {
            sent.extend(&f[HEADER..]);
        }
        let text = String::from_utf8(sent).unwrap();
        assert!(text.ends_with("MISSED\n"));
        assert!(text.lines().all(|l| l == "MISSED" || l.len() == 99), "a line was cut");
    }

    #[test]
    fn a_stalled_stream_never_blocks_control_or_other_streams() {
        let mut out = Outbox::default();
        out.open(1);
        out.open(2);
        assert!(out.data(1, &vec![b'a'; WINDOW * 2]));
        // Drain stream 1's whole window: it's now stalled waiting for credit.
        let mut sent = 0;
        while let Some(f) = out.next_frame() {
            sent += f.len() - HEADER;
        }
        assert_eq!(sent, WINDOW);

        out.control(encode(0, DATA, b"reply"));
        assert!(out.data(2, b"other viewer"));
        assert_eq!(&out.next_frame().unwrap()[HEADER..], b"reply");
        assert_eq!(&out.next_frame().unwrap()[HEADER..], b"other viewer");
        assert!(out.next_frame().is_none());

        // Streams take turns rather than one starving the other.
        out.credit(1, 100);
        assert!(out.data(2, b"more"));
        let first = out.next_frame().unwrap();
        let second = out.next_frame().unwrap();
        assert_ne!(first[..4], second[..4]);

        // Too far behind: the backlog is dropped so the caller can repaint.
        assert!(!out.data(1, &vec![b'b'; MAX_PENDING]));
    }
}
