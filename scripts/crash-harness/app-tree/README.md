# App tree crash test

LPT-2251, the end-to-end test of epic LPT-2246. A tree of agents (conductor → two managers → three executors) runs in the real
Herdr App, in Pi TUI and in GUI v2, on an isolated Core. The Core is lost in four ways. After each, every agent must be Pi
again on its own session file, folder, tab and space within 60 s, an agent that was in the middle of a turn must continue it,
and the next stop of every child must reach its parent. The model is the scripted fake provider (`../fake-openai.mjs`): no real
model is called and no credential exists in the stand.

The headless harness next to it (`../harness.mjs`, see `../README.md`) tests the Core with a GUI v2 stand-in and needs no App and
no desktop. This test adds what the stand-in cannot: the released App, the Herdr Pi integration the App installs, pi-agent-herdr
(`subagent` and its stop notices), the real GUI v2 switch and the App's own view of tabs and spaces.

## What runs

| part | where | what it is |
| --- | --- | --- |
| Core, holder, Pi, fake provider | WSL (ZinPC) | Core built from this checkout; Pi 1.8.0 from npm; `HOME` is the case's scratch folder, Pi's agent dir `<home>/.pi/agent` holds the fake provider and no credential |
| `hc` | WSL | `<runtime>/bin/hc` is a wrapper that runs the Core under `env -i` with a `boot.env` that changes on every simulated boot, so a recovered program sees a different login environment, as after a reboot |
| Herdr App | Windows (ZinPC) | the released build (`APP_TAG` in `setup.sh`) with its own `HERDR_APP_HOME` and `LOCALAPPDATA`, `wsl` and `core` in its `settings.json` pointing at the wrapper; its update check is pointed at nothing |
| Pi packages | agent dir `settings.json` | pi-agent-ide, its `integrations/herdr` (pi-agent-herdr), the Paste Composer and Stereo View (GUI v2); the App installs `herdr-orchestration` itself when it connects |

The tree is built the way the user builds it: the conductor Pi (started with the App's `space.new`) is told by the scripted
provider to call `subagent` for its two managers, and each manager to call it for its executors. `exe2` and `exe3` (the
executors of each manager) are then switched to GUI v2 with the App's `pane.view` command. A manager that follows live helpers
cannot be switched: Pi answers "Wait for Pi and its pending work to finish." So GUI v2 managers are covered only by the headless
harness (its stand-in); here GUI v2 runs on the leaf executors.

The App runs on a private Win32 desktop of its own (`private-desktop/`: a scheduled task in the interactive session creates the
desktop without switching to it, and a worker started there launches the App from a mailbox request with a minimal, explicit
environment). It never touches the visible desktop, so no desktop lock is needed and several runs can overlap.

## Run it

Everything runs on ZinPC, as a job of its admission queue (it builds, runs a Windows App and holds several Pi processes).

```sh
# once: a stand (a job: it builds the Core and installs Pi, the packages and the App)
bash scripts/crash-harness/app-tree/setup.sh /home/user/dev/lpt2251 /mnt/c/Users/user/dev/lpt2251/app

# per run (a job): the App opens on its own private desktop, no desktop lock
node scripts/crash-harness/app-tree/run.mjs \
  --stand /home/user/dev/lpt2251 --work /home/user/dev/lpt2251/run --win-work /mnt/c/Users/user/dev/lpt2251/run \
  --app-exe /mnt/c/Users/user/dev/lpt2251/app/herdr-app/herdr-app.exe \
  --out /home/user/dev/lpt2251/results/app-1 --cases core-kill
```

Pass `--visible-desktop` to open the App on the visible desktop instead; that needs the exclusive ZinPC desktop lock around the run
(never remove the lock file).

`--cases` takes `core-kill`, `holder-kill`, `reboot`, `storm` (the four of the task), `storm-core`, `reboot-twice`, `all`, or
`baseline` (no fault: it only builds the tree and records, for each child, the status the App shows during a slow turn and
whether the stop notice reaches the parent; a diagnosis, not a test).
Options: `--settle <s>` (the recovery window, default 60), `--storm-restarts`, `--storm-uptime`, `--mid-turn exe1,exe2|none`,
`--gui-v2 exe2,exe3|none`. Output in `--out`: `report.md`, one `<case>.json` per case and one `<case>.provider.jsonl`
(what the fake provider received). Paths must stay short: the Core and App sockets live in them.

Use a short `--work`/`--win-work` path and a folder of your own. Close nothing by image name: the driver closes only the App it
started.

## The cases

| case | fault |
| --- | --- |
| `core-kill` | SIGKILL the Core; the holder and every Pi survive; the App stays open |
| `holder-kill` | SIGKILL the Core, the holder and every program; the App stays open |
| `reboot` | the App and every process of the session die, `/run` is wiped, boot variables change; the Core starts cold, then the App |
| `storm` | the App is down; five reboots, the Core living `--storm-uptime` s (8) each; then the App starts |
| `storm-core`, `reboot-twice` | SIGKILL only the Core five times; two reboots in a row |

## What a case checks

1. Isolation: the Core's own `hc exec env` shows the scratch `HOME`, no `PI_CODING_AGENT_DIR` and no credential variable; a
   Windows program started like the App sees none either.
2. Before the fault: every child's stop notice reaches its parent (a message to the child through the App; the parent's model
   must receive the notice).
