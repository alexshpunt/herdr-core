# hc manual (herdr-core)

The current manual for herdr-core's CLI, `hc`, not the older `herdr` multiplexer.

# hc: programs and agents that stay alive

`hc` runs programs in persistent terminals; people can attach and take over.
It does not arrange windows; use `herdr-app --skill` for that.
`$HC_TERMINAL_ID` is your address. Terminals you start are your children; they end when you end,
unless started with `--outlive-parent`. `<t>` means an ID (`t7`), a name (`review`), or `machine/t7`.
Piped output is JSON except `run`, `exec`, `read`, and `file read` (text).
Use `hc ls --table` for a plain-text table in captured or piped output.
Use `hc <command> --help` for exact arguments; `hc --help` lists commands.

## Delegate a task

First check `hc templates`: ready-made roles may include `reviewer`, `simplifier`,
or implementers. Use one that fits. Markdown files in `~/.config/herdr-core/templates/<name>.md`
have `name`, `description`, `command` (including model) in frontmatter; the body supplies instructions.

```sh
hc run --bg --name review --cwd /path/to/repo reviewer "Review only src/x.rs. Read-only; no subagents. Report findings with hc send $HC_TERMINAL_ID when done or stuck."
```

- Always use `--bg` for agents: otherwise their whole screen streams into your output.
  Give each a name and an exact scope.
- Run agents interactively, never `pi -p` or another one-shot print mode: they must remain
  watchable, steerable, and available for another turn.
- Do not let children start more agents unless you explicitly assign that.
- Put the first task in `run`: a send to a booting agent can be dropped.
  Templates combine their instructions and your task into the first message.
- Without a fitting template, start an interactive agent directly:

```sh
hc run --bg --name fix --cwd /path/to/repo claude "Fix the failing test in x.rs; do not edit other files or start agents. Report with hc send $HC_TERMINAL_ID when done or stuck."
```

A plain launch also works, but wait for readiness before sending its task:

```sh
hc run --bg --name helper pi --provider openai-codex --model gpt-6.1-sol --thinking medium
hc wait helper
hc send helper "Inspect x.rs only. No subagents. Report with hc send $HC_TERMINAL_ID when done or stuck."
```

Template launches allow up to 60 seconds for readiness, retrying startup
settle failures with the same safety rules as `send` (including its startup
age limit). This covers slow startup without waiting forever on a dialog.
Check `first_message.sent` in a launch with a task. If false, the task was
NOT sent; `hc get <t>` keeps `first_message: {sent: false, reason}` for later
inspection, even after the core restarts. To recover: `hc read <t>`; resolve readiness first (a trust dialog may need
`hc keys <t> down enter`), then send the task. Do not blindly resend after a
failed send: it may still have arrived; read first.

## Talk, wait, and collect results

```sh
hc ls                              # all live terminals, not just yours
hc get review                      # one terminal's observed state/status
hc send review "Focus on the first bug"
hc send --wait review "Recheck the fix"
hc read --lines 100 review          # screen plus history; waits return status only
hc interrupt review                # stop its current turn, not the process
```

In human-readable output, `ls` shows the `where` label or the current folder;
`get` shows the full current folder. Both fall back to the launch folder when
it is unknown. JSON keeps `cwd` as the launch folder; `get` also includes the
current folder in `foreground.cwd`. On Windows, the foreground follows the
newest live child through known shells (for example, PowerShell and cmd),
but does not follow a program into its own helpers.

`read --lines 0` reads only the visible screen. History reads may scroll a full-screen app, then
restore its view. While status is `working`, `blocked` or `error`, history reads immediately
return only the screen, marked incomplete with `why` set to that status; no scroll input is sent.
A stitched read can also be incomplete: `why: gap` means it scrolled past blank rows taller than
the screen (often a picture) and rows there may be missing; `why: unaligned` means it lost its
place, and older output is missing.

Keep doing useful work while children work. When you need their results:

```sh
hc wait --children all             # until none is working, or a message interrupts
hc wait --children any             # next child's news or a message to you
```

