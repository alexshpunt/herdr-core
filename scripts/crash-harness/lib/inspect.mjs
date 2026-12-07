// What a terminal runs: the core's record joined with the real process behind it.
import { readFileSync, readdirSync, readlinkSync } from 'node:fs';
import { basename } from 'node:path';
import { hc } from './sandbox.mjs';

// `herdr.app.request` is the id of the App's launch request: the App publishes a new one when it reconnects to a new Core.
// `herdr.stereo.bridge` names the bridge socket of the running Stereo process and `herdr.seen` counts how often the App saw the
// terminal: both belong to the process or the observer, not to the terminal's place.
export const VOLATILE_LABELS = new Set(['herdr.pi', 'herdr.rpc', 'herdr.rpc.transition', 'herdr.rpc.error', 'herdr.view', 'herdr.app.request', 'herdr.stereo.bridge', 'herdr.seen']);

/** A label's value as far as it identifies the terminal: `herdr.app` carries an epoch that changes with every App start, its `app` id does not. */
function stable(key, value) {
  if (key !== 'herdr.app' || typeof value !== 'string') return value;
  try { return JSON.parse(value).app; } catch { return value; }
}
const SHELLS = new Set(['bash', 'sh', 'zsh', 'fish', 'dash', 'nu']);

function cmdline(pid) {
  try { return readFileSync(`/proc/${pid}/cmdline`, 'utf8').split('\0').filter(Boolean); } catch { return undefined; }
}
function cwdOf(pid) {
  try { return readlinkSync(`/proc/${pid}/cwd`); } catch { return undefined; }
}

/** Direct children of a process: the GUI v2 runtime's Pi RPC child hangs off it. */
function childrenOf(pid) {
  const found = [];
  for (const name of readdirSync('/proc')) {
    if (!/^\d+$/.test(name)) continue;
    try {
      const stat = readFileSync(`/proc/${name}/stat`, 'utf8');
      // The command name sits in parentheses and may contain spaces: the fields after the last ')' start with the state.
      const [, ppid] = stat.slice(stat.lastIndexOf(')') + 2).split(' ');
      if (Number(ppid) === pid) found.push(Number(name));
    } catch { /* gone */ }
  }
  return found;
}

/** What kind of program a command line is: pi (any cli.js / pi entry), shell, gui-stand-in or something else. */
export function classify(argv = []) {
  if (!argv.length) return 'none';
  if (argv.some(arg => basename(arg) === 'rpc-pane-runtime.ts')) return 'gui-v2-runtime';
  if (argv.some(arg => /\/(pi-coding-agent\/dist\/bundle\/cli\.js|bin\/pi)$/.test(arg) || basename(arg) === 'pi')) return 'pi';
  if (argv.some(arg => basename(arg) === 'gui-v2-pane.mjs')) return 'gui-v2-stand-in';
  if (SHELLS.has(basename(argv[0]).replace(/^-/, ''))) return 'shell';
  return 'other';
}

function option(argv, name) {
  const at = argv.indexOf(name);
  return at >= 0 ? argv[at + 1] : undefined;
}

/**
 * What a GUI v2 pane shows: the runtime process, its Pi RPC child (and the session that child has open) and the labels
 * the App reads (`herdr.view`, `herdr.rpc`). `planSession` is the session the recovery plan names; null when the plan is gone.
 */
