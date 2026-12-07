#!/usr/bin/env node
// App tree crash test (LPT-2251): a conductor → managers → executors tree in the real Herdr App, in TUI and GUI v2, loses its
// Core in four ways; every agent must come back on its own Pi session, folder, tab and space, continue an interrupted turn,
// and its next stop must reach its parent. See README.md. The model is the scripted fake provider: no real model is called.
import { copyFileSync, existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { randomBytes } from 'node:crypto';
import { startFakeProvider } from '../fake-openai.mjs';
import { LAYOUT, continuedSince, screenTail, startMidTurn } from '../lib/fleet.mjs';
import { snapshot, verdict } from '../lib/inspect.mjs';
import {
  app, appDo, closeApp, coreLog, createRuntime, hc, infrastructure, installStereoMod, killApp, killAll, marked, powerOffWsl, sleep, startApp,
  writeAppProfile, writeBoot, cleanEnvironment, screenshot, closePrivateDesktop,
} from './lib/stand.mjs';
import { buildTree, identityProbe, inspect, placement, prepareProfile, probeStop, sendMessage, stopReaches, switchToGuiV2 } from './lib/tree.mjs';
import { markdownReport } from './lib/report.mjs';

const CASES = ['core-kill', 'holder-kill', 'reboot', 'storm'];
const EXTRA = ['storm-core', 'reboot-twice'];

function parse(argv) {
  const o = { cases: CASES, distro: 'Ubuntu', stormRestarts: 5, stormUptime: 8, settle: 60, midTurn: ['exe1', 'exe2'], guiV2: ['exe2', 'exe3'] };
  for (let i = 0; i < argv.length; i++) {
    const [key, inline] = argv[i].split('=');
    const value = () => inline ?? argv[++i];
    switch (key) {
      case '--stand': o.stand = resolve(value()); break;
      case '--work': o.work = resolve(value()); break;
      case '--win-work': o.winWork = resolve(value()); break;
      case '--app-exe': o.appExe = resolve(value()); break;
      case '--distro': o.distro = value(); break;
      // Default: the App runs on a private Win32 desktop and needs no desktop lock. With this flag it opens on the visible desktop,
      // which needs the exclusive ZinPC desktop lock around the run.
      case '--visible-desktop': o.visible = true; break;
      case '--out': o.out = resolve(value()); break;
      case '--cases': { const v = value(); o.cases = v === 'all' ? [...CASES, ...EXTRA] : v.split(','); break; }
      case '--storm-restarts': o.stormRestarts = Number(value()); break;
      case '--storm-uptime': o.stormUptime = Number(value()); break;
      case '--settle': o.settle = Number(value()); break;
      case '--mid-turn': { const v = value(); o.midTurn = v === 'none' ? [] : v.split(','); break; }
      case '--gui-v2': { const v = value(); o.guiV2 = v === 'none' ? [] : v.split(','); break; }
      default: throw new Error(`unknown option ${key}`);
    }
  }
  for (const need of ['stand', 'work', 'winWork', 'appExe', 'out']) if (!o[need]) throw new Error(`--${need.replace(/[A-Z]/g, c => `-${c.toLowerCase()}`)} is required`);
  return o;
}

const stamp = () => new Date().toISOString().slice(11, 23);
const log = (id, text) => console.log(`[${stamp()}] ${id}: ${text}`);

/** The Core a case starts is the one `hc` starts when it finds none, as after a crash or a boot. */
const startCore = w => hc(w, ['ls', '--json']);

/** No credential may be visible to the Core, to Pi or to the App. */
async function isolationCheck(w) {
  const text = await hc(w, ['exec', 'env'], { allowFail: true });
  const env = Object.fromEntries(String(typeof text === 'string' ? text : '').split('\n').filter(line => line.includes('=')).map(line => [line.slice(0, line.indexOf('=')), line.slice(line.indexOf('=') + 1)]));
  const secret = /KEY|TOKEN|SECRET|PASSWORD|CREDENTIAL|AUTH/i;
  const problems = [];
  // SSH_AUTH_SOCK is a boot-varying variable of the stand (boot.env) and points at a made-up path.
  const leaks = Object.keys(env).filter(key => secret.test(key) && !/^(OSC7577_TOKEN|HC_)/.test(key) && !(key === 'SSH_AUTH_SOCK' && /^\/tmp\/ssh-boot/.test(env[key])));
  if (env.HOME !== w.home) problems.push(`WSL route: HOME=${env.HOME}`);
  if (env.PI_CODING_AGENT_DIR !== undefined) problems.push(`WSL route: PI_CODING_AGENT_DIR=${env.PI_CODING_AGENT_DIR}`);
  if (leaks.length) problems.push(`WSL route: secret-looking variables ${leaks.join(',')}`);
  if (existsSync(join(w.agent, 'auth.json'))) problems.push('auth.json in the agent dir');
  // The Windows route: what a Windows program started the way the App is sees. In WSL mode every terminal runs through the Core in
  // WSL, so this is the App process itself; it must not see a credential either.
  const windows = await new Promise(done => {
    import('node:child_process').then(({ execFile }) => execFile('/mnt/c/Windows/System32/cmd.exe', ['/c', 'set'], { env: { ...cleanEnvironment(), WSLENV: '' }, encoding: 'utf8', timeout: 20_000 }, (error, out) => done(String(out ?? ''))));
  });
  const windowsNames = windows.replace(/\r/g, '').split('\n').filter(line => line.includes('=')).map(line => line.slice(0, line.indexOf('=')));
  // The App process inherits the Windows environment of the WSL host (names only, never values, are recorded). It cannot be
  // cleaned from WSL, so it is informational: the App runs every terminal through the Core in WSL, whose environment is checked above.
  const windowsInherited = windowsNames.filter(key => secret.test(key) || /^(PI_|OPENAI|ANTHROPIC|HERDR|HC_|LINEAR)/.test(key));
  return { ok: problems.length === 0, problems, wslVariables: Object.keys(env).length, windowsVariables: windowsNames.length, windowsInherited };
}

async function settle(w, names, before, expected, seconds) {
  const timeline = Object.fromEntries(names.map(name => [name, []]));
  const begin = Date.now();
  let last = {};
  let lastChange = Date.now();
  while ((Date.now() - begin) / 1000 < seconds) {
    const now = {};
    for (const name of names) {
      const s = await snapshot(w, before[name].address, name);
      const v = verdict(before[name], s);
      const key = `${v}${s.status ? '/' + s.status : ''}${s.recover?.length ? '/armed' : ''}`;
      now[name] = { s, v };
      if (timeline[name].at(-1)?.key !== key) {
        timeline[name].push({ t: +((Date.now() - begin) / 1000).toFixed(1), key, kind: s.kind, argv: (s.argv ?? []).slice(-4) });
        lastChange = Date.now();
      }
    }
    last = now;
    if (names.every(name => now[name].v === expected[name] && now[name].s.recover?.length && now[name].s.status)) break;
    const final = names.every(name => now[name].v === expected[name] || now[name].v === 'bash');
    if (final && Date.now() - lastChange > 15_000) break;
    await sleep(1000);
  }
  return { timeline, last, waited: +((Date.now() - begin) / 1000).toFixed(1) };
}

async function fault(w, kind, o, id) {
  const info = { kind, steps: [] };
  const note = text => { info.steps.push(`${stamp()} ${text}`); log(id, text); };
  const reboot = async () => {
    // A reboot takes the App down too; the Core comes first (a unit starts it), the App when the user opens it.
    note('reboot equivalent: the App and every process of the session die, /run is wiped, boot-varying variables change');
    killApp(w);
    await powerOffWsl(w);
    w.boot += 1;
    writeBoot(w);
    note('cold start of the Core');
    await startCore(w);
  };
  switch (kind) {
    case 'core-kill': {
      const { core, holder } = infrastructure(w);
      note(`SIGKILL core ${core.join(',')} (holder ${holder.join(',')} survives; the App stays open)`);
      killAll(core);
      await sleep(500);
      note('next `hc` call starts a new core');
      await startCore(w);
      break;
    }
    case 'holder-kill': {
      const { core, holder } = infrastructure(w);
      note(`SIGKILL core ${core.join(',')} and holder ${holder.join(',')} (the App stays open)`);
      killAll([...core, ...holder, ...marked(w)]);
      await sleep(300);
      for (let round = 0; round < 5 && marked(w).length; round++) { killAll(marked(w)); await sleep(200); }
      await sleep(500);
      note('next `hc` call starts a new core');
      await startCore(w);
      break;
    }
    case 'reboot': case 'reboot-twice': {
      for (let round = 1; round <= (kind === 'reboot' ? 1 : 2); round++) {
        await reboot();
        if (round === 1 && kind === 'reboot-twice') await sleep(25_000);
      }
      note('the user opens the App');
      await startApp(w);
      break;
    }
    case 'storm': {
      killApp(w);
      for (let n = 1; n <= o.stormRestarts; n++) {
        note(`storm ${n}/${o.stormRestarts}: power off, cold start, core lives ${o.stormUptime}s`);
        await powerOffWsl(w);
        w.boot += 1;
        writeBoot(w);
        await startCore(w);
        if (n < o.stormRestarts) await sleep(o.stormUptime * 1000);
      }
      note('the user opens the App');
      await startApp(w);
      break;
    }
    case 'storm-core': {
      for (let n = 1; n <= o.stormRestarts; n++) {
        note(`storm-core ${n}/${o.stormRestarts}: SIGKILL core only`);
        killAll(infrastructure(w).core);
        await sleep(300);
        await startCore(w);
        if (n < o.stormRestarts) await sleep(o.stormUptime * 1000);
      }
      break;
    }
    case 'baseline': break;
    default: throw new Error(`unknown case ${kind}`);
  }
  return info;
}

/** The order and spacing of the Core's relaunches, from each terminal's last attempt in its recovery record. */
function staggerReport(after) {
  const rows = LAYOUT.map(spec => ({ name: spec.name, parent: spec.parent, coreParent: after[spec.name].parent ?? null, at: after[spec.name].recovery?.last_attempt_ms ?? null, attempts: after[spec.name].recovery?.attempts ?? null }));
  const timed = rows.filter(row => row.at).sort((a, b) => a.at - b.at);
  const gapsMs = timed.slice(1).map((row, index) => row.at - timed[index].at);
  const at = name => rows.find(row => row.name === name)?.at;
  return { rows, order: timed.map(row => row.name), gapsMs, minGapMs: gapsMs.length ? Math.min(...gapsMs) : null,
    complete: timed.length === rows.length && rows.every(row => !row.attempts),
    coreParents: rows.filter(row => row.coreParent).length,
    parentsFirst: rows.every(row => !row.parent || !at(row.parent) || !row.at || at(row.parent) <= row.at) };
}

async function runCase(kind, o) {
  const id = `${kind.replace(/[^a-z]/g, '').slice(0, 5)}${randomBytes(2).toString('hex')}`;
  mkdirSync(o.out, { recursive: true });
  const provider = await startFakeProvider({ log: join(o.out, `${id}.provider.jsonl`) });
  const w = createRuntime(id, o, { providerPort: provider.port });
  w.hcCall = hc;
  const result = { case: kind, id, startedAt: new Date().toISOString(), options: { settle: o.settle, stormRestarts: o.stormRestarts, stormUptime: o.stormUptime } };
  try {
    log(id, `runtime ${w.rt}, App home ${w.appHome}, fake provider :${provider.port}`);
    await startCore(w);
    result.isolation = await isolationCheck(w);
    if (!result.isolation.ok) throw new Error(`isolation check failed: ${result.isolation.problems.join('; ')}`);
    writeAppProfile(w);
    result.stereoMod = installStereoMod(w);
    result.app = await startApp(w);
    result.coreVersion = (await hc(w, ['server', 'status', '--json'], { allowFail: true })).version;
    log(id, `App ${result.app.version ?? JSON.stringify(result.app).slice(0, 80)} (pid ${w.appPid}), Core ${result.coreVersion}`);
    log(id, 'preparing the workflow profile');
    const shot = label => { const file = screenshot(w, join(w.appHome, `${label}.png`)); if (file) { copyFileSync(file, join(o.out, `${id}.${label}.png`)); log(id, `screenshot ${id}.${label}.png`); } };
    shot('app-started');
    const profile = prepareProfile(w);
    result.profile = profile.id;
    log(id, `profile ${profile.id} (${profile.profiles.length} found)`);
    const names = LAYOUT.map(spec => spec.name);

    const tree = await buildTree(w, profile.id);
    log(id, `tree: ${tree.map(row => `${row.name}=${row.address}`).join(' ')}`);
    for (const name of o.guiV2) { await switchToGuiV2(w, name); log(id, `${name}: GUI v2`); }

    const before = {};
    for (const name of names) before[name] = await snapshot(w, name);
    w.before = before;
    const expected = Object.fromEntries(names.map(name => [name, before[name].kind === 'gui-v2-runtime' ? 'gui-v2-same-session' : 'pi-same-session']));
    result.expected = expected;
    result.before = before;
    result.worldBefore = app(w, ['ls'], { allowFail: true });
    result.placementBefore = placement(w);
    result.inspectBefore = Object.fromEntries(names.map(name => [name, inspect(w, before[name].address)]));
    log(id, `before: ${names.map(n => `${n}=${before[n].kind}${before[n].recover?.length ? '+recover' : ''}`).join(' ')}`);

    // The stop notices work before the fault: every child's next stop reaches its parent.
    result.noticesBefore = {};
    for (const spec of LAYOUT.filter(s => s.parent)) result.noticesBefore[spec.name] = await stopReaches(w, provider, before[spec.name], 'before');
    log(id, `notices before: ${Object.entries(result.noticesBefore).map(([n, r]) => `${n}=${r.ok ? 'yes' : 'NO'}`).join(' ')}`);

    if (kind === 'baseline') {
      // Diagnosis without a fault: what the App sees of each child during a slow turn, and whether its parent hears of the stop.
      // First, read-only: what identifies each child (the Core's record and the App's inspect).
      result.identity = {};
      for (const spec of LAYOUT.filter(s => s.parent)) {
        result.identity[spec.name] = await identityProbe(w, before[spec.name]);
        log(id, `identity ${spec.name}: ${JSON.stringify(result.identity[spec.name])}`);
      }
      result.probe = {};
      for (const spec of LAYOUT.filter(s => s.parent)) {
        result.probe[spec.name] = await probeStop(w, provider, before[spec.name]);
        log(id, `probe ${spec.name}: ${JSON.stringify(result.probe[spec.name])}`);
      }
    }

    result.midTurn = {};
    for (const name of kind === 'baseline' ? [] : o.midTurn) {
      // The message goes through the App, as a user's or a parent's does; it reaches a GUI v2 pane too.
      // The App can be slow on a loaded machine (an inspect call that takes 30 s): a message that never got through is a setup
      // problem, not a recovery failure, so the turn is started once more before the case counts it.
      for (const attempt of ['', '-retry']) {
        result.midTurn[name] = await startMidTurn({ ...w, hcCall: hc, id: w.id }, name, provider, 120_000, text => sendMessage(w, before[name].address, text), attempt);
        if (result.midTurn[name].ok) break;
        log(id, `${name}: the turn did not start${attempt ? ' again' : ''} (${result.midTurn[name].reason})`);
      }
      log(id, `${name}: mid-turn ${result.midTurn[name].ok ? 'running' : `NOT running (${result.midTurn[name].reason})`}`);
    }
    result.faultAt = Date.now();
    result.fault = await fault(w, kind, o, id);
    result.faultEndedAt = Date.now();
    const watched = await settle(w, names, before, expected, o.settle);
    result.waited = watched.waited;
    result.timeline = watched.timeline;
    for (const [name, mid] of Object.entries(result.midTurn)) {
      if (!mid.ok) continue;
      const survived = (await snapshot(w, before[name].address, name)).pid === before[name].pid;
      const until = result.faultEndedAt + o.settle * 1000;
      while (!survived && !continuedSince(provider, mid.marker, result.faultAt) && Date.now() < until) await sleep(500);
      mid.continuedRequests = continuedSince(provider, mid.marker, result.faultAt);
      mid.survived = survived;
      mid.continued = survived || mid.continuedRequests > 0;
      mid.finalStatus = (await snapshot(w, before[name].address, name)).status;
      log(id, `${name}: turn ${survived ? 'not interrupted' : mid.continued ? 'continued' : 'NOT continued'} (${mid.continuedRequests} request(s) after the fault), status ${mid.finalStatus}`);
    }
    result.after = {};
    for (const name of names) {
      const s = watched.last[name].s;
      result.after[name] = { ...s, verdict: watched.last[name].v, screen: await screenTail(w, before[name].address, 40) };
    }
    // The prompt that tells a restarted agent its turn was cut off: exactly once for an agent whose program died in the middle of
    // a turn (TUI or GUI v2), never for an idle agent or one whose program survived.
    result.continuePrompts = {};
    result.continueExpected = {};
    for (const name of names) {
      result.continuePrompts[name] = provider.requests.filter(request => /^Herdr restarted this agent/.test(request.user ?? '') && (request.users?.[0] ?? '').includes(`as "${name}"`)).length;
      const mid = result.midTurn[name];
      result.continueExpected[name] = mid?.ok && !mid.survived ? 1 : 0;
    }
    result.stagger = staggerReport(result.after);
    result.shellSeen = names.filter(name => (result.timeline[name] ?? []).some(step => step.kind === 'shell' || step.kind === 'pi-in-shell'));

    // The App sees the same tree in the same places, and each agent is the same one.
    await sleep(2000);
    result.worldAfter = app(w, ['ls'], { allowFail: true });
    result.placementAfter = placement(w);
    result.inspectAfter = Object.fromEntries(names.map(name => [name, inspect(w, before[name].address)]));
    result.sameNames = Object.fromEntries(names.map(name => [name, result.after[name].recordName === before[name].recordName]));

    // The next stop of every child reaches its parent, GUI v2 panes included.
    result.noticesAfter = {};
    for (const spec of LAYOUT.filter(s => s.parent)) {
      // A manager's own stop notice waits while one of its helpers still works: a held mid-turn helper that survived the fault
      // (the Core kill) keeps its manager's notice back until the hold ends, so the wait must outlast it.
      const holdsHelper = LAYOUT.some(child => child.parent === spec.name && o.midTurn.includes(child.name) && result.midTurn[child.name]?.ok);
      result.noticesAfter[spec.name] = result.after[spec.name].verdict === expected[spec.name]
        ? await stopReaches(w, provider, before[spec.name], 'after', { timeoutMs: holdsHelper ? 150_000 : 60_000 }) : { ok: false, reason: 'the child is not on its session' };
    }
    log(id, `notices after: ${Object.entries(result.noticesAfter).map(([n, r]) => `${n}=${r.ok ? 'yes' : 'NO'}`).join(' ')}`);

    result.coreLog = coreLog(w).split('\n').filter(Boolean).slice(-60);
    result.providerRequests = provider.requests.length;
    result.lost = names.filter(name => result.after[name].verdict !== expected[name]);
    const placementMoved = names.filter(name => {
      const a = result.placementAfter[before[name].address];
      const b = result.placementBefore[before[name].address];
      return !a || !b || a.space !== b.space || a.tab !== b.tab;
    });
    const singlePass = ['core-kill', 'holder-kill', 'reboot'].includes(kind);
    result.failures = [
      ...result.lost.map(name => `${name}: ${result.after[name].verdict}, expected ${expected[name]}`),
      ...(result.waited > o.settle ? [`recovery took ${result.waited}s`] : []),
      ...result.shellSeen.map(name => `${name}: a bare shell ran at some point after the fault`),
      ...placementMoved.map(name => `${name}: tab or space changed in the App (${JSON.stringify(result.placementBefore[before[name].address])} → ${JSON.stringify(result.placementAfter[before[name].address])})`),
      ...names.filter(name => !result.sameNames[name]).map(name => `${name}: name changed`),
      ...Object.entries(result.midTurn).filter(([, mid]) => !mid.ok || !mid.continued).map(([name, mid]) => `${name}: interrupted turn not continued (${mid.reason ?? 'no request after the fault'})`),
      ...names.filter(name => result.continuePrompts[name] !== result.continueExpected[name]).map(name => `${name}: got the "turn cut off" prompt ${result.continuePrompts[name]} time(s), expected ${result.continueExpected[name]}`),
      ...Object.entries(result.noticesAfter).filter(([, r]) => !r.ok).map(([name, r]) => `${name}: its next stop did not reach its parent (${r.reason})`),
      ...Object.entries(result.noticesBefore).filter(([, r]) => !r.ok).map(([name, r]) => `${name}: its stop did not reach its parent before the fault either (${r.reason})`),
      ...(singlePass && result.stagger.complete && result.stagger.coreParents && !result.stagger.parentsFirst ? ['relaunches are not parents-first: ' + result.stagger.order.join(' → ')] : []),
      ...(singlePass && result.stagger.complete && result.stagger.minGapMs < 600 ? [`relaunches are not spaced: smallest gap ${result.stagger.minGapMs} ms`] : []),
    ];
    log(id, `after (${watched.waited}s): ${names.map(n => `${n}=${result.after[n].verdict}`).join(' ')}; ${result.failures.length ? `FAIL: ${result.failures.join('; ')}` : 'PASS'}`);
  } catch (error) {
    result.error = String(error.stack || error);
    log(id, `ERROR ${result.error.split('\n')[0]}`);
    const file = screenshot(w, join(w.appHome, 'error.png'));
    if (file) copyFileSync(file, join(o.out, `${id}.error.png`));
    result.appStatus = app(w, ['status'], { allowFail: true, timeout: 10_000 });
    result.appAgents = app(w, ['do', 'agent.list', '{}'], { allowFail: true, timeout: 10_000 });
    result.appWorld = app(w, ['ls'], { allowFail: true, timeout: 10_000 });
  } finally {
    try { result.appLog = existsSync(join(w.logs, 'app.log')) ? readFileSync(join(w.logs, 'app.log'), 'utf8').split('\n').slice(-40) : []; } catch { /* no log */ }
    try { await closeApp(w); } catch { killApp(w); }
    await closePrivateDesktop(w);
    await powerOffWsl(w, { wipeRuntime: false });
    await provider.close();
    result.finishedAt = new Date().toISOString();
    writeFileSync(join(o.out, `${id}.json`), JSON.stringify(result, null, 2));
  }
  return result;
}

const options = parse(process.argv.slice(2));
const results = [];
for (const kind of options.cases) results.push(await runCase(kind, options));
const report = markdownReport(results, options);
writeFileSync(join(options.out, 'report.md'), report);
console.log('\n' + report);
process.exit(results.some(r => r.error || r.failures?.length) ? 1 : 0);