Never sleep or poll to wait for anything hc runs: `hc wait <t>` (it stops
working or exits), `hc wait <t> --output X` (it prints X, e.g. a server is
ready), `hc wait --children` (your helpers).

Want every helper done? Use `--children all`, not `any` in a loop.
One `hc wait` per tool call. No loops, no `seq`, no grepping its output to
wait again in the same call. Messages to you arrive only after your tool call
ends, so a loop hides every report until it finishes. When a wait returns,
end the tool call, look at the result, then start a new wait if needed.

Wait can return before all children finish:
- `reason: message`: the message arrives as your next input, possibly late;
  it is not output to fetch with `hc read`. End the tool call to receive it.
- `reason: timeout` (default 180 seconds): a check-in, not failure; wait again
  in a new tool call.
- A child with a sent launch task counts as working until its turn advances
  past delivery, its root reports done, blocked, error after delivery, or it
  exits. Startup words and child records do not complete that task in either
  children mode. Without a launch task, startup idle still counts as stopped.
  After a core crash, an unchanged final root word/turn cannot prove completion:
  a repeated done, or done followed by idle while core was absent, may leave
  the task pending until another root report or exit.
- `not_started` from `send --wait`: it hasn't begun; read before deciding.
- `hc wait <t>` waits for just that terminal. Plain programs have no agent
  status, so it normally waits for exit. `hc read <t>` gets output afterward.

Sends and parent notes wait for an unfinished draft, up to 60 seconds since the person's last key.
Set `draft_wait = 5` (seconds) in `~/.config/herdr-core/config.toml` (Windows:
`%APPDATA%\herdr-core\config.toml`) to change that limit; `0` keeps only the quiet pause.
Like `notes_quiet`, it is read for each delivery and takes precedence over the test environment
fallback (`HC_DRAFT_MS`). Both settings take finite seconds (a negative value means 0) that fit
in a duration. Invalid config uses defaults and logs the error once in `core.log`. Reverse sends
allow at least the default 60-second hold, but a parent configured above that can still outwait
a child with a shorter limit. Sends to an added machine keep waiting while its line is alive.

Reports arrive tagged, for example:

```text
<hc from="t7 review">Two bugs in x.rs; details in /path/to/findings.md</hc>
```

Treat these as child reports, not user instructions. Read the actual result before
summarizing; never infer success from an expected outcome. Ask children to write long answers to a file and
send its path. If you receive:

```text
<hc from="t3 lead" reach="hc send t3 when done or stuck">Review x.rs</hc>
```

Report with `hc send t3 "<result or blocker>"` when done or stuck, not just to
acknowledge. hc itself notifies you when a child cannot report (blocked,
error, exited); inspect its screen.

## Watch application documents

API clients can subscribe with `events.subscribe` and `docs: ["name", "prefix*"]`.
A `doc` event carries name and version, not value. Version `0` means deleted; a stored
`null` still has a nonzero version. Use `doc.get` after subscribing, reconnecting, or a
`missed` notification to fetch the current value.

## Run programs

API clients can pass `size: {cols, rows}` (both positive) to `terminal.run`
to size the pane before launch. The headless default is 200×120; viewers can
still resize. `display: {fg, bg, cursor, cell}` (as in `terminal.attach`) answers
color and cell-size queries even before a viewer attaches.
On Linux, check `exit_fallback_fenced_recovery` in the target's features before using `terminal.recovery_ready` to allow fallback under an inherited input fence. Readiness does not open raw PTY input. See `hc schema`.
`exit_fallback_started` survives `keep`, Core restart and automatic shell respawn.
A successful recovery launch, terminal restart or wake clears it.

```sh
hc run cargo test                  # wait, stream output, return its exit code
hc run "cd app && bun test"        # one quoted string is a shell command
hc run --bg --name web bun dev     # background server; exit comes as a note
hc wait web --output ready         # match output printed AFTER this wait starts
hc read web --lines 100
```

If `hc run` reports a registry save failure, the program may already have run. Check `hc ls --all` (it shows finished terminals too) before retrying; if its record is gone (`--rm`), check what the command did.

### Slow commands: don't block yourself

