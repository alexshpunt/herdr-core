# Pi agents lost after a Core restart: causes and recovery contract

Task LPT-2247 (epic LPT-2246). Evidence comes from the crash harness in `scripts/crash-harness/`, the laptop's journal
and `core.log`, and the code of master at `7019ba9` (Core 0.1.23), Pi 1.8.0 and the Stereo View GUI v2 runtime.
Part 1 is the root-cause report. Part 2 is the contract proposal for LPT-2248, LPT-2249 and LPT-2250.

## 1. Root causes

### Summary

A kept Pi comes back on master only if the Core relaunches it with an environment it can start in, and Pi has re-armed
its one-shot `recover` before the next loss. Either can fail alone, and this morning several did.

| # | Cause | Effect | Evidence |
| --- | --- | --- | --- |
| C1 | The WSL VM powered off four times in two minutes, so the Core "restarted" four times | Each restart kills every Pi and leaves a 12–24 s window to start and re-arm | journal, `core.log` |
| C2 | `recover` is one-shot (`kept.rs`, `terminals.rs`) | One failed or interrupted recovery leaves a bare shell for good | code, harness `storm` with a slow Pi start |
| C3 | A recovered program gets the new Core's environment plus `restart_env`, not its original launch environment | The recovered Pi starts without its agent dir and extension, exits at once, and the shell starts | harness `--launch cli` |
| C4 | A root Core has OSC 7577 resume disabled | Nothing but `recover` protects the laptop | `core.log`, `platform::resume_user` |
| C5 | GUI v2 `recover` refuses unless the hash of the whole environment matches | The refusal exits 1, which the Core reads as "recovered", which starts a shell | `rpc-pane-runtime.ts` (code only) |
| C6 | Pi re-arms `recover` only after it has started, with a single attempt | Any restart before that leaves the terminal without a command | `herdr-orchestration` `followSession`, harness |

The harness reproduces "Pi comes back as bash" on master for C2 and C3. C1, C4 and C5 rest on logs and code. C5 is not
run, because the harness has no real GUI v2 pane (see Limits).

### C1. Not four Core crashes: the WSL VM powered off four times

`journalctl` on the laptop, this morning: kernel boots at 08:07:18, 08:08:06, 08:08:37, 08:09:07 and 08:09:36;
`systemd-logind: The system will power off now!` at 08:07:50, 08:08:35, 08:08:57 and 08:09:28, each 20–32 s after the VM
started and each preceded by `Operation canceled @p9io.cpp (AcceptAsync)`. On every boot a `hc-serve-*` unit started
7–13 s after the kernel and its `hc-hold-*` holder about 2 s later; then Core, holder and every Pi died with the VM.
The fifth boot survived because the user opened an interactive `wsl.exe` (pid 30248 at 08:09:35). `core.log` shows one
`lost=11 stopped_by_restart` line per cold start. Windows had a dirty boot (Kernel-Power 41, OS start 08:05:13) and
the App itself started only at 08:10:54.

WSL2 stops a distribution about 15 s after its last client leaves (`instanceIdleTimeout`, default 15 s), and user
services do not count as clients. Only systemd linger services and the App's ssh mesh were attached. `.wslconfig` sets
neither `instanceIdleTimeout` nor `vmIdleTimeout`. What started the Core 7–13 s after each boot was not found (the
agent-infrastructure worker or the mesh); the contract must survive any restart count, so it does not matter here. A
user-level mitigation (keep a `wsl.exe` client attached, or raise `instanceIdleTimeout`) is outside this epic.

Each of those cold starts needs a Pi to start and re-arm `recover` inside the 12–24 s window. See C2 and C6.

### C2. `recover` is one-shot

`kept.rs` takes the command at relaunch (`t.recover.take()`), and `terminals.rs` `finish()` turns the reason
`recovered` into an immediate shell (`restart_after_ms = now`). `spawn_failed` also consumes it. Whatever ends the
recovery program (a crash, a refusal, a missing option, or the next restart before Pi has re-armed) leaves bash and no
command. This is the "comes back as bash" mechanism.

