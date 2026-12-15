# herdr-core API

`hc.openrpc.json` is the whole request/response API as an
[OpenRPC](https://open-rpc.org) document: every method with its params,
result and errors in JSON Schema. It is generated from the Rust types (a
test fails when it is stale), and `hc schema` or the `rpc.discover` method
returns the same document from a running core.

This file covers what OpenRPC does not describe: the two connection modes,
the attach stream, and event notifications.

Status: preview (protocol generation 1, version 0.x).

The API only grows. `released.openrpc.json` is the API as last released;
a test fails on any change that would break a client of it: a removed
method, param or result field, a new required input, an input that accepts
less, or an answer that can carry a new kind of value or loses its type.
At each release, copy `hc.openrpc.json` over it. A real break needs a new
protocol generation, decided on purpose.

## Connecting

On Unix, core listens on a Unix socket; on Windows, it uses a named pipe.
See [endpoint rules](../docs/security.md#state-and-endpoints) for default paths,
fallbacks, and overrides. `hc connect` speaks the same protocol over
stdin/stdout, so `ssh box hc connect` is a remote core.

A connection starts in **plain mode**: JSON-RPC 2.0, one message per line.
Any language or `socat` works.

```
→ {"jsonrpc":"2.0","id":1,"method":"terminal.list","params":{}}
← {"jsonrpc":"2.0","id":1,"result":{"terminals":[...],"hidden_finished":0,"machines":[]}}
```

Errors are JSON-RPC errors with a stable kind and a hint:

```
{"code":-32000,"message":"no terminal t9","data":{"kind":"not_found","hint":"..."}}
```

`hello` with `{"framed": true}` switches the connection to **framed mode**
after its reply. Use framed mode for `terminal.attach`, `machine.exec_stream` and
the four upload methods `terminal.put_begin`, `terminal.put_chunk`,
`terminal.put_finish` and `terminal.put_abort`. Other methods work in both modes.

## Same-PTY shell on root exit

A Linux target advertises `exit_fallback` in `hello.features`. For a target
connected over SSH, check its `features` in `machine.list` or `machine.connect`.
On `terminal.run`, pass `keep: true` and
`exit_fallback: {argv: ["/bin/bash", "-li"], env_policy: "login"}`. Choose
argv that starts an interactive login shell on the target. The shell gets
the core's normal terminal environment without the old root's launch overrides.

`terminal.exit_fallback` sets the record on a live kept terminal, or clears
it with null. Omit the field to refresh the live root's cwd before exiting.
The holder samples that cwd while the root runs and uses the last available
folder. A fast folder change just before death might not be sampled.

A natural exit (including exit 0 or a signal) starts the shell once, on the
same PTY. Explicit kill, restart or sleep, a pending in-place handoff, and
recovery attempts before stability use their existing lifecycle. An in-place
exec alone does not consume the record.

The shell's start clears the old recovery command and status. Attached
viewers stay open. The `exit_fallback_started` event carries the new terminal
record and the old exit status. On reconnect, the same-named terminal field
identifies the old exit and its previous PID. Changing or forgetting a recovery
policy with `terminal.keep` leaves the fact in place. Core restart and
automatic shell respawn after holder loss also preserve it. A successful
recovery-command launch, explicit restart or wake clears it.

A Linux target with `exit_fallback_ready` also accepts
`terminal.recovery_ready {terminal, pid, scope}`. Call it once the recovered
application is initialized and can safely fall back on exit. Use `HC_TERMINAL_ID`
and `HC_SCOPE` from its launch environment and the root PID from `terminal.get`
(or your own PID if you are the root). Core does not expose the scope through
the API. A broker can report for its own launch when its child is ready.

An acknowledged call ends the fallback's stabilization delay for that launch,
sets `recovery.stable_since_ms` if not already stable, and returns the terminal
record. A repeat is safe. For an ordinary kept launch with an armed fallback,
there is no visible change.

For fenced holder-loss recovery, also require `exit_fallback_fenced_recovery`
in `hello.features`, or the target's `features` in `machine.list` or
`machine.connect`. It distinguishes this behavior from earlier Linux builds
that advertise `exit_fallback_ready` alone. With the new feature, readiness
lets fallback run under the inherited committed input fence. A new prepare or
commit still suppresses fallback. Readiness does not open raw PTY input.
When Core installs the fallback shell as the new root, it clears the old
fence along with the old recovery record, so the shell accepts fresh input.
Readiness survives a Core restart but does not carry over to another launch.
If the terminal still runs under an older holder, the call returns `unsupported`.

## Framed mode

Every frame: `[channel u32 LE][kind u8][len u32 LE][payload]`, payload at
most 16 MiB.

| kind | name | payload |
|---|---|---|
| 0 | DATA | channel 0: one JSON-RPC message; other channels: stream bytes |
| 1 | CREDIT | u32 LE: bytes the receiver consumed |
| 2 | CLOSE | the channel is over; from the core, a JSON reason |
| 3 | RESIZE | u16 LE cols, u16 LE rows: viewer → core, core → observer |
| 4 | FOCUS | viewer → core: 1 gained focus, 0 lost it |
| 5 | FACTS | viewer → core: JSON display facts (`Display` in the schema) |
| 6 | AUTOMATIC_INPUT | viewer → core: terminal-generated reply bytes, not human activity |
| 7 | INPUT_REJECTED | core → viewer: input was not delivered, with a UTF-8 explanation |
| 8 | OUTPUT_LOST | core → viewer: output was dropped; empty payload |
| 9 | INPUT_ELSEWHERE | core → viewer: another viewer's human input was forwarded; empty payload |
| 10 | PAINT_END | core → viewer: paint complete; empty payload |

Channel 0 carries JSON-RPC both ways. Calls on it run side by side.

### Replacing a run's environment

`terminal.run` normally overlays `env` on the core's program environment. Set
`env_replace: true` to start with the supplied environment instead; core-managed
terminal identity and session variables are still added. The reply confirms
`env_replace: true`, and cores advertise `env_replace` in `hello.features`.
With `on`, a core without this feature returns `needs_update` before starting
the program. The replacement policy also applies when a kept terminal is restarted.

### Attach streams

A framed `terminal.run` can pass `attach` with the viewer fields of
`terminal.attach` (except `terminal`), and returns `channel` alongside the
terminal record. The core registers that viewer before spawning the program,
so even a short-lived program's output and exit arrive on the stream. Check
`run_attach` in `hello.features` first. With `on`, a core that lacks this
feature fails with `needs_update` rather than starting an unattached program.
A plain connection gets `needs_framed`. The reply precedes stream frames.
An attached run cannot use `wait` or a template with a first message; wait
separately with `terminal.wait`.

`terminal.attach` returns a `channel`. On it the core sends the first paint
(the current screen, optional history, the latest status report and title,
and `CSI ?9001h` or `l`: whether the program asked for win32-input-mode,
as Windows' ConPTY does when it starts), then the program's raw output,
minus terminal queries the core already answered. The core never encodes
keys: a viewer that honors 9001 sends key events in that format itself.
The viewer sends keys as DATA on the same channel, and RESIZE,
FOCUS and FACTS as it changes. The last active viewer sets the size
(active: it attached, typed, resized or gained focus); `observe` viewers do not
set size or display facts.
A viewer starts unfocused, so send FOCUS 1 once attached when its window already
has focus. A program counts as focused while any typing viewer is focused. With focus
reports (mode 1004) on, it gets `CSI I` for each FOCUS 1, `CSI O` when FOCUS 0 or a
leaving viewer leaves no typing viewer focused, and each time it turns them on, also
when they are on already, the current focus at once.
Automatic query answers (including mode 2048 reports, kitty graphics and XTGETTCAP
replies) use AUTOMATIC_INPUT, not DATA. Their bytes reach the program unchanged,
including duplicates from multiple viewers, but do not take size/display ownership
or reset the human quiet period. They follow the same input serialization as DATA.
Tag replies at their source, never by inspecting their bytes; arbitrary splits are valid.
Cores advertise `automatic_input` in `hello.features`; `terminal.attach` confirms
`automatic_input: true` only for a supporting path. Clients must require both before
sending kind 6; absent/false means send DATA (legacy activity behavior). Old cores
ignore unknown local frame kinds, so sending kind 6 without negotiation loses input.
Relays preserve the tag and close a previously capable stream if support is lost
on reconnect; attach again to negotiate the fallback. Untagged DATA is unchanged.
Observers may opt in with `resize_notifications: true` on `terminal.attach`:
the client must apply incoming RESIZE before consuming subsequent DATA.
The reply confirms `resize_notifications: true` only when every core on the path
supports it. False or an absent field means the client must track size through
size events instead; no replacement paints are injected for this request.
Cores advertise `resize_notifications` in both hello requests and replies, so an
older intermediate relay cannot silently drop the grid announcements. If a
previously capable path loses support on reconnect, its stream closes; attach
again to negotiate the fallback.
These confirmed observers receive the terminal's actual grid before their first paint.
When that grid changes, pending output is superseded by RESIZE followed by an
authoritative paint (starting with CAN to cancel any unfinished sequence).
Size/paint pairs share stream ordering and wait for DATA credit; RESIZE itself
does not consume credit. Intermediate unsent grids are coalesced, and a paint is
serialized only when the observer has credit. The attach reply precedes stream
frames, including on core-to-core relays and reconnects.
Without this opt-in, existing event-driven observers keep their previous output
behavior: no additional resize paints or RESIZE frames.

An observer can request `observer_input: true` together with `observe: true`
in `terminal.attach` or the run's `attach` object. Require `observer_input` in
`hello.features` and `observer_input: true` in the reply before sending DATA or
AUTOMATIC_INPUT. The observer can type without taking size or display ownership.
For an attached run with this option, when no typing viewer remains, the grid
returns to the size requested by the run, rather than the configured headless size.
A path that loses this capability on reconnect closes the stream.

A viewer can request `input_notifications: true` on either attach form. Require
`input_notifications` in `hello.features` and in the reply. The core sends an empty
INPUT_ELSEWHERE when another viewer's human DATA input was forwarded to the program;
automatic input and the viewer's own input do not generate it. Forwarding does not
confirm delivery to the PTY. INPUT_ELSEWHERE is coalesced while unsent: it signals
that input occurred, not how many frames were sent. A path that loses this capability
on reconnect closes the stream.

A viewer can request `paint_end: true` in `terminal.attach` or the run's
`attach` object. Require `paint_end` in `hello.features` and `paint_end: true`
in the reply. A supporting path sends the empty PAINT_END frame after each
initial or replacement paint, before any subsequent live DATA. With both loss
and resize notifications, the order is OUTPUT_LOST (when output was dropped),
RESIZE (when the grid changed), paint DATA, PAINT_END, live DATA. PAINT_END
consumes no credit and is delivered after the paint even when its last byte
exhausts the window. A relay that loses paint-end support on reconnect closes
the stream rather than silently dropping boundaries.

Flow control: a stream starts with 256 KiB of credit. The viewer sends
CREDIT for the bytes it has written out. A viewer that falls more than
4 MiB behind gets a fresh repaint instead of the backlog. This limit also
applies while an attached run is waiting for its reply. To detect a gap, request
`loss_notifications: true` in `terminal.attach` or the run's `attach` object.
Require `loss_notifications` in `hello.features` and `loss_notifications: true`
in the reply. A supporting path sends OUTPUT_LOST before the replacement DATA
paint, then live DATA. A resize repaint that replaces queued output sends
OUTPUT_LOST, then RESIZE, then the repaint DATA. If no output is displaced,
resize does not itself produce OUTPUT_LOST. A relay reconnect produces OUTPUT_LOST before its fresh
paint even with an empty queue, since output may have been lost during the
disconnection. Without confirmation, the legacy repaint is not marked. A
stalled stream never blocks channel 0 or other streams. OUTPUT_LOST is coalesced
while unsent.

A viewer detaches by sending CLOSE; the core answers with an empty CLOSE.
When the program ends, the core sends CLOSE with
`{"reason":"exited","exit_code":0,"signal":null}` (`reason` as in the
terminal record: exited, killed, server_stop, ...).

### Exec streams

`machine.exec_stream` (feature `exec_stream`; framed mode) starts a program that
keeps running, here or on a machine (`on`), and returns a `channel`. Unlike
`machine.exec` nothing waits for it to end, and there is no timeout. Params:
`argv` (run as given, no shell), optional `cwd`, `env`, `on`.

- core → caller, DATA: its stdout as it is written, in chunks of at most 16 KiB.
  The core stops reading the program's stdout while more than 256 KiB wait for the
  caller, so a slow caller slows the program; nothing is dropped. The caller sends
  CREDIT for the bytes it consumed (256 KiB to start, as for attach).
- caller → core, DATA: bytes for its stdin; an empty DATA closes it. The caller
  may have at most 256 KiB sent and not yet credited; the core answers each write
  with a CREDIT frame on the channel. Sending more ends the stream.
- caller → core, CLOSE: ends the program and everything it started; the core
  answers with an empty CLOSE. The same when the connection ends or the core stops.
- core → caller, CLOSE, once all stdout was delivered: `{"code": 0, "signal": null,
  "stderr": "..."}` (the last 16 KiB of stderr, which is not streamed). `signal` is a
  name such as `SIGKILL`. `"lost": true` (nothing else known) when the line to the
  machine it ran on dropped, `"stopped": true` when the core stopped.

At most 16 streams run at once per core (`unavailable` beyond). With `on`, the
relaying core passes frames both ways, CREDIT included. When the machine's core
does not advertise `exec_stream` (an older or upstream core), the relaying core
runs the program through the machine's own way in instead (ssh, or its `--via`
command, as a POSIX `sh` line that does `cd`, `env` and `exec`) and streams that
the same way: the machine needs `sh`, `code` is the transport's exit status (the
program's, as ssh and wsl.exe pass it), and `stderr` is what the transport and the
program wrote to it. A Windows machine without exec streams there fails with
`needs_update`. A plain connection gets `needs_framed`.

## Events

`events.subscribe` replies with a snapshot (`seq`, matching terminals) and,
in framed mode, a channel; in plain mode the connection then carries only
notifications. Notifications are JSON-RPC messages without an id:

```
{"jsonrpc":"2.0","method":"event","params":{"seq":42,"type":"status","terminal":"t7","data":{...}}}
{"jsonrpc":"2.0","method":"heartbeat","params":{"seq":42}}
{"jsonrpc":"2.0","method":"missed","params":{"seq":57,"terminals":[...]}}
```

Each event's `data`, and how to apply it to a snapshot:

| type | data | apply |
|---|---|---|
| `created` | the whole `Terminal` record | add it |
| `lost` | `{reason, exit_code, signal, finished_ms: null}` | kept terminal remains `live`; set these, clear `pid` and drop `foreground` |
| `restarted` | the whole `Terminal` record | replace it; reattach to the relaunched terminal |
| `exit_fallback` | `{exit_fallback}`, null when disarmed | set or drop the exit policy |
| `exit_fallback_started` | `{record, exit}`, where `record` is the new live `Terminal` and `exit` has the old root's `code` and `signal` | replace the record; keep the existing streams |
| `keep` | `{keep, recover}` | set `keep`; when supplied, set `recover` or drop it if null; leave `exit_fallback_started` unchanged |
| `recovery.armed` | `{revision, command, folder, env_keys, state, attempts, ...}`: the record was set or changed (key names of `env`, never values) | set `recovery` (and `recover` = `command`); `terminal.get` has the values |
| `recovery.cleared` | `{reason, revision}`: `keep_off`, `forgotten`, `killed` or `exited` | drop `recovery` and `recover` |
| `recovery.attempt` | `{attempt, command, folder, env_keys, state, ...}`: a relaunch is about to start | set `recovery.state: "launching"` |
| `recovery.running` | `{state, attempts, ...}`: the relaunched program started | set `recovery.state: "running"` |
| `recovery.stable` | `{stable_since_ms, ...}`: it stayed up for `stable_after` or reported readiness; failed attempts are forgotten | set `recovery.state`, `attempts: 0`, `stable_since_ms`, `error: null` |
| `recovery.failed` | `{attempt, error: {kind, message, exit_code, signal, ms}, state, attempts, next_attempt_ms}`: an attempt failed | set `recovery.error`, `state` (`backoff`, then `failed` after `failed_after` in a row), `attempts` and `next_attempt_ms` |
| `slept` | `{at}` | set `state: "asleep"` and `slept_at: at`, clear `pid`, `reason` and `wake_attempt_id`, and drop `foreground` |
| `waking` | `{wake_attempt_id}` | set `state: "waking"` and `wake_attempt_id`, and clear `wake_error` |
| `woke` | `{pid, wake_attempt_id}` | set `state: "live"` and `pid` (null if omitted), clear `reason`, `wake_error`, `wake_attempt_id` and `exit_fallback_started`, and reattach |
| `wake_failed` | `{reason, wake_attempt_id}` | set `state: "asleep"`, `wake_error: reason` and `wake_attempt_id`, and clear `pid` |
| `sleep_options` | `{sleep_after, effective_sleep_after, sleep_after_source, hold}` | set all four; also sent when the machine default changes the terminal's effective timeout |
| `finished` | `{reason, exit_code, signal, finished_ms}` | set `state: "finished"` and these, and drop `foreground`; status is cleared just before (a `status` event) |
| `removed` | `{}` | drop it |
| `status` | `{status, records, reported, status_ms}`: the root status (null when cleared), every record by key, whether it ever reported, and when the root state last changed (epoch ms, or null) | replace all fields present, keeping the last known timestamp for older peers that omit it |
| `turn` | `{turn, state}`: the turn counter after a turn ended, and the word it ended on | set `turn` |
| `title` | `{title}` | set `title` |
| `labels` | `{labels}`: all labels now; plus `record` (the whole `Terminal`) when it newly matches your filter | replace `labels`; with `record`, add it; with a label filter, a terminal that no longer matches leaves your view (you still get this event) |
| `size` | `{cols, rows}` | set both |
| `foreground` | `{pid, name, argv, cwd}`, or null: what runs in it now (the foreground process group's leader) and its folder; read about twice a second | set `foreground` |

`wake_attempt_id` is an opaque string, new for each transition from asleep to
waking. Requests that join an in-progress wake share the same attempt. An
asleep terminal retains its failed attempt ID (including after a broker
restart); a successful wake clears it from the terminal record. Older cores
omit the field from snapshots and events. Treat an omitted ID as unknown,
and do not reuse an ID from a previous event.

`terminal.restart {terminal}` restarts a kept terminal using its configured
recovery command, including for `machine/t7`. It preserves the address,
labels and parent relationships, clears the program's hold, and cancels
input already being delivered. It returns the post-spawn record, or
`unavailable` after 10 seconds. An asleep terminal wakes normally.
Concurrent restarts during sleep or wake, and sends that wake the terminal
during that restart, share one wake attempt. A failed launch leaves it
asleep and emits `wake_failed`. A terminal that is lost and waiting for the
next retry of its recovery record is relaunched at once.

Full records from a core that supports restart always include `restartable`:
a kept terminal with a recovery record (non-empty command), `live` or `asleep` and
not in the middle of entering sleep. Incremental events do not carry the
field. If the record has the key, recompute it after `keep`, `slept`,
`waking`, `woke`, `wake_failed`, `finished` or `lost` from the updated
`keep`, `recover` and `state`. An absent key means the owning core does
not support restart, even if the relay does.

Terminals on machines this core added are in the same stream, addressed as
seen from here (`rohan/t7`), in the same order and filters (`terminal`,
`children_of`, labels). When a machine's line comes back, its terminals that
changed meanwhile arrive as `created` again (replace the record) and those
that went as `removed`; forgetting the machine removes its terminals.

`run --keep` or `terminal.keep {terminal, keep}` keeps a lost terminal live
without a program until this machine's shell can start in its last observed
folder (then its start folder, then home). The original command is never
re-run. Loss closes existing attach streams with its reason; wait for
`restarted` and attach again. An exit with a code and explicit kill stay final.
Death by signal without an exit code is loss (`signaled`) for kept terminals;
non-kept behavior is unchanged. Windows reports no signals, so `signaled` never
fires there: native termination normally reports an exit code. A replacement
killed by a shutdown signal is lost again instead of closing its record.
Repeated failures of a shell restart back off by 1.5, 3, 6, 12, 30, then 60 seconds forever; a
program that lived at least 10 seconds resets the delay. Recovery
runs on every OS after a grace delay, but not while the core stops/restarts
or Windows reports session shutdown.

With a recovery record (`terminal.keep {terminal, keep: true, recovery: {command, folder?, env?},
expect_revision?}`, or `terminal.run` with `recovery`; the older `recover` argv still sets the command) the core
runs `command` again after every loss instead of a shell, with the program's environment, then the saved
overrides, then `recovery.env` (launch variables only: the record is saved and `terminal.get` returns it, events
carry key names). `folder` null means the terminal's last folder, then its start folder. Starting it does not
consume the record: it survives holder loss, Core crashes and cold starts until a client sets another one, clears
it (`recovery: {command: []}`, `--no-recover`, `keep: false`), the terminal is killed, or the program exits on its
own after it was stable. The core never starts a shell on its own while a record is set. `recovery.revision`
goes up by one each time `command`, `folder` or `env` change (the core's own attempts never change it);
`expect_revision` makes a write compare-and-set and fails with `conflict` when the revision differs. A relaunch
that fails (`spawn_failed`, `folder_missing`, `command_empty`) or dies before `stable_after` seconds
(default 30; `exited_early`, `holder_lost`) is retried at 1.5, 3, 6, 12, 24, 48, then 60 seconds, with no attempt
limit. The error is in `recovery.error` and the `recovery.failed` event, and on the screen; `recovery.state` is
`backoff` between attempts and `failed` once `failed_after` (default 10) attempts in a row failed. After a start,
terminals are relaunched parents first, `recovery_stagger_ms` (default 750) apart. `hello.features` lists
`recovery_record` on cores that support it.

During recovery, send/keys/interrupt/attach
return `unavailable`: "lost, waiting for its new shell" (with a record: its next attempt's time); retry after `restarted`.
Server stop parks kept terminals; the next core start gives them fresh shells, or relaunches their recovery record.
Waits end on `lost` as on `finished`: they follow the program, not the kept record.

An initial spawn that times out remains claimed with `reason: "spawn_pending"`;
input/attach are unavailable until the holder answers. It may already be running,
so core does not clear the claim or start another program on a guess. Explicit
kill cancels it; a core restart reconciles the holder. A late spawn failure clears
the claim and retries if kept, or finishes if keep was disabled.

`reason` on a finished terminal: `exited`, `killed`, `server_stop`,
`host_shutdown`, `holder_lost`, `stopped_by_restart`. Kept live records may
also have `reason: "signaled"` or `"exited_early"` (a recovery command that died before it was stable)
while waiting for a new program. `seq` rises by one per event, in order. A `heartbeat`
arrives every 15 s with the current `seq` (when no events are queued for you). A subscriber that falls behind
gets `missed` with a fresh snapshot: drop events whose `seq` is not above
it. `seq` restarts with each core process; take a fresh snapshot after
reconnecting.

## Documents

- `doc.get {name, on?}` returns `{value, version}`. An absent name,
  whether never written or deleted, returns `{value: null, version: 0}`.
- `doc.set {name, value, version, on?}` writes only if the version matches
  and returns `{version}`. Pass version zero to create an absent name. A
  stored `null` has a nonzero version and is not a deletion.
- `doc.delete {name, version, on?}` removes an existing document only if
  the version matches and returns `{removed: name}`. An absent name also
  fails, even with version zero. After re-creation, a version issued
  before the deletion cannot match.
- `doc.list {prefix, on?}` returns `{docs: [{name, version}, ...]}` in name
  order. The prefix is literal; use an empty string for all names. Stored
  nulls are included; deleted names are not.

A stale write or delete fails with kind `conflict`. Read again before deciding
whether to retry. Versions are CAS tokens: don't assume a new document starts
at version 1. Check for the new methods in `hello.methods` or `rpc.discover`
before using them against another core.

Names follow the terminal name rules. Each value is limited to 1 MiB of
serialized JSON. The methods are API-only, with no CLI verb. Core never
interprets their contents.

Writes replace one file per document under `docs/`. On ext4, a power loss
can roll back an acknowledged `doc.set` to the previous version because
the write does not sync the directory. This is the same window as in
fork-30.1 and earlier.

The core loads all documents before serving requests, then copies legacy
records to `docs/` in the background. Reads, writes and listings use the
complete store during the copy. A delete waits for the copy, then checks
its version. If the copy fails, delete returns `unavailable`; resolve the
disk error and restart to retry the copy.

The first delete retires the legacy `docs.json` checkpoint before removing
the document file. Use a clean stop before downgrading: it writes a
checkpoint containing only live documents for older cores. Deletion leaves
only a shared version floor in `docs-floor.json`, not a per-name tombstone. A
broken document file is quarantined with a `.bad` suffix. The core will not
start if it cannot read the saved version floor: resetting it could accept
a stale write. Older binaries do not honor that floor; do not rely on
pre-delete CAS tokens across a downgrade.

Unfiltered event subscribers receive changes as:

```
{"jsonrpc":"2.0","method":"event","params":{"seq":43,"type":"doc","data":{"name":"herdr-app","version":2}}}
```

There is no `terminal` on a doc event. Changes on an added machine arrive in
the same stream with `machine: "rohan"` (this core's name for it). Terminal,
parent and label filters exclude doc events. A subscription may also name the
documents it wants — `docs: ["name", "prefix*"]`, where a name ending in `*`
is a prefix — and hears theirs; naming narrows, as it does in every other
dimension. Naming documents alone gives an empty terminal list in the initial
snapshot and every `missed` snapshot. Naming documents and terminal filters
receives both kinds of events. The event carries no value. A deletion emits
the same event with `version: 0`. Use `doc.get` to read the current value,
including `on` for another machine.

Subscribe before reading. Read documents after subscribing or reconnecting,
a `missed` notification, or a remote machine reconnect: snapshots contain
terminals only, not documents, and changes while disconnected are not replayed.
A remote stream's `missed`, and each successful establishment of its event
subscription (including the first connection), are reported locally as `missed`
to unfiltered and document subscribers, using the local sequence. Refetch documents on all
watched machines after it.

## Status

A terminal's status is whatever its program reported through OSC 7501, the
Program Status Protocol (`idle`, `working`,
`done`, `blocked`, `error`, ...), stored as reported. hc never infers status
from the screen. Programs that don't speak 7501 have no status.
