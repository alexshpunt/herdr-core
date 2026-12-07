// The agent tree of the App test, built the way the user builds it: a conductor Pi in the App starts its managers with the
// `subagent` tool, and each manager starts its executors. The scripted provider makes the calls; the App, the Herdr Pi
// integration and pi-agent-herdr do everything else. GUI v2 panes are switched by the App's own `pane.view` command.
import { mkdirSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { pathToFileURL } from 'node:url';
import { LAYOUT } from '../../lib/fleet.mjs';
import { snapshot } from '../../lib/inspect.mjs';
import { app, appDo, hc, sleep } from './stand.mjs';

const encode = calls => `@@CALL:${Buffer.from(JSON.stringify(calls)).toString('base64url')}@@`;

/** The workflow profile every agent starts with: the fake model, no thinking, no fallback. Resolves with its id. */
export function prepareProfile(w) {
  const id = 'crash-test';
  const profile = { model: 'fake/fake-1', fallbackModel: null, thinking: 'off' };
  const got = appDo(w, 'workflow.get');
  const exists = (got.profiles ?? []).some(p => p.id === id);
  const done = exists
    ? appDo(w, 'workflow.set', { profile: id, ...profile })
    : appDo(w, 'workflow.add', { id, name: 'Crash test', description: 'Every agent of the crash test tree', ...profile });
  return { id, profiles: done.profiles ?? got.profiles ?? [] };
}

/** What the conductor is told to do: start its two managers, each of which starts its executors. */
export function conductorTask(w, profile) {
  const folder = name => join(w.proj, name);
  const start = (spec, task) => ({ name: 'subagent', arguments: { name: spec.name, profile, folder: folder(spec.name), task, requestId: `${w.id}-${spec.name}` } });
  const managers = LAYOUT.filter(spec => spec.parent === 'cond').map(manager => {
    const executors = LAYOUT.filter(spec => spec.parent === manager.name);
    // A task must not start with `@`: Pi would read it as a file argument.
    return start(manager, `Start your executors. ${encode(executors.map(executor => start(executor, `Report done as ${executor.name}.`)))} You manage ${executors.map(e => e.name).join(' and ')}.`);
  });
  return `Start your managers. ${encode(managers)} You conduct ${managers.length} managers.`;
}

/** Starts the conductor in the App (a space of its own) and waits until the whole tree runs and has stopped working. */
export async function buildTree(w, profile, { timeoutMs = 240_000 } = {}) {
  for (const spec of LAYOUT) mkdirSync(join(w.proj, spec.name), { recursive: true });
  const cond = LAYOUT[0];
  appDo(w, 'space.new', { name: cond.name, tab: cond.name, folder: join(w.proj, cond.name), argv: ['pi'], task: conductorTask(w, profile), focus: false });
  const begin = Date.now();
  let last = [];
  while (Date.now() - begin < timeoutMs) {
    const rows = await Promise.all(LAYOUT.map(spec => snapshot(w, spec.name)));
    last = rows;
    const ready = rows.every(row => !row.error && row.kind === 'pi' && row.recover?.length && (row.status === 'idle' || row.status === 'done'));
    if (ready) { await sleep(3000); return rows; }
    await sleep(1500);
  }
  throw new Error(`the tree did not come up within ${timeoutMs / 1000}s: ${last.map(row => `${row.name}=${row.error ?? `${row.kind}/${row.status}`}`).join(' ')}`);
}

/** Switches the pane of a terminal to GUI v2 (the user's own gesture) and waits for the broker and its labels. */
export async function switchToGuiV2(w, name, { timeoutMs = 45_000 } = {}) {
  const row = await snapshot(w, name);
  // A pane that is not on screen does not render, so GUI v2 cannot start in it: show its space first, as the user would.
  const space = placement(w)[row.address]?.space;
  if (space) appDo(w, 'space.select', { id: space }, { allowFail: true });
  await sleep(1000);
  try {
    appDo(w, 'pane.view', { terminal: appAddress(w, row.address), view: 'gui-v2' });
  } catch (error) {
    // Say why: what the App and the Core know about this Pi.
    const seen = inspect(w, row.address);
    const labels = row.labels ?? {};
    let pi = {};
    try { pi = JSON.parse(labels['herdr.pi'] ?? '{}'); } catch { /* not JSON */ }
    let cmdline = '';
    try { cmdline = readFileSync(`/proc/${pi.pid}/cmdline`, 'utf8').split('\0').join(' '); } catch { /* gone */ }
    console.log(`  GUI v2 refused for ${name}: Pi pid ${pi.pid} cmdline [${cmdline}] argv ${JSON.stringify(row.argv)} rpcRefusal ${JSON.stringify(pi.rpcRefusal)} rpcCapable ${pi.rpcCapable}`);
    const keys = Object.fromEntries(Object.entries(labels).filter(([key]) => /^herdr\.(view|rpc|keep)/.test(key)));
    throw new Error(`${error.message}; Pi label ${JSON.stringify({ ...pi, models: undefined })}; other labels ${JSON.stringify(keys)}; Core pid ${row.pid}; keep ${row.keep}; App ${JSON.stringify(Object.fromEntries(Object.entries(seen).filter(([key]) => !/timeline|screen|history/.test(key)))).slice(0, 600)}`);
  }
  const begin = Date.now();
  while (Date.now() - begin < timeoutMs) {
    const now = await snapshot(w, row.address, name);
    if (now.kind === 'gui-v2-runtime' && now.gui?.live) return now;
    if (now.labels?.['herdr.rpc.error']) throw new Error(`GUI v2 failed for ${name}: ${now.labels['herdr.rpc.error']}`);
    await sleep(1000);
  }
  const last = await snapshot(w, row.address, name);
  // The App sends `pane-rpc` to the Pi and shows a refusal only as a toast: ask the Pi the same thing and report its answer.
  let piAnswer = '';
  try {
    const label = JSON.parse(last.labels?.['herdr.pi'] ?? '{}');
    const reply = await hc(w, ['exec', '-i', '--timeout', '25', '--', label.node, label.request, row.address, String(label.pid), label.session ?? '', label.hc],
      { input: JSON.stringify({ action: 'pane-rpc' }), allowFail: true, timeout: 40_000 });
    piAnswer = typeof reply === 'string' ? reply : JSON.stringify(reply);
  } catch (error) { piAnswer = `request failed: ${error.message}`; }
  const wanted = Object.fromEntries(Object.entries(last.labels ?? {}).filter(([key]) => /^herdr\.(view|rpc|keep|stereo)/.test(key)));
  let pi = {};
  try { pi = JSON.parse(last.labels?.['herdr.pi'] ?? '{}'); } catch { /* not JSON */ }
  throw new Error(`${name} did not reach GUI v2 within ${timeoutMs / 1000}s: kind ${last.kind}, argv ${JSON.stringify(last.argv)}, gui ${JSON.stringify(last.gui)}, labels ${JSON.stringify(wanted)}, Pi label pid ${pi.pid} session ${pi.session} rpcRefusal ${pi.rpcRefusal}, Core pid ${last.pid}, status ${last.status}; the Pi's answer to pane-rpc: ${piAnswer.slice(0, 700)}`);
}

/** The exact App address (`<machine>/<terminal>`) of a Core terminal id. */
export function appAddress(w, terminal) {
  if (terminal.includes('/')) return terminal;
  // The machine part is the App's own name for the Core's machine (in WSL mode `wsl`); ask `agent.list` instead of guessing.
  const find = () => (appDo(w, 'agent.list', {}, { allowFail: true }).agents ?? []).find(agent => String(agent.terminal).split('/').at(-1) === terminal)?.terminal;
  w.appAddresses ??= {};
  w.appAddresses[terminal] ??= find();
  return w.appAddresses[terminal] ?? terminal;
}

/** Where each agent sits in the App: space id, tab id and the tab's name, by Core terminal id (from `agent.list`). */
export function placement(w) {
  const found = {};
  const listed = appDo(w, 'agent.list', {}, { allowFail: true });
  for (const agent of listed.agents ?? []) {
    found[String(agent.terminal).split('/').at(-1)] = { space: agent.space, tab: agent.tab, name: agent.name, state: agent.state, status: agent.status };
  }
  return found;
}

/** The App's view of an agent (pid and session of the Pi it talks to). */
export function inspect(w, terminal) {
  return appDo(w, 'agent.inspect', { terminal: appAddress(w, terminal), lines: 0, screen: false }, { allowFail: true });
}

/** A message to an agent the way a user or a parent sends it: through the App, to the Pi's own socket. */
export function sendMessage(w, terminal, message) {
  const seen = inspect(w, terminal);
  if (seen.error) return { ok: false, reason: `inspect: ${seen.error}` };
  const reply = appDo(w, 'agent.send', { terminal: appAddress(w, terminal), pid: seen.pid, session: seen.session, message }, { allowFail: true });
  return reply.error ? { ok: false, reason: reply.error } : { ok: true, reply };
}

/**
 * One stop of a child: a message makes it work and stop, and its parent must hear of it (the parent's model gets the stop
 * notice). Resolves when the provider has seen a notice about the child that is newer than the message.
 */
export async function stopReaches(w, provider, child, label, { timeoutMs = 60_000 } = {}) {
  const since = Date.now();
  const sent = sendMessage(w, child.address, `PING-${label}-${child.name} please answer briefly`);
  if (!sent.ok) return { ok: false, reason: `message not delivered: ${sent.reason}` };
  // The stop notice is a message from the child: `<hc from="<address> <name>">… Sub-agent in herdr:<address> stopped …</hc>`. A notice about
  // the child's parent that merely lists the child among its pending helpers must not count.
  const pattern = new RegExp(`^<hc from="(?:[\\w.-]+/)?${child.address} `);
  const begin = Date.now();
  while (Date.now() - begin < timeoutMs) {
    const request = provider.requests.find(item => item.at > since && pattern.test(item.users?.at(-1) ?? '') && /stopped|exited/.test(item.users.at(-1)));
    if (request) return { ok: true, ms: request.at - since, notice: request.users.at(-1).slice(0, 160) };
    await sleep(500);
  }
  return { ok: false, reason: 'no stop notice reached the parent within the wait' };
}

/**
 * Diagnosis of a child whose stop notice does not arrive: a slow turn (the fake provider holds the answer) makes the child's
 * status visible for a while; the timeline shows what the App sees of it and whether the parent hears of the stop.
 */
export async function probeStop(w, provider, child, { holdMs = 8000, timeoutMs = 40_000 } = {}) {
  const since = Date.now();
  const sent = sendMessage(w, child.address, `SLOWONCE:${holdMs}:probe-${w.id}-${child.name} slow probe`);
  const pattern = new RegExp(`^<hc from="(?:[\\w.-]+/)?${child.address} `);
  const statuses = [];
  let notice;
  while (Date.now() - since < timeoutMs && !notice) {
    const seen = inspect(w, child.address);
    const key = `${seen.status ?? seen.error ?? '?'}`;
    if (statuses.at(-1)?.status !== key) statuses.push({ t: +((Date.now() - since) / 1000).toFixed(1), status: key });
    notice = provider.requests.find(item => item.at > since && pattern.test(item.users?.at(-1) ?? '') && /stopped|exited/.test(item.users.at(-1)));
    await sleep(1000);
  }
  return { sent: sent.ok, reason: sent.reason, statuses, noticeAfterMs: notice ? notice.at - since : null };
}

/**
 * What the parent's follower reads about a child (diagnosis of LPT-2318): the Core's record of the terminal (`hc get`), the same
 * record through the App's ownership route, and the ownership read of herdr-orchestration with the identity the App's inspect
 * reports. Read-only.
 */
export async function ownershipProbe(w, child, caller) {
  const out = { terminal: child.address };
  const record = await hc(w, ['get', child.address, '--json'], { allowFail: true });
  const pick = value => (value && typeof value === 'object'
    ? { state: value.state, pid: value.pid, foreground: value.foreground, 'herdr.pi': value.labels?.['herdr.pi'], 'herdr.view': value.labels?.['herdr.view'], 'herdr.rpc': value.labels?.['herdr.rpc'] }
    : value);
  out.hcGet = pick(record);
  out.inspect = (({ pid, session, status, state, identityCurrent }) => ({ pid, session, status, state, identityCurrent }))(inspect(w, child.address));
  const call = (method, params) => {
    const reply = app(w, ['do', 'agent.ownership.rpc', JSON.stringify({ method, params })], { allowFail: true });
    if (reply?.failure) throw Object.assign(new Error(reply.failure.message), { code: reply.failure.kind });
    if (reply?.error) throw new Error(reply.error);
    return reply?.value;
  };
  try { out.appTerminalGet = pick(call('terminal.get', { terminal: child.address })); } catch (error) { out.appTerminalGet = { error: String(error.message), code: error.code }; }
  try {
    const module = await import(pathToFileURL(join(w.agent, 'extensions', 'herdr-orchestration', 'ownership.mjs')).href);
    const expected = { pid: out.inspect.pid, session: out.inspect.session };
    out.ownershipRead = await module.ownership({ call: async (method, params) => call(method, params) }, { action: 'read', terminal: child.address, expected, caller });
  } catch (error) { out.ownershipRead = { error: String(error.message), code: error.code }; }
  return out;
}

export { hc };