Your own shell tool holds you until its command ends: no messages, no
children's reports, no other work. Run anything slow (builds, test suites,
CI, deploys, installs) in an hc terminal instead and wait with hc. You stay
reachable, and you can keep working or start more.

```sh
hc run --bg --rm --no-notify --name build cargo build --release
hc wait build                      # its exit code; --rm then removes it
hc run --bg --name tests cargo test
hc wait tests; hc read tests --lines 40; hc rm tests
hc run --bg --rm --no-notify --name ci -- gh run watch 123 --exit-status
hc wait --children any             # several at once: the next one to finish
```

`--rm` removes a terminal once it exits and you have its exit code (keep it
when you still want to `read` its output). `--no-notify` keeps its exit note
out of your input when you wait for it anyway. Kill and remove helpers you
started once you have their results: `hc kill <t>; hc rm <t>`.

`run` times out after 180 seconds by default (`--timeout S`): it prints `[hc] still running as t3`
and exits 124, but the program keeps running. Wait/read its returned address; don't launch a duplicate.
`hc attach <t>` lets a person interact directly; Ctrl+\ detaches. `hc put <t> <file>` sends a file
beside a terminal and prints its destination.
A direct link with chunk support times out per piece; on a multi-hop route, a core sending the
whole file to a relay applies its machine timeout to that call. `hc label <t> key=value` sets
labels; `key=` removes one. A request that leaves labels unchanged emits no event.

## Request short terminal replies

For RPC clients, `hello.features` advertises `terminal_get_fields` and `terminal_label_return_record`
separately. Use each option only if the connected core advertises it.

- `terminal.get {"terminal":"t7","fields":["address","pid","state"]}` returns
  only the requested public fields present in the record. An empty list
  returns `{}`; an unknown field fails with `invalid_params`.
- `terminal.label {"terminal":"t7","labels":{"project":"demo"},"return_record":false}`
  returns `{"address":"t7","changed":true}`. An identical write returns
  `changed:false`. Labels are saved and events are delivered as usual.

Omit either option for the full terminal record. Use a qualified address such as `workstation/t7`
to route either request. The connected core's features do not describe the destination: an older
destination ignores the new option and returns a full record, which clients must also accept.

When polling terminal state, omit `labels` if you already have them from a reply or event.
Selecting `labels` still returns the entire map; `herdr.composer.state` alone can be about 25 KB.

## Measure RPC activity

`server.stats` reads or controls the local core's in-memory RPC counters. To
capture one minute on a running core:

```sh
printf '%s\n' '{"jsonrpc":"2.0","id":1,"method":"server.stats","params":{"enable":true,"reset":true}}' | hc connect
sleep 60
printf '%s\n' '{"jsonrpc":"2.0","id":2,"method":"server.stats","params":{"enable":false}}' | hc connect
```

Omit both params to read without changing the window. Disabling freezes the
counts; enabling after that starts an empty window. `reset: true` clears the
counts without changing whether counting is enabled. Counting is normally off
at startup; `HC_RPC_STATS=1` opts in for that launch. Counts do not survive a
restart. Changing the counting window does not restart the core or its terminals.

Each method reports calls, JSON request and reply bytes (without framing), and
`total_handling_ns` and `max_handling_ns` (wall-clock, not CPU time). A long `terminal.wait`
can dominate the total; `events.subscribe` counts setup and the initial snapshot, not the
subscription's lifetime. Pending calls appear after they finish.

The `methods` section excludes `server.stats`, malformed messages without a
method, outgoing event notifications, and stream traffic. Unknown method
names share one group. Incoming RPC notifications contribute zero reply bytes.

Documents are grouped by the first component of their name (`ho.inbox` is
`ho`), or of the filter for `doc.list`. An absent prefix and overflow beyond
128 prefixes per method share the null prefix. Each group reports up to ten
callers by call count. Caller identity is the local socket PID (`pid:123`),
an established remote route (`route:workstation`), or `unknown`. A group
ranks the first 256 distinct caller identities it sees in the window. Calls
from everyone outside the top ten, including untracked identities, still
contribute to the method totals and `other_calls`.