Harness, slow Pi start (`--pi-start-delay 20`, five restarts 8 s apart, run `run10-slow`): all six terminals end as
bash with no recovery command. The first restart consumes `recover`; the new Pi needs 20 s to start and re-arm; the
second restart arrives after 8 s. With a fast Pi (`run11-api`, storm) the same five restarts leave all six Pi on their
sessions, because Pi re-arms within about 3 s. The outcome is a race between the restart interval and Pi's start time.

### C3. The recovered program does not get the original environment

After a Core crash or reboot the new Core is started by whoever calls `hc` first: an implicit start
(`client.rs` `spawn_with_environment`, `explicit = false`). That Core gets a clean login environment from
`platform::unix_login::environment`: `HOME`, `USER`, `LOGNAME`, `SHELL`, the locale, the Core's own inputs
(`HC_SESSION`, `XDG_*`) and a system `PATH`. Whatever else the launcher put in is gone. `kept.rs` builds the recovery
environment from `program_env()` of that new Core plus the terminal's `restart_env`, which holds only what the
launcher sent as API `env`.

Harness, `--launch cli` (terminals started with `hc run`, which has no `env`; run `run9-cli`): holder-kill and reboot
leave all six terminals as bash. The recovered Pi printed
`Error: Unknown options: --herdr-workflow-model, --herdr-workflow-thinking, --herdr-depth` and
`Warning: No models available`, then `-- the program above ended; this is a new shell --`. It had lost
`PI_CODING_AGENT_DIR`, so it found neither the extension nor the models, and the one-shot `recover` was consumed (C2).
A probe that wrapped the real recovery command in `env` showed the diff: the recovered environment lost
`PI_CODING_AGENT_DIR`, `PI_OFFLINE`, `PI_TELEMETRY`, `NODE_OPTIONS`, `HC_BIN` and the marker variables, and gained the
login `PATH`, `TMPDIR` and `DEBUGINFOD_URLS`. A Pi that survives the same crash for a few milliseconds starts a Core
itself with its own `hc` calls, which is why the implicit start is the normal path.

Control, `--launch api` (terminals started through the API with the launcher's environment as `env`, as the App does;
run `run11-api`): core-kill, holder-kill, reboot and a fast storm all end with six Pi terminals on the same sessions,
folders, labels, names and parents, re-armed within about 3 s; child messages and exit notes reach their parents. So
master recovers a kept Pi when the launcher's environment is in `restart_env`, and loses it when the recovery command
depends on variables set any other way. Terminals started by `hc run` from inside a Pi (helpers, subagents) carry no
`restart_env`.

The laptop's live records show the same signature: restarted Pi terminals are `argv ['/bin/bash']` with
`recover [node, pi, --session F]` and only three `restart_env` keys. How many of this morning's losses were C3 and how
many C2 was not measured; that needs the App's real launch environment, which this task must not read.

### C4. OSC 7577 resume is off for a root Core

`platform::resume_user` requires a non-root euid, and a root Core logs that on every start. OSC 7577 is the second
recovery path: the program reports its own resume command and the Core replays it. The laptop Core runs as root, so
`recover` is its only protection and C2 and C3 hit it with nothing behind it. The harness Core runs as a regular user
with resume on, so it shows the better case. A `--as root` mode was not built.

### C5. GUI v2 refuses to reopen when the environment hash differs

`rpc-pane-runtime.ts` stores `plan.env`, a SHA-256 over the whole process environment except a small `CORE_ENV` set
(`HC_SCOPE`, `OSC7577_TOKEN`, `HC_TERMINAL_*`, `COLUMNS`, `LINES`, `PWD`, `OLDPWD`, `_`, `SHLVL` and its own markers). It
installs `recover = [node, rpc-pane-runtime.ts, "recover", plan.json, view]`. At recovery it recomputes the hash. On a
mismatch it sets `herdr.rpc.error` and `herdr.view=tui`, throws, and exits 1, and the Core reads exit 1 as "recovered"
and starts a shell (C2). The hash covers `PATH`, `XDG_SESSION_ID`, `WSL_INTEROP`, `SSH_AUTH_SOCK`, `DBUS_*` and the
like, so any Core that did not come from the same login (every cold start and every implicit start, see C3) produces a
different hash. A GUI v2 terminal is expected to be lost on nearly every restart. Not run in the harness.

