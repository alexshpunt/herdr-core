// The fleet of one case: kept Pi terminals nested as parents and children, like Herdr subagents.
import { mkdirSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { hc as sandboxHc, rpc, launcherEnvironment } from './sandbox.mjs';
import { snapshot } from './inspect.mjs';

/** `hc` of the harness's own sandbox, or of another stand (the App tree test sets `w.hcCall`). */
const hc = (w, ...rest) => (w.hcCall ?? sandboxHc)(w, ...rest);
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));
export { sleep };

/** conductor -> manager A (TUI) -> executors 1 (TUI) and 2 (GUI v2); conductor -> manager B (GUI v2) -> executor 3 (TUI). */
export const depthOf = spec => (spec.parent === null ? 0 : spec.parent === 'cond' ? 1 : 2);
export const LAYOUT = [
  { name: 'cond', mode: 'tui', parent: null, space: 'spc-main', tab: 'tab-conductor' },
  { name: 'mgra', mode: 'tui', parent: 'cond', space: 'spc-a', tab: 'tab-manager-a' },
  { name: 'exe1', mode: 'tui', parent: 'mgra', space: 'spc-a', tab: 'tab-exec-1' },
  { name: 'exe2', mode: 'gui', parent: 'mgra', space: 'spc-a', tab: 'tab-exec-2' },
  { name: 'mgrb', mode: 'gui', parent: 'cond', space: 'spc-b', tab: 'tab-manager-b' },
  { name: 'exe3', mode: 'tui', parent: 'mgrb', space: 'spc-b', tab: 'tab-exec-3' },
];

/** The flags a Herdr launch gives an agent (they are part of what a recovery command must keep). */
function herdrFlags(spec) {
  return ['--herdr-workflow-model', 'fake/fake-1', '--herdr-workflow-thinking', 'off', '--herdr-depth', String(depthOf(spec))];
}

function runArgs(w, spec, program) {
  return ['run', '--bg', '--keep', '--name', spec.name, '--cwd', join(w.projects, spec.name),
    '--label', `herdr.space=${spec.space}`, '--label', `herdr.tab=${spec.tab}`, '--label', `herdr.project=${spec.name}`,
    ...(spec.parent ? ['--parent', spec.parent] : ['--no-parent']), '--', ...program];
}

/** Starts every terminal. `guiLauncher(w, spec)` supplies the program of a GUI v2 terminal (undefined: it runs as TUI). */
export async function launchFleet(w, layout, { guiLauncher } = {}) {
  const started = {};
  for (const spec of layout) {
    mkdirSync(join(w.projects, spec.name), { recursive: true });
    const gui = spec.mode === 'gui' && guiLauncher ? guiLauncher(w, spec) : undefined;
    const program = gui?.program ?? [process.execPath, w.piCli, '--model', 'fake/fake-1', '--thinking', 'off', ...herdrFlags(spec)];
    if (w.launch === 'api') {
      // As the App launches: through the API, with the launcher's environment as `env` (kept as the terminal's restart_env).
      // A GUI v2 stand-in gets only what the App's environment has besides Pi's own variables: Pi's variables come from
      // the stand-in itself, as they come from a running Pi, so the Core's restart_env does not hold them.
      await rpc(w, 'terminal.run', {
        argv: program, cwd: join(w.projects, spec.name), name: spec.name, keep: true, env: gui?.env ?? launcherEnvironment(w),
        labels: { 'herdr.space': spec.space, 'herdr.tab': spec.tab, 'herdr.project': spec.name },
        ...(spec.parent ? { parent: spec.parent } : { no_parent: true }),
      });
    } else {
      await hc(w, runArgs(w, spec, program));
    }
    started[spec.name] = { at: Date.now(), asGui: Boolean(gui) };
  }
  return started;
}

/** Waits until a terminal has reported a status and carries a recovery command. Resolves with the time it took. */
export async function awaitArmed(w, name, { since, timeoutMs = 90_000, session = true } = {}) {
  const begin = since ?? Date.now();
  let last;
  while (Date.now() - begin < timeoutMs) {
    last = await snapshot(w, name);
    if (last.status && last.recover?.length && (!session || last.recoverSession)) return { ms: Date.now() - begin, snapshot: last };
    await sleep(500);
  }
  return { ms: null, snapshot: last };
}