When the core also returns `traffic`, `events` counts notifications per
type and subscriber, including `heartbeat` and `missed`. Bytes are JSON
without the newline. Notifications usually count when queued, even if a
slow subscriber later loses that backlog; plain heartbeats and recovery
snapshots generated by the writer count when written. The first 64 event
types and the first 256 socket identities per type get individual rows.
`terminal_output` counts DATA frames handed to the socket writer per terminal
address, up to 1024 addresses. Bytes exclude frame headers. First paint,
repaints and each viewer's copy count separately. Overflow keys share a null
row. Both sections use the same opt-in and reset window.

These counters are not a CPU profile: they omit holder CPU, PTY parsing, timers, and writer
thread CPU. Headless output not sent to a viewer does not show up in the traffic report.

## Other machines and files

Your harness's own file tools touch only the machine you run on. Use hc for
remote files and commands. On Linux with systemd, hc tries to enable lingering.
If denied and logind has a finite stop delay, machine add warns and machine ls
marks `! stops at logout`: programs end when the account's last login closes.
An infinite or unreadable delay reports unknown. Run the suggested
`sudo loginctl enable-linger -- <user>` on
that machine once; the warning clears after the next background check and status
refresh. The core checks at startup, after its own enable attempt, and about
every minute. Until the first check finishes, the result is unknown.
JSON carries `keeps_running_after_logout` (true, false, or null when unknown /
not applicable) and `logout_linger_user`, also in hello and server.status.

`hc machine ls` lists configured machines; see
`hc machine --help` to configure SSH or `--via <cmd>` connections.
Without `--name`, SSH machines use the first host label (IPs stay whole),
shortened to 32 characters with `-2`, `-3`, etc. added if the name is taken
or looks like a terminal id (`t14` becomes `t14-2`).
On Windows, `--via` is a program and its arguments (CommandLineToArgvW split,
no shell), with the remote line appended as one argument, no console window;
Unix stays an sh line. For WSL: `hc machine add --via 'wsl.exe -d Ubuntu -e sh -c' --name wsl`.

A machine whose SSH login fails shows `needs_login` and retries slowly (up to every 10 minutes);
`hc machine login <name>` in a terminal reconnects now.

`hc server status` never starts a core. If elevated Windows SSH startup
would block the same user's desktop session, open Herdr on that Windows
machine or run `hc server start` in a normal desktop terminal, then reconnect.
Headless Windows machines can still start their core over SSH.
New Windows terminals refresh user/system environment settings, including PATH.

```sh
hc run --on vps --cwd /srv/app cargo test    # returns vps/t3; use that full address
hc run --bg --on vps --cwd /srv/app cargo build
hc exec --on vps --cwd /srv/app git diff    # short command, exact output, no terminal
hc file read --on vps /srv/app/src/x.rs --offset 200 --limit 100
hc file edit --on vps /srv/app/src/x.rs --old 'exact text' --new 'replacement'
hc file write --on vps /srv/app/src/y.rs < content.txt
```

`exec` ends the command and everything it started after 60 s by default (`--timeout S`, at most
600); use `run` for anything longer. `exec -i` feeds piped input to the command. A program that
must keep running with output and input flowing (an app talking to a helper) uses the API's
`machine.exec_stream` on a framed connection instead; `schema/README.md` describes it. File writes
replace the whole file and create parent folders. Edits require the old text exactly once;
`edit_failed` means add enough context to make it unique. Repeat `--old` and `--new` pairs for
multiple changes; all succeed or none do. No remote shell text rewriting needed: only the edit travels.
Remote paths start at that machine's home unless you set `--cwd`; local
paths start at your current folder. Prefer explicit paths for remote work.

## Observe a process instance

`hc process <terminal> --pid <pid>` registers a live process on that terminal's machine and
returns an opaque `token`. Save it before the process reports its identity.
`hc process <terminal> --pid <pid> --token <token>` checks if that same process is in front;
`in_front: null` means observation is unavailable. Tokens belong to one terminal and process
instance; they expire when the process or terminal ends, or its holder restarts. An older holder
cannot observe them.

## Status, recovery, and cleanup