function guiDetails(t, argv) {
  let route = null;
  try { route = JSON.parse(t.labels?.['herdr.rpc'] ?? 'null'); } catch { /* not a route */ }
  let piLabel = null;
  try { piLabel = JSON.parse(t.labels?.['herdr.pi'] ?? 'null'); } catch { /* not Pi's report */ }
  // Pi renames its process, so the child is found by the pid the route names, not by its command line.
  const rpcPid = route && childrenOf(t.pid).includes(route.pid) ? route.pid : null;
  let planSession = null;
  let sessionId = null;
  const recover = t.recover ?? [];
  if (recover[2] === 'recover') {
    try {
      planSession = JSON.parse(readFileSync(recover[3], 'utf8')).sessionFile ?? null;
      sessionId = JSON.parse(readFileSync(planSession, 'utf8').split('\n')[0]).id ?? null;
    } catch { /* a plan or session that is gone or broken */ }
  }
  // Live: the broker has a Pi RPC child, the route and Pi's own report name that child and the plan's session, and the view is GUI v2.
  const live = Boolean(rpcPid && route.owner === t.pid && t.labels?.['herdr.view'] === 'gui-v2' && sessionId
    && route.session === sessionId && piLabel?.pid === rpcPid && piLabel.session === sessionId);
  return { action: argv[2], rpcPid, session: planSession ?? undefined, planSession, live,
    restored: /Restored launch settings: ([^.]*)\./.exec(t.labels?.['herdr.rpc.error'] ?? '')?.[1]?.split(', ') ?? [] };
}

/** One terminal as it is now. Never throws: a terminal that cannot be read reports `error`. */
export async function snapshot(w, ref, name = ref) {
  // `w.hcCall` lets another stand (the App tree test) run `hc` its own way.
  const t = await (w.hcCall ?? hc)(w, ['get', ref, '--json'], { allowFail: true, timeout: 15_000 });
  if (t.error) return { name, error: t.error };
  const argv = (t.pid && cmdline(t.pid)) || t.argv || [];
  const foreground = t.foreground?.argv ?? [];
  const kind = classify(argv) !== 'shell' ? classify(argv) : classify(foreground) === 'pi' ? 'pi-in-shell' : 'shell';
  const piArgv = kind === 'pi' ? argv : kind === 'pi-in-shell' ? foreground : [];
  const gui = kind === 'gui-v2-runtime' ? guiDetails(t, argv) : undefined;
  return {
    name, recordName: t.name ?? null, address: t.address, state: t.state, reason: t.reason, pid: t.pid, kind, argv: argv.slice(0, 12),
    // The session a Pi runs on: its own --session, else the one its recovery command names (a fresh launch has none yet).
    session: gui ? gui.session : option(piArgv, '--session') ?? (kind === 'pi' || kind === 'pi-in-shell' ? option(t.recover ?? [], '--session') : undefined), gui, cwd: (t.pid && cwdOf(t.pid)) ?? t.cwd, recordCwd: t.cwd,
    status: t.status?.state ?? null, turn: t.turn, restartable: t.restartable, parent: t.parent, keep: t.keep,
    recover: t.recover ?? null, recovery: t.recovery ?? null, recoverSession: gui ? gui.planSession : option(t.recover ?? [], '--session'),
    labels: t.labels ?? {}, wakeError: t.wake_error ?? null, exitCode: t.exit_code ?? null,
  };
}

/** The verdict for one terminal against what it was before the fault. */
export function verdict(before, after) {
  if (after.error) return 'gone';
  if (after.state !== 'live') return 'gone';
  // `herdr.pi` is Pi's own report (pid, socket, token): it changes with every Pi process by design.
  // The route, view and notice labels describe the current process, not the terminal's place; they change by design.
  const sameLabels = Object.entries(before.labels).every(([key, value]) => VOLATILE_LABELS.has(key) || stable(key, after.labels[key]) === stable(key, value));
  const where = after.cwd === before.cwd && sameLabels && after.parent === before.parent;
  if (after.kind === 'gui-v2-runtime') {
    if (!after.gui?.live) return 'gui-v2-not-live';
    if (after.session !== before.session) return 'gui-v2-other-session';
    return where ? 'gui-v2-same-session' : 'gui-v2-moved';
  }
  if (after.kind === 'pi' || after.kind === 'pi-in-shell') {
    if (after.session !== before.session) return 'pi-other-session';
    return where ? 'pi-same-session' : 'pi-moved';
  }
  if (after.kind === 'shell') return 'bash';
  return `other:${after.kind}`;
}