### C6. Pi re-arms after it starts, with one attempt

The orchestration extension (`followSession`, on `session_start` and `agent_end`) looks the terminal up once and
calls `hc keep` with the Pi command. It needs `keep` and ownership, warns once, and returns early when
`PI_HERDR_PANE_RECOVERY` is set and the session did not change. Until it runs the terminal has no command. The harness
measures warm Pi arming 0.6–5 s after launch; the 20 s variant is the C2 test.

### Other findings

- **Names.** The harness creates terminals with `--name`, and the record `name` stayed across every recovery. The
  `null` names on the laptop (`t2xj`, `t2y1`, `t236`, `t33d`, ...) belong to terminals created without a name; their
  agent name is only in labels such as `herdr.helper-name`. Not reproduced as a Core loss.
- **Parents and notes.** Parent addresses survive. After recovery a child's `hc send` and a killed child's
  `<hc>tN name exited` note reach the parent as before (`run11-api`).
- **Relaunch burst.** The Core's relaunch loop starts every kept terminal in one pass with no spacing, so every
  recovered Pi can start model calls together. The harness uses no real model and cannot show the provider
  "Overloaded" errors; the missing spacing is read from `kept.rs`.
- **Isolation.** Every run used an isolated Core and a fake OpenAI provider. No key was read, no model was called.

### Harness runs

All on ZinPC WSL: Core 0.1.23 built from master, Pi 1.8.0, six terminals (`cond`, `mgra`, `exe1`, `exe2`, `mgrb`,
`exe3`; the GUI v2 ones ran as TUI). Run ids refer to result folders on ZinPC and are not committed; each run
regenerates its `report.md` and JSON.

| run | launch | Pi start | cases | result |
| --- | --- | --- | --- | --- |
| `run11-api` | API with env | warm | core-kill, holder-kill, reboot, storm (5 restarts, 8 s apart) | 6/6 Pi on the same session in every case, re-armed in 3–5 s |
| `run8` | API with env | warm | storm-core (SIGKILL the Core five times) | 6/6 Pi |
| `run9-cli` | `hc run` | warm | holder-kill, reboot | 6/6 **bash** in both |
| `run10-slow` | API with env | +20 s | storm | 6/6 **bash** |
| `run10-slow` | API with env | +20 s | reboot | 6/6 Pi (a single restart is survivable) |

### Limits of the harness

- GUI v2 is not exercised. It needs a Stereo View checkout and a pane process; C5 rests on the code.
- The Core runs as a regular user, so OSC 7577 resume is on (the laptop: off).
- The reboot case kills every process of the sandbox and wipes its runtime dir. It cannot reproduce a WSL VM power-off
  (C1) itself.
- `--restore-screen` is on in the failing runs so a failed recovery's output stays readable; the laptop does not set
  it. It changes no recovery logic.

## 2. Contract proposal

The Core stays generic. It stores and relaunches an opaque command with a folder, environment overrides and a parent. It
does not know what Pi, a session or a model is. The Pi integration and the GUI v2 runtime own the content of the command.

### 2.0 One environment allow-list

One list serves the record's `env` (2.1), what the App and Pi send (2.2) and what GUI v2 stores and restores (2.3). It
lives here, and both sides test against it. LPT-2250 confirms it against `rpc-pane-runtime.ts` before it is frozen.

- **Included:** `PI_CODING_AGENT_DIR` (also derived from `--agent-dir`), `PI_OFFLINE`, `PI_SKIP_VERSION_CHECK`,
  `PI_TELEMETRY`, the profile variables, and the `HERDR_*` and `PI_HERDR_*` variables the Herdr extensions read.