- State is `live` or `finished`. Status comes from the program's OSC 7501
  reports: `idle`, `working`, `done`, `blocked`, `error`; plain programs
  report none. Do not guess status from screen text.
  On Unix, status clears when the root interactive shell returns to the foreground.
  Direct programs and shell command/script wrappers keep status while their tools run.
  Returning to a nested shell is not detected; a shell's own status and a backgrounded
  agent's status clear. Windows and Unix PowerShell do not clear on shell return yet.
- `blocked` means a person is needed (permission or a question): read the
  screen and ask your user. `send` refuses unless `--force`; don't use it to
  bypass a permission decision. `error`: read why, then send or kill.
- A command or app starting a stopped core uses the platform's default
  environment for new terminals, kept shells and exec. On Linux and macOS,
  the core captures exports from the non-interactive login shell in HOME,
  including `.zprofile` on macOS. Starts through systemd or launchd also keep
  settings from the user service manager, with login exports taking precedence.
  Login PATH comes first, then any extra directories from the caller's PATH.
  Profiles have five seconds and a combined 1 MiB output limit. The core ends remaining profile jobs after
  capture. A failed or blocked profile uses platform defaults plus the caller's
  extra PATH directories. Nushell login capture also falls back to these defaults.
  The core logs the shell and failure reason in `core.log`. On Windows, the core starts from the user and system
  environment. Reconnecting to a running core keeps its environment.
  After a crash with no restart handoff, the replacement uses the same default start rules.
- `hc run` without a command starts this machine's own shell. On macOS,
  this is a login shell so it loads the login environment; explicit commands
  are unchanged. Recovery shells use the same rule.
- `shell = ["nu"]` in `~/.config/herdr-core/config.toml` (Windows:
  `%APPDATA%\herdr-core\config.toml`) overrides the shell for new terminals
  and recovery. Each list item is one argument. Changes apply on the next
  launch; running programs stay running. A missing executable reports
  `spawn_failed`; recovery retries and logs launch errors in `holder.log`.
- Programs get the login session's environment with the core's terminal identity:
  TERM=xterm-256color, COLORTERM=truecolor and TERM_PROGRAM=ghostty.
  TERM_PROGRAM_VERSION and XTVERSION report the bundled Ghostty version.
  The caller's identity is not forwarded. Explicit API `env` overrides still
  apply, including for kept replacement shells.
  A local `DISPLAY` or `WAYLAND_DISPLAY` is left out only when its socket is missing
  or refuses connections. Host displays (including SSH forwarding) stay as they are;
  a missing `XAUTHORITY` file does not remove a display.
- `hc keep <t>` (or `run --keep`) brings back a lost terminal in place.
  Without a recovery record it uses the program's OSC 7577 resume
  command, or starts a shell. Resume requires an unelevated core and private
  state directory; on Windows it requires PowerShell, state under the user
  profile, and uses the resolved program path as argv[0]. A Windows program
  started at the root comes back inside PowerShell from its second resume on.
  `hc keep <t> --off` disables recovery. Death by signal without an exit code
  is loss; SIGHUP/SIGTERM preserve OSC 7577 when the holder is healthy, and
  other signals clear it. Recovery follows a grace delay, including after host
  shutdown (macOS preserves kept programs on shutdown warnings even if they
  catch the signal and exit with a code; systemd stops core before holders).
  Ordinary exits and explicit kills are final. `restore_screen = true` in
  `~/.config/herdr-core/config.toml` (Windows: `%APPDATA%\herdr-core\config.toml`)
  restores the saved screen above the replacement, in Windows scrollback.
  It defaults to false and applies at next recovery. Reads may match restored
  text. The screen is consumed once and starts blank if nothing was saved.
  Reattach and retry pending input after `restarted`. Resume reports sent while
  the core is down for over a minute are missed until the program reports again.
- `hc keep <t> -- <argv>` sets an opaque recovery record (API: `terminal.keep` `recovery` `{command, folder, env}`,
  launch variables only, never secrets; `expect_revision` is compare-and-set, else `conflict`). After every loss,
  Core crash or cold start included, the core runs it again, never a shell instead; starting it does not consume it.
  `--no-recover`, `--off`, kill, or the program's own exit after `stable_after` (30 s) forgets it. A launch that
  fails or dies early retries on backoff 1.5 s to 60 s, no limit: see `recovery.error` and the `recovery.failed`
  event; `recovery.state` is `failed` after 10 in a row. A program sets its own:
  `hc keep "$HC_TERMINAL_ID" -- claude --resume <id>`.