3. `exe1` and `exe2` are put in the middle of a turn: the fake provider holds the answer to a `SLOWONCE` message.
4. After the fault, within `--settle` s: every agent is Pi (TUI) or a live GUI v2 pane on the same session file and folder; the
   App shows it in the same space and tab; its name is kept; it never ran a bare shell; the interrupted turns continue (the provider
   sees the conversation again) unless the program survived the fault.
5. The "Herdr restarted this agent while it was working, so your last turn was cut off" prompt reaches every agent whose program
   died in the middle of a turn exactly once (GUI v2 panes included) and no other agent (an idle agent, a pane switched from TUI,
   an agent whose program survived the fault).
6. Every child's next stop reaches its parent again, GUI v2 panes included.
7. Relaunch order and spacing from each terminal's `recovery.last_attempt_ms` (judged only when every terminal had one attempt,
   and only for terminals that have a Core parent).

## What it does not cover

- The ZinPC Core runs as a regular user, so Pi's own OSC 7577 resume is on besides the recovery record. The laptop Core runs as
  root, where only the record protects. `../harness.mjs` has the same limit.
- Agents the App starts have no Core `parent` (the App passes none), so the Core's parents-first order is checked only in the
  headless harness, where the terminals are started with `--parent`. Here the order is reported.
- A WSL VM power-off while Windows stays up is simulated by killing the processes; the VM itself is not stopped.
- The App runs with the `wsl` setting, as on the laptop: every terminal runs through the Core in WSL, so there is no second,
  native Windows route to check besides the App process itself.
- GUI v2 runs on the leaf executors only: Pi refuses the switch for an agent that follows live helpers, so a GUI v2 manager
  is covered by the headless harness (its stand-in), not here.
- Under a Core kill (`core-kill`) the Pi programs survive, so that case shows that nothing is lost and the App reconnects, not
  a relaunch; `holder-kill`, `reboot` and `storm` relaunch every program.
- The App process inherits the Windows environment of the machine (names only, never values, are listed in the report when they
  look sensitive). It cannot be cleaned from WSL; every terminal gets the Core's clean variables, which the isolation check
  verifies, and the App on the private desktop starts from an explicit minimal environment.
- A manager's own stop notice waits while one of its helpers is still working; after `core-kill` the held helper survives, so
  the check waits up to 150 s for such a manager.
- The diagnosis case `baseline` has no fault and is not part of `all`.