- **Not stored:** `PI_CODING_AGENT` and `AI_AGENT` (the runtime sets them itself).
- **Excluded:** the runtime's own markers (`PI_HERDR_PANE_RECOVERY`, the fence, view, error and owner variables), the
  `CORE_ENV` set (`HC_SCOPE`, `OSC7577_TOKEN`, `HC_TERMINAL_*`, `COLUMNS`, `LINES`, `PWD`, `OLDPWD`, `_`, `SHLVL`), and
  everything that changes with a boot or a login: `PATH`, `XDG_*`, `WSL_INTEROP`, `SSH_AUTH_SOCK`, `DBUS_*`, `DISPLAY`,
  `TERM`.
- **Never credentials.** Any name that looks like one (`*_KEY`, `*_TOKEN`, `*_SECRET`, `*PASSWORD*`) is never stored,
  even if a future profile variable matches the rest of the list.
- **Deny-list (per-process and secret values, which the new process regenerates itself):** `PI_HERDR_RPC_OWNER`,
  `PI_HERDR_PANE_FENCE`, `PI_HERDR_PANE_VIEW`, `PI_HERDR_PANE_ERROR`, `PI_HERDR_PANE_RECOVERY`,
  `HERDR_PLANNOTATOR_SOCKET`, `HERDR_PLANNOTATOR_TOKEN`, `HERDR_PLANNOTATOR_SESSION_ID`, and any API key or token.
  The deny-list wins over the `HERDR_*` and `PI_HERDR_*` patterns. LPT-2249 checks the record against it in a test, and
  fixes the exact allow-list from the App's real launch path.

### 2.1 LPT-2248: the Core's durable recovery record

**What it replaces.** The one-shot `recover` argv. The record is stored in `terminals.json` per terminal, is written
before any relaunch, and is never consumed by a relaunch.

**Fields.** `terminal.get` returns them as `recovery`; `terminal.keep` and `terminal.run` accept `command`, `folder`
and `env` as `recover`.

| field | meaning |
| --- | --- |
| `command` | argv, opaque to the Core |
| `folder` | working directory for the relaunch; default the terminal's last cwd, then its start cwd |
| `env` | overrides over the new Core's program environment; the successor of `restart_env` (both are applied, `env` wins) |
| `revision` | integer, +1 on every change of the record |
| `state` | `armed`, `launching`, `running`, `backoff`, `failed` |
| `attempts` | consecutive failed relaunches |
| `last_attempt_ms`, `next_attempt_ms`, `stable_since_ms` | timestamps |
| `error` | `{kind, message, exit_code, signal, ms}` of the last failure, or `null` |

`error.kind` is one of `spawn_failed`, `exited_early`, `holder_lost`, `folder_missing`, `command_empty`.

The terminal's `parent`, `name` and `labels` are not part of the record. They are terminal fields that a relaunch must
keep as they are (the harness shows they survive today).

**Compatibility.** An older App or integration keeps working. `terminal.keep` still accepts the old `recover` argv
array and treats it as `command` only (folder and env stay as they are). `terminal.get` still returns `recover`
(equal to `recovery.command`) and `restartable`. Unlike the old field, `recover` no longer disappears after a
relaunch.

**Feature gate.** A Core that has the new record advertises the hello feature `recovery_record`. Clients gate on it and
fall back to the old `recover` argv when it is absent. The App gates on this feature (and `hello.methods`), not on a
version number.

**What `env` may hold.** Only the allow-listed launch variables of 2.0. Never credentials, API keys or tokens: the record is stored in `terminals.json`, shown by
`terminal.get` and carried by events. The Core does not filter by value, so the senders (2.2, 2.3) own the allow-list,
and `recovery.attempt` lists key names only.

**When it changes.**

1. `terminal.keep` or `terminal.run` sets it: `state=armed`, `revision+1`. Setting an identical record does not bump the
   revision. `expect_revision` on `terminal.keep` makes an update compare-and-set.
2. The program is lost (Core crash, holder loss, reboot, update): the Core relaunches `command` in `folder` with `env`
   (`state=launching`, then `running` once the program has started).
3. The program exits within `stable_after` (default 30 s) of the relaunch: a failed attempt. `attempts+1`, `error`
   filled, `state=backoff`, `next_attempt_ms = now + delay`.