/** Gives a terminal its first turn so Pi writes its session file. */
export async function firstTurn(w, name, text) {
  const before = (await snapshot(w, name)).turn ?? 0;
  await hc(w, ['send', name, text], { allowFail: true });
  for (let i = 0; i < 120; i++) {
    const now = await snapshot(w, name);
    if ((now.turn ?? 0) > before && (now.status === 'idle' || now.status === 'done')) return true;
    await sleep(500);
  }
  return false;
}

/**
 * Puts a terminal in the middle of a turn: the fake provider holds the answer to a `SLOWONCE` message for `ms`, the first time
 * it sees the marker. Resolves with the marker once the terminal works; the fault must come while it still does.
 */
export async function startMidTurn(w, name, provider, ms = 120_000, send = text => hc(w, ['send', name, text], { allowFail: true }), suffix = '') {
  const marker = `mid-${w.id}-${name}${suffix}`;
  const known = provider.requests.length;
  await send(`SLOWONCE:${ms}:${marker} please keep working on this`);
  for (let i = 0; i < 60; i++) {
    const now = await snapshot(w, name);
    if (now.status === 'working' && provider.requests.slice(known).some(request => request.users?.some(user => user.includes(marker)))) return { ok: true, marker, at: Date.now() };
    await sleep(500);
  }
  return { ok: false, marker, reason: 'the terminal did not start working' };
}

/** Whether a conversation that holds `marker` reached the provider again after `since` (the turn was continued). */
export function continuedSince(provider, marker, since) {
  return provider.requests.filter(request => request.at > since && request.users?.some(user => user.includes(marker))).length;
}

/** How many `<hc from=... child>` notes a parent's screen shows. */
async function screenText(w, name) {
  const screen = await hc(w, ['read', name], { allowFail: true });
  return typeof screen === 'string' ? screen : JSON.stringify(screen);
}

/** The variables that make `hc` speak as this terminal (what a Pi running in it has). */
function terminalIdentity(pid) {
  const wanted = ['HC_SCOPE', 'HC_TERMINAL_ID', 'HC_TERMINAL_SOCKET'];
  const entries = readFileSync(`/proc/${pid}/environ`, 'utf8').split('\0').map(line => [line.slice(0, line.indexOf('=')), line.slice(line.indexOf('=') + 1)]);
  return Object.fromEntries(entries.filter(([key]) => wanted.includes(key)));
}

/**
 * The child reports to its parent the way a Pi does: `hc send <parent>` with the child's own terminal identity.
 * Resolves with whether `<hc from="child">` text reached the parent's screen.
 */
export async function reportReaches(w, parent, child, label, timeoutMs = 45_000) {
  const c = await snapshot(w, child);
  if (!c.pid) return { ok: false, reason: 'child has no program' };
  const marker = `REPORT-${label}-${child}`;
  const sent = await hc(w, ['send', parent, marker], { allowFail: true, env: terminalIdentity(c.pid) });
  if (sent?.error) return { ok: false, reason: `send failed: ${sent.error}` };
  const begin = Date.now();
  while (Date.now() - begin < timeoutMs) {
    const text = await screenText(w, parent);
    if (text.includes(marker)) return { ok: true, ms: Date.now() - begin, tagged: new RegExp(`<hc from="${c.address}[^"]*">[^<]*${marker}`).test(text) };
    await sleep(1000);
  }
  return { ok: false, reason: 'message did not reach the parent within the wait' };
}

/** The child ends; its parent must be told (`<hc>tN name exited ...`). Destructive: run it last. */
export async function exitNoticeReaches(w, parent, child, timeoutMs = 45_000) {
  const c = await snapshot(w, child);
  await hc(w, ['kill', child], { allowFail: true });
  const begin = Date.now();
  const pattern = new RegExp(`<hc>${c.address}(\\s+\\S+)?\\s+exited`);
  while (Date.now() - begin < timeoutMs) {
    if (pattern.test(await screenText(w, parent))) return { ok: true, ms: Date.now() - begin };
    await sleep(1000);
  }
  return { ok: false, reason: 'no exit note within the wait' };
}

/** Last non-empty screen lines: the evidence of what the terminal shows. */
export async function screenTail(w, name, lines = 8) {
  const screen = await hc(w, ['read', name], { allowFail: true, timeout: 15_000 });
  const text = typeof screen === 'string' ? screen : JSON.stringify(screen);
  return text.split('\n').map(line => line.trimEnd()).filter(Boolean).slice(-lines);
}
