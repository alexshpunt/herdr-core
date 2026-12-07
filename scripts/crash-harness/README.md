# Crash harness

The root-cause report and the recovery contract that came out of it are in `crash-report-lpt-2247.md` next to this file.

Reproduces what happens to kept Pi terminals when the Core (and its holder) die, the machine restarts, or the Core
restarts repeatedly. It runs an isolated Core in a scratch tree, starts a fleet of real Pi processes against a fake
OpenAI provider (no model is called, no key is read), injects a fault and reports, per terminal, what runs afterwards.

It never touches a live Core: every case has its own `HOME`, `XDG_*`, runtime dir, `HC_SESSION` and Pi agent dir, and
an isolation check (`hc exec env`) fails the case if the Core sees another agent dir or a secret-looking variable.

## What a case does

1. Starts a Core in a sandbox under `--work` (default `/var/tmp/crash-harness`) and a fake provider on a free port.
2. Launches six kept Pi terminals nested like Herdr subagents:
   `cond` → `mgra` → `exe1`, `exe2`; `cond` → `mgrb` → `exe3`. Each has a folder and `herdr.space/tab/project` labels.
   `exe2` and `mgrb` are GUI v2 terminals when `--stereo` and `--paste` are given (see "GUI v2 stand-in"), else Pi TUI.
3. Waits until each Pi has a session file and has armed its `recover` command, records the "before" state and checks
   that a child's `hc send` reaches its parent.
4. Injects the fault, then watches every terminal until all are Pi again or nothing changes for 15 s.
5. Records the "after" state (what runs, which session, folder, labels, name, parent), the last screen lines, whether a
   child's message still reaches its parent, and whether a killed child's exit note reaches its parent.

## Cases

| case | fault |
| --- | --- |
| `core-kill` | SIGKILL the Core; the holder and every program survive; the next `hc` call starts a Core |
| `holder-kill` | SIGKILL the Core, the holder and every program together; the next `hc` call starts a Core |
| `reboot` | every process of the session dies, the runtime dir is wiped, boot-varying variables change, then a cold start |
| `storm` | five reboots, the Core lives `--storm-uptime` seconds (default 8) between them: 5 restarts within a minute |
| `storm-core` (extra) | SIGKILL only the Core five times |
| `reboot-twice` (extra) | two reboots, the second after the first settled |
| `gui-start-failure` (extra, needs `--stereo`) | `exe2`'s recovery plan gets an unknown version and `mgrb`'s plan is deleted, then as `holder-kill`: both must come back as Pi TUI on their own sessions, never as a shell |

## Run

```sh
node scripts/crash-harness/harness.mjs \
  --core target/debug/herdr-core --pi-cli <pi>/dist/bundle/cli.js --integration <herdr-orchestration extension dir> \
  --out results --cases core-kill,holder-kill,reboot,storm --restore-screen --no-gui
```

Prepare three things next to the checkout: the built Core (`cargo build`), Pi installed from npm
(`npm install @earendil-works/pi-coding-agent` in a scratch folder) and a copy of the installed `herdr-orchestration`
Pi extension. `run-job.sh` wraps the command above and finds them by default under `HARNESS_BASE`
(`src/target/debug/herdr-core`, `pi/`, `integration/herdr-orchestration`; override with `HARNESS_CORE`, `HARNESS_PI_CLI`,
`HARNESS_INTEGRATION`, `HARNESS_WORK`, `HARNESS_OUT`). Run it on a test machine, never next to a Core you use. Output: `report.md`, one `<case>.json` per case (before/after
snapshots, timeline, screens, core log) and one `<case>.provider.jsonl` (what the fake provider received).

Options: `--launch api|cli` (default `api`: terminals start through the API with the launcher's environment as `env`, like
the App; `cli`: `hc run`, the core's environment only), `--pi-start-delay <s>` (delay Pi's start to model a slow cold
machine), `--restore-screen` (the Core keeps each screen across a loss so the report can show what a failed recovery
printed; it changes no recovery logic), `--settle <s>`, `--storm-restarts`, `--storm-uptime`, `--expect-failures` (exit 0
even when terminals are lost, for use while a bug is known). Cores with the durable recovery record (LPT-2248) bring
every terminal back on its Pi session, so the harness runs without it.