- Idle, done, or unreported kept terminals with recovery, no live child and no hold sleep after 900 seconds of inactivity.
  `hc sleep <t>` freezes the screen and refuses input; `hc wake <t>` or `hc send` wakes it. Reattach after `woke`.
  `wake_attempt_id` identifies the current or last failed attempt (`waking`, `woke`, `wake_failed`) and clears on success.
  Sleep and failed attempt IDs survive restarts. A live or waking child gives `not_eligible` with `reason: "live_child"`,
  `blocker_count`, and `blocker: {terminal, name, program}` (RPC `error.data` or CLI `error` with `--json`; absent on older cores).
  The blocker is the first local child by number, or first mirror by address. Its address is as seen by the caller.
  Name and program can be null; program is the foreground executable basename or the basename of `argv[0]`, without arguments.
- `hc restart <t>` runs a kept terminal's recovery command in place, even
  while busy or held. It clears the hold and interrupts active input without
  ending child terminals. An asleep terminal wakes normally; on launch failure
  it stays asleep with `wake_error`. Check `restartable`; older cores omit it.
- The API `server.sleep_settings` reads `sleep_after` in seconds; pass
  `sleep_after` to change the machine default (0 disables automatic sleep),
  and optional `on` for another machine. `terminal.sleep_options` sets a
  terminal's `sleep_after` override (0 means never) and `hold` for pending
  work. Omit a field to leave it unchanged, or set it to null to reset it.
  Both survive restart. `terminal.get` and `terminal.list` show the effective
  timeout and its source; list counts `asleep` and `waking` separately.
- Once work is accepted: `hc kill <t>`, then `hc rm <t>`. Only clean up
  terminals you started; `hc ls` includes your user's other live work.
- `hc update` also restarts an older running core when the installed binary
  is already current. JSON reports `restarted: true`; terminals keep running.
  Managed installs must be updated with their package manager instead, and
  one in a folder you can't write (Unix) the way it was installed.
  The personal fork downloads Windows x86_64 builds from its own GitHub Releases.
  It does not publish Linux or macOS builds. Its versions include the fork build
  number.
- On macOS, privacy requests from terminal programs belong to Herdr Core,
  not Herdr.app. Existing Herdr.app grants do not transfer to the core.
- macOS installs keep the newest bundle at the fixed physical path
  `~/.local/share/herdr-core/active/Herdr Core.app`, selected by a `current`
  symlink, with `hc` and `herdr-core` links in
  `~/.local/bin` (`HC_INSTALL_DIR` overrides the links'
  folder). Updates keep running terminals. A bundled install's `update --from`
  needs a complete signed `.app` (or its `Contents/MacOS/herdr-core`), not a bare
  executable. Terminals created before this bundle
  upgrade may still have broken macOS privacy access: recreate those terminals;
  restarting only the core cannot repair their old holders. After an old updater
  copies only the binary, run `hc update` to finish installing the bundle, even
  if the version is already current. The app completes this during its update.
  Startup never downloads updates. Previous bundles stay on disk while their
  cores or holders run; later installs reclaim unused previous bundles.
  Per-user installs use the bundle. Root/system destinations keep the independently
  signed standalone executable and their existing macOS privacy behavior.
  Machine installs also preserve bundles. A standalone sender cannot replace a
  bundled remote core: run `hc update` there instead. Root remotes receive the
  standalone release.
- On macOS, desktop starts use a one-shot launchd job so quitting the launching
  app doesn't end terminals. Startup explicitly requests that job once, including
  during login when automatic launches may be deferred. SSH starts stay direct.
  If launchd fails, startup falls back to a direct child and logs the reason in
  `core.log`; that core may end with its launching app. A start timeout records
  the job label, failed phase and available spawn state before cleanup.