4. Delay: 1.5 s doubling to a cap of 60 s (1.5, 3, 6, 12, 24, 48, 60, 60, ...). No attempt limit.
5. The program stays up for `stable_after`: `attempts=0`, `error=null`, `stable_since_ms` set, `state=running`. The record
   stays for the next loss; it is not consumed.
6. A Core restart during `launching` or before `stable_after` counts as a failed attempt (`holder_lost`); `attempts` and
   the delay carry over, so a restart storm backs off instead of resetting.
7. The program exits on its own after the stable period while the Core is up (the user quits Pi): the terminal ends as
   today and the record is cleared.
8. `hc keep tN --no-recover`, `terminal.keep` with an empty command, and `hc kill` clear it. `hc restart tN` makes the
   next attempt immediate.

**Never a bare shell while a command is set.** In `backoff` and `failed` the terminal keeps its screen and shows one
Core-written status line (`recovery failed: <message>; retry in 12 s`). It runs no shell. A shell starts only when the
record is cleared (7, 8) or the terminal never had one. After `failed_after` consecutive failures (default 10) the state
reads `failed` for display, and retries continue at the 60 s cap.

**Events** (on `hc events` and the API): `recovery.armed`, `recovery.attempt {attempt, command, folder, env_keys}`,
`recovery.running`, `recovery.failed {attempt, error, next_attempt_ms}`, `recovery.stable`, `recovery.cleared {reason}`.
Each carries the terminal, the `revision` and the time. `terminal.get` carries the same fields, so a late client
reads the state without the events. `env_keys` lists names only, never values, so a missing variable is visible.

**Environment order.** New Core's program env, then `restart_env`, then `recovery.env`. This closes C3 for any
launcher that puts the variables into the record.

**Relaunch order and spacing (the "Overloaded" report).** One recovery pass launches parents before children, with
`recovery_stagger_ms` between launches (default 750 ms; a config key). Six terminals start over 4 s, thirty over about
22 s. Only the Core sees all kept terminals at once, so the spacing belongs here and not in Pi. Pi adds its part in 2.2:
a recovered Pi continues an interrupted turn and retries provider errors with backoff.

**Names.** The relaunch keeps `name` and `labels`. The laptop's null names come from terminals created without a name,
so the App should send `name` (not only `herdr.helper-name`) for helpers it wants to find again.

**Tests the Core must keep.** The harness's four cases with `--launch cli` and `--launch api`, a
`--pi-start-delay 20` storm, and a recovery program that exits at once ten times in a row (backoff, no shell, no
attempt limit). `--expect-failures` is dropped when LPT-2248 lands.

### 2.2 LPT-2249: what the Pi integration (herdr-app) sends and when

**When.** `terminal.keep` with the record, first thing after `session_start` and before any model call. Again on every
change of the session file or id (new, fork, resume), the working folder (teleport), the model, the thinking level, the
profile or the mode. Debounced by 300 ms, idempotent (no revision bump when nothing changed), with `expect_revision`.
If the Core is unreachable it retries with the same backoff rather than one attempt (closes C6). It is not re-sent
on every `agent_end`.

**What.**

- `command`: `[node, cli.js, --session <file>, --model <id>, --thinking <level>, <Herdr launch flags>,
  --herdr-workflow-recovery]` (what Pi sends today, plus the profile and mode below).
- `folder`: the session's working directory. After a teleport it is the new folder. The integration updates `folder`
  and the session file in one `keep` call, so the Core never holds a new folder with an old session. A missing folder
  at recovery is reported by the Core as `folder_missing` and retried; it does not fall back to `$HOME`.
- `env`: the allow-list of 2.0 and nothing else. The App sends the same set as `env` in `terminal.run`, so the record
  exists before Pi has started (closes the window in C6). Helpers a Pi launches with `hc run` must pass the same set
  through the API, not the CLI.