## How a Core comes back

After a fault the harness starts the Core the way real clients do: an ordinary `hc` call finds none and starts one
*implicitly*, which gives it a clean login environment, not the caller's. `hc server start` (explicit) would instead
hand the Core the caller's whole environment and hide the loss of per-launch variables. Every program a recovered
terminal runs gets the new Core's environment plus the terminal's recorded `restart_env`.

## GUI v2 stand-in

With `--stereo <pi-stereo-view checkout>` (after `npm ci` in it) and `--paste <pi-agent-paste checkout>`, `exe2` and `mgrb`
run as GUI v2 terminals on the real pane runtime. `gui-v2-launch.mjs` is their program and stands in for the App's mode
switch: a real Pi makes the first turn against the fake provider; Stereo View's `stageRpcPane` writes the recovery plan;
`keepRecovery` installs the recovery record; then the process becomes the pane broker, which runs Pi in RPC mode and
publishes the `herdr.view=gui-v2` and `herdr.rpc` labels. The Pi RPC child, the broker, the plan and the `recover`
command are the real ones. Only the App is missing, so messages to or from a GUI v2 pane are not checked.

The Core's own record for a GUI v2 terminal holds the App's variables (`PATH`, `HC_BIN`) but not Pi's, so every recovery
has to restore `PI_CODING_AGENT_DIR` and the other allow-listed variables from the plan (crash report, section 2.0). The
report names the restored variables per terminal.

Expected after every case: `exe2` and `mgrb` are `gui-v2-same-session` (runtime process, Pi RPC child on the same
session file, GUI v2 labels), the rest `pi-same-session`. In `gui-start-failure` the two are `pi-same-session` (Pi TUI,
`herdr.view=tui`, the reason in `herdr.rpc.error`). A shell is a failure in every case.

Run it with the optional `HARNESS_STEREO` and `HARNESS_PASTE` variables of `run-job.sh`.

## What else a case checks (LPT-2251)

- **Interrupted turns.** Before the fault `exe1` and `exe3` are put in the middle of a turn: the fake provider holds the answer to
  a `SLOWONCE:<ms>:<key>` message. After a recovery the Pi must continue the turn on its own, which shows as a new request holding
  the message. A program that survived the fault (`core-kill`) was never interrupted and passes. `--mid-turn a,b` picks the
  terminals, `--mid-turn none` turns it off. Only Pi TUI terminals can be typed into; the GUI v2 stand-in cannot.
- **Relaunch order.** From each terminal's `recovery.last_attempt_ms` the report lists the order and the gaps. In the single-pass cases
  (`core-kill`, `holder-kill`, `reboot`) parents must come before children with at least 600 ms between launches (the Core's
  `recovery_stagger_ms` is 750). A storm relaunches in several passes and is not judged.
- **No bare shell, ever.** A terminal that is a shell at any observation after the fault fails the case, even if it later becomes Pi.
- The exit code is non-zero when any case has a failure; `--expect-failures` inverts it.

The fake provider also scripts tool calls (`@@CALL:<base64url JSON>@@`), which the App tree test uses.

## The App tree test

`app-tree/` runs the same tree in the real Herdr App on Windows, with the Herdr Pi integration the App installs, pi-agent-herdr and
the real GUI v2 switch, so that stop notices and messages to GUI v2 panes are covered too. See `app-tree/README.md`.

## Limits

- GUI v2 terminals run as Pi TUI unless `--stereo` and `--paste` are given (see "GUI v2 stand-in"); the report states
  which it was. The stand-in has no App: no mode switch, no input fence, no messages through the pane (the App tree test
  covers those).
- The Core and Pi run as the invoking user. A root Core (OSC 7577 resume disabled) is not modelled.
- `--pi-cli` is Pi 1.8.0 installed from npm; the extension is a copy of the installed `herdr-orchestration`.
