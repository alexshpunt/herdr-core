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
   `exe2` and `mgrb` are meant to be GUI v2 terminals (see "Limits").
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
even when terminals are lost, for use while a bug is known).

## How a Core comes back

After a fault the harness starts the Core the way real clients do: an ordinary `hc` call finds none and starts one
*implicitly*, which gives it a clean login environment, not the caller's. `hc server start` (explicit) would instead
hand the Core the caller's whole environment and hide the loss of per-launch variables. Every program a recovered
terminal runs gets the new Core's environment plus the terminal's recorded `restart_env`.

## Limits

- GUI v2 terminals run as Pi TUI unless `--stereo` points at a Stereo View checkout (see `lib/gui-v2.mjs`); the report
  states which it was.
- The Core and Pi run as the invoking user. A root Core (OSC 7577 resume disabled) is not modelled.
- `--pi-cli` is Pi 1.8.0 installed from npm; the extension is a copy of the installed `herdr-orchestration`.