- `model`, `thinking`, `profile`: flags of the command, so the recovered Pi is the same agent.
- `mode`: `--herdr-workflow-recovery` makes the recovered Pi report `startup: recovered` and reopen the session.
  **User decision (2026-12-07):** an agent that was in the middle of a turn continues that turn on its own; an idle
  agent just reopens and waits. The Core's parents-first 750 ms spacing staggers the continuations, and a continuing Pi
  retries provider errors such as "Overloaded" with backoff instead of giving up. A turn that was not running is never started.
  The interrupted turn is detected from the session file at resume (the last user or tool message has no final
  assistant message). The record does not change per turn: no revision bump on `agent_start` or `agent_end`. A resumed
  turn retries provider errors with Pi's own backoff, on top of the Core's stagger.
- Labels it keeps: `herdr.space`, `herdr.tab`, `herdr.project`, `herdr.pi` (refreshed by the new process).
- `name`: the App sends `name` in `terminal.run` for every agent and helper it starts, not only `herdr.helper-name`.
- Role prompt (LPT-2161): the App stages a private prompt snapshot per launch. The record must point at a snapshot that
  outlives the process, or the integration re-stages it on recovery, so a recovered Pi keeps its role prompt.
- WSL wrapper shells (LPT-2131): when Pi runs inside an interactive Bash wrapper, the record's command is the Pi
  command, not the wrapper. A deliberate `/quit` clears the record and the wrapper shell keeps running. LPT-2249 covers
  this with Restart, Wake and Teleport.
- No double relaunch: only the Core relaunches. The App's own pane recovery and GUI v2 reopen only re-attach and re-arm
  through `terminal.keep`; they never start a second Pi for the same terminal. LPT-2249 and LPT-2250 test it together.
- A `failed` recovery gives the App one Error history entry per failure episode, carrying `error.kind` and `message`,
  entered when the state becomes `failed`, not repeated per attempt, closed on `recovery.stable` or `recovery.cleared`
  (LPT-2269). During `backoff` the row shows "recovering, retry in N s", not an error.

**What it must not do.** Pi clears the record only when the user quits it on purpose, never on a shutdown during a loss
(a signal, a terminal hang-up, a Core restart).

### 2.3 LPT-2250: GUI v2 environment allow-list and TUI fallback

- Restore instead of compare. Replace the whole-environment hash with the allow-list of 2.0. `plan.env` stores the
  allow-listed values themselves. On recover the runtime re-applies them over the new Core's environment and reopens GUI
  v2 as before. A differing value is not a reason to leave GUI v2; `herdr.rpc.error` only names the variables that were
  restored. Without this, every Core restart from a different login would drop the user out of GUI v2 for no real reason.
- Pi falls back to a TUI on the same session and folder only when GUI v2 itself cannot start: the plan or entry is
  missing, the RPC writer or broker fails to start, or the plan version is unknown (`herdr.view=tui`; `herdr.rpc.error`
  says why). The process keeps running as that Pi. It exits non-zero only when even the TUI cannot start; the Core's
  backoff (2.1) then retries and the terminal never becomes a shell.
- The runtime installs `recover` through `terminal.keep` with the record fields of 2.2 and re-arms after a reopen. By the
  code, the reopened TUI does not re-arm: `followSession` returns early when `PI_HERDR_PANE_RECOVERY` is set and the
  session did not change. LPT-2250 verifies this and removes the early return for the `keep` call.
- Test: a GUI v2 stand-in in the harness (a Stereo View checkout plus a pane process) must show `exe2` and `mgrb` back
  as GUI v2 on their own sessions after every case, and as TUI only in an injected case where GUI v2 fails to start.

### 2.4 Open points for the managers

1. Accepted: `stable_after` 30 s and `recovery_stagger_ms` 750 ms as defaults; both are config keys.
2. Decided: `failed` raises an App notice, one Error entry per episode (2.2, LPT-2269). The Core only exposes the state
   and the event.
3. The allow-list (2.0) is confirmed against the runtime code by LPT-2250 and against the App's launch by LPT-2249.
4. Outside the epic: keep a `wsl.exe` client attached or raise `instanceIdleTimeout` so the VM does not power off (C1),
   and run the laptop Core as the user so OSC 7577 resume works (C4).