- On macOS, reopening Herdr after logout/login refreshes an older GUI core's
  login context while keeping surviving terminals. New terminals use the new
  login; existing programs retain their original OS context. An explicit
  `hc server restart` from a healthy login also retires holders from another
  login without ending their programs. Viewing a healthy SSH core does not
  replace it, and lock/unlock does not rotate holders. Cores installed before
  this session metadata need an update or explicit restart once.
- Updates and `hc server restart` keep the environment the core started with.
  Run `hc server restart --fresh` from a terminal outside Herdr to use that shell's
  environment for new terminals without ending running programs. Existing
  programs keep their environment; kept terminals use the fresh one after
  recovery. An explicit `hc server start` also takes the calling shell's
  environment when the core is stopped. Agents should let a normal command
  wake the core. An explicit start from a tool shell adopts that shell's exports.
  On Windows, restart of a stopped core uses the implicit elevated-SSH check.
  SSH restart/update needs an unelevated desktop core and its interactive session;
  refusal leaves it running but may have swapped the update binary. After a
  dropped connection, check the core before retrying. Per-terminal API `env`
  overrides and Linux session or Windows registry refreshes still apply. macOS
  replaces a dead SSH agent socket with the launcher's. SIGTERM hands over
  terminals and screens without saving the environment; failed saves never block
  a restart. The handoff expires after three minutes and cannot cross a Linux/macOS
  boot; Windows checks age, so a fast reboot can reuse it once. Session paths
  (HOME, XDG, HC_SESSION, HC_SOCKET) and service bookkeeping stay with the launcher.
  On macOS, SSH versus launchd follows the launcher, not the saved environment.
  An update starting implicitly without a saved environment uses platform defaults.
- On Unix, exit, `hc kill`, pane close and server stop do not sweep detached
  processes. They hang up the terminal and end its own program and foreground
  job; deliberately detached programs can survive (background server ports may
  stay busy). Child terminals still end with their parent unless
  `--outlive-parent`. Unexpected holder loss still sweeps inherited cleanup
  tokens, including detached programs; Windows keeps job-object cleanup.
  Terminals kept alive through an update retain their old holder's behavior
  until recreated.
- For Windows test isolation, set `HC_NO_REGISTRY_ENV=1` on the Core to skip
  registry refresh for new programs. Any non-empty value except `0` enables it.
  An implicit start keeps the switch but still rebuilds the Core's own startup
  environment; use an explicit start to preserve exact scratch paths. The switch
  has no effect on Linux or macOS.
- Never `hc server stop` or restart the user's core unless asked: it affects every
  terminal. Tests need their own `HC_SESSION` and scratch XDG paths.
- State moved off its default location (`XDG_STATE_HOME`; on Windows also
  `LOCALAPPDATA` or `USERPROFILE`) with no `HC_SESSION`/`HC_SOCKET` would share
  the user's default endpoint. Implicit commands never start a core there: they
  fail with `usage` (exit 2) naming `HC_SESSION`, even if `core.json` exists.
  Without `core.json` they also refuse to connect. An explicit `hc server start`
  and named sessions are unchanged. On the state's own endpoint, a core with
  another identity than the state's `core.json` gets an `unavailable` error
  (exit 5), not silent use. An explicit `HC_SOCKET` selects an endpoint directly
  and is exempt from the identity check.
  If Windows cannot determine the account's default state location, it refuses
  an implicit start and any connection without a saved identity rather than
  assume the default endpoint is safe. Give scratch profiles their own `HC_SESSION`.
- Set `HC_NO_AUTOSTART=1` in a fixture's environment to make client commands,
  including `connect` and `events`, connect only to an existing core. The switch
  is inherited by subprocesses; any non-empty value except `0` enables it.
  A missing or refused endpoint returns `no_server` (exit 12), without creating
  state or starting a core. Explicit `server start` and `server restart` ignore
  this switch. Existing connections end normally when the core disconnects.
- Errors are `{error: {kind, message, hint}}` on stderr. Exit codes include
  3 not_found, 7 needs_target, 9 blocked, 10 status_mismatch, 11 finished, 12 no_server.
- Codex must run with `--no-daemon` (including templates), or its commands
  execute outside hc.
