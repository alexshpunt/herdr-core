#!/usr/bin/env node
// Crash harness (LPT-2247): kept Pi terminals in an isolated Core, four ways to lose them, and a report of
// what runs afterwards. See README.md. No real model is ever called: Pi talks to ./fake-openai.mjs.
import { mkdirSync, writeFileSync, readFileSync, existsSync, rmSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { randomBytes } from 'node:crypto';
import { startFakeProvider } from './fake-openai.mjs';
import { createSandbox, hc, infrastructure, marked, powerOff, coreLog, stateDir } from './lib/sandbox.mjs';
import { snapshot, verdict } from './lib/inspect.mjs';
import { LAYOUT, awaitArmed, continuedSince, exitNoticeReaches, firstTurn, launchFleet, reportReaches, screenTail, sleep, startMidTurn } from './lib/fleet.mjs';
import { prepareGui } from './lib/gui-v2.mjs';
import { markdownReport } from './lib/report.mjs';

const CASES = ['core-kill', 'holder-kill', 'reboot', 'storm'];
// `gui-start-failure` needs --stereo: the GUI v2 terminals lose their recovery plans, then the holder dies. They must come back as Pi TUI.
const EXTRA = ['storm-core', 'reboot-twice', 'gui-start-failure'];

function parse(argv) {
  const o = { cases: CASES, work: '/var/tmp/crash-harness', stormRestarts: 5, stormUptime: 8, settle: 60, launch: 'api', startDelay: 0, out: undefined,
    expectFailures: false, noGui: false, midTurn: ['exe1', 'exe3'] };
  for (let i = 0; i < argv.length; i++) {
    const [key, inline] = argv[i].split('=');
    const value = () => inline ?? argv[++i];
    switch (key) {
      case '--core': o.core = resolve(value()); break;
      case '--pi-cli': o.piCli = resolve(value()); break;
      case '--integration': o.integration = resolve(value()); break;
      case '--stereo': o.stereo = resolve(value()); break;
      case '--paste': o.paste = resolve(value()); break;
      case '--work': o.work = resolve(value()); break;
      case '--out': o.out = resolve(value()); break;
      case '--cases': { const v = value(); o.cases = v === 'all' ? [...CASES, ...EXTRA] : v.split(','); break; }
      case '--storm-restarts': o.stormRestarts = Number(value()); break;
      case '--storm-uptime': o.stormUptime = Number(value()); break;
      case '--settle': o.settle = Number(value()); break;
      case '--pi-start-delay': o.startDelay = Number(value()); break;
      case '--no-gui': o.noGui = true; break;
      // Terminals that are in the middle of a turn when the fault comes (they must continue it); `none` for no such check.
      case '--mid-turn': { const v = value(); o.midTurn = v === 'none' ? [] : v.split(','); break; }
      case '--launch': o.launch = value(); break;
      case '--restore-screen': o.restoreScreen = true; break;
      case '--expect-failures': o.expectFailures = true; break;
      default: throw new Error(`unknown option ${key}`);
    }
  }
  for (const need of ['core', 'piCli', 'integration']) if (!o[need]) throw new Error(`--${need === 'piCli' ? 'pi-cli' : need} is required`);
  o.out ??= join(o.work, 'results');
  return o;
}

const stamp = () => new Date().toISOString().slice(11, 23);
function log(id, text) { console.log(`[${stamp()}] ${id}: ${text}`); }

/** Core and holder pids come from the process table, not from the core's own word. */
async function startCore(w, { implicit = true } = {}) {
  // Implicit: an ordinary `hc` call finds no core and starts one, which gets a clean login environment, not the
  // caller's. This is how a core comes back after a crash, a reboot or an update: whoever calls first starts it.
  // Explicit (`hc server start`): the core inherits the caller's whole environment.
  return implicit ? hc(w, ['ls', '--json']) : hc(w, ['server', 'start']);
}

async function isolationCheck(w) {
  const text = await hc(w, ['exec', 'env'], { allowFail: true });
  const env = Object.fromEntries(String(typeof text === 'string' ? text : '').split('\n').filter(line => line.includes('=')).map(line => [line.slice(0, line.indexOf('=')), line.slice(line.indexOf('=') + 1)]));
  const leaks = Object.keys(env).filter(key => /KEY|TOKEN|SECRET|PASSWORD|CREDENTIAL|AUTH/i.test(key) && !/^(OSC7577_TOKEN|SSH_AUTH_SOCK|HC_)/.test(key));
  const problems = [];
  // With the App's launch the agent dir comes per terminal (`env`), never from the core; in that mode it must be unset here.
  const agentDirOk = w.launch === 'api' ? env.PI_CODING_AGENT_DIR === undefined : env.PI_CODING_AGENT_DIR === w.agent;
  if (!agentDirOk) problems.push(`PI_CODING_AGENT_DIR=${env.PI_CODING_AGENT_DIR}`);
  if (env.HOME !== w.home) problems.push(`HOME=${env.HOME}`);
  if (leaks.length) problems.push(`secret-looking variables: ${leaks.join(',')}`);
  if (existsSync(join(w.agent, 'auth.json'))) problems.push('auth.json exists in the agent dir');
  return { ok: problems.length === 0, problems, variables: Object.keys(env).length };
}

/** Watches the fleet after a fault until every terminal is Pi again, or `settle` seconds pass. */
async function settle(w, names, before, seconds) {
  const timeline = Object.fromEntries(names.map(name => [name, []]));
  const begin = Date.now();
  let last = {};
  let lastChange = Date.now();
  while ((Date.now() - begin) / 1000 < seconds) {
    const now = {};
    for (const name of names) {
      // By address: a recovered terminal may have lost its name.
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
    if (names.every(name => now[name].v === w.expected[name] && now[name].s.recover?.length && now[name].s.status)) break;
    // Nothing moves any more and every terminal is what it expected to be, or a shell: this is the end state.
    const final = names.every(name => now[name].v === w.expected[name] || now[name].v === 'bash');
    if (final && Date.now() - lastChange > 15_000) break;
    await sleep(1000);
  }
  return { timeline, last, waited: +((Date.now() - begin) / 1000).toFixed(1) };
}

async function fault(w, kind, o, id) {
  const info = { kind, steps: [] };
  const note = text => { info.steps.push(`${stamp()} ${text}`); log(id, text); };
  switch (kind) {
    case 'core-kill': {
      const { core, holder } = infrastructure(w);
      note(`SIGKILL core ${core.join(',')} (holder ${holder.join(',')} survives)`);
      for (const pid of core) process.kill(pid, 'SIGKILL');
      await sleep(500);
      note('next `hc` call starts a new core');
      await startCore(w);
      break;
    }
    case 'gui-start-failure': case 'holder-kill': {
      if (kind === 'gui-start-failure') {
        // The GUI v2 start fails at the next recovery: exe2's plan has a version the runtime does not know, mgrb's plan is gone.
        // Each must come back as Pi (TUI) on its own session and folder, never as a shell.
        for (const [name, how] of [['exe2', 'version'], ['mgrb', 'missing']]) {
          const step = o.gui.breakStart(w.before[name], how);
          if (step.action === 'delete') rmSync(step.file); else writeFileSync(step.file, step.content, { mode: 0o600 });
          note(`${name}: GUI v2 start broken (plan ${how})`);
        }
      }
      const { core, holder } = infrastructure(w);
      note(`SIGKILL core ${core.join(',')} and holder ${holder.join(',')}`);
      // The programs lose their terminal with the holder. Survivors would start a core on their own (any `hc` call
      // does), which is not this case: take them down in the same instant, then start the core ourselves.
      for (const pid of [...core, ...holder, ...marked(w)]) { try { process.kill(pid, 'SIGKILL'); } catch { /* gone */ } }
      await sleep(300);
      for (let round = 0; round < 5 && marked(w).length; round++) {
        for (const pid of marked(w)) { try { process.kill(pid, 'SIGKILL'); } catch { /* gone */ } }
        await sleep(200);
      }
      await sleep(500);
      note('next `hc` call starts a new core');
      await startCore(w);
      break;
    }
    case 'reboot': case 'reboot-twice': {
      for (let round = 1; round <= (kind === 'reboot' ? 1 : 2); round++) {
        note(`reboot equivalent ${round}: every process of the session dies, /run is wiped, boot-varying variables change`);
        await powerOff(w);
        w.boot += 1;
        note('cold start');
        await startCore(w);
        if (round === 1 && kind === 'reboot-twice') {
          info.firstSettle = await settle(w, Object.keys(w.before), w.before, o.settle);
          note(`first reboot settled after ${info.firstSettle.waited}s: ${Object.entries(info.firstSettle.last).map(([n, x]) => `${n}=${x.v}`).join(' ')}`);
        }
      }
      break;
    }
    case 'storm': {
      for (let n = 1; n <= o.stormRestarts; n++) {
        note(`storm ${n}/${o.stormRestarts}: power off, cold start, core lives ${o.stormUptime}s`);
        await powerOff(w);
        w.boot += 1;
        await startCore(w);
        if (n < o.stormRestarts) await sleep(o.stormUptime * 1000);
      }
      break;
    }
    case 'storm-core': {
      for (let n = 1; n <= o.stormRestarts; n++) {
        note(`storm-core ${n}/${o.stormRestarts}: SIGKILL core only`);
        for (const pid of infrastructure(w).core) process.kill(pid, 'SIGKILL');
        await sleep(300);
        await startCore(w);
        if (n < o.stormRestarts) await sleep(o.stormUptime * 1000);
      }
      break;
    }
    default: throw new Error(`unknown case ${kind}`);
  }
  return info;
}

/** The order and spacing of the Core's relaunches, from each terminal's last attempt time in its recovery record. */
function staggerReport(after) {
  const rows = LAYOUT.map(spec => ({ name: spec.name, parent: spec.parent, at: after[spec.name].recovery?.last_attempt_ms ?? null, attempts: after[spec.name].recovery?.attempts ?? null }));
  const at = name => rows.find(row => row.name === name)?.at;
  const timed = rows.filter(row => row.at).sort((a, b) => a.at - b.at);
  const gapsMs = timed.slice(1).map((row, index) => row.at - timed[index].at);
  return { rows, order: timed.map(row => row.name), gapsMs, minGapMs: gapsMs.length ? Math.min(...gapsMs) : null,
    complete: timed.length === rows.length && rows.every(row => !row.attempts),
    parentsFirst: rows.every(row => !row.parent || !at(row.parent) || !row.at || at(row.parent) <= row.at) };
}

async function runCase(kind, o) {
  const id = `${kind}-${randomBytes(2).toString('hex')}`.replace(/[^a-z0-9-]/g, '');
  const dir = join(o.work, id.slice(0, 14));
  mkdirSync(o.out, { recursive: true });
  const provider = await startFakeProvider({ log: join(o.out, `${id}.provider.jsonl`) });
  const w = createSandbox({ root: dir, id, coreBinary: o.core, piCli: o.piCli, integration: o.integration, paste: o.stereo ? o.paste : undefined, providerPort: provider.port,
    startDelayMs: o.startDelay * 1000, restoreScreen: o.restoreScreen });
  w.session = `c${id}`.slice(0, 24);
  w.launch = o.launch;
  const result = { case: kind, id, startedAt: new Date().toISOString(), options: { launch: o.launch, stormRestarts: o.stormRestarts, stormUptime: o.stormUptime, piStartDelay: o.startDelay,
    gui: !o.noGui && Boolean(o.stereo), runningAsRoot: process.getuid?.() === 0 } };
  try {
    log(id, `sandbox ${dir}, fake provider :${provider.port}`);
    await startCore(w, { implicit: o.launch === 'api' });
    result.isolation = await isolationCheck(w);
    if (!result.isolation.ok) throw new Error(`isolation check failed: ${result.isolation.problems.join('; ')}`);
    result.coreVersion = (await hc(w, ['server', 'status', '--json'], { allowFail: true })).version;
    const gui = o.noGui ? undefined : await prepareGui(w, o);
    if (kind === 'gui-start-failure' && !gui) throw new Error('gui-start-failure needs --stereo and --paste (a GUI v2 pane to break)');
    o.gui = gui;
    result.guiV2 = gui ? { real: true, stereo: o.stereo } : { real: false, note: o.noGui ? '--no-gui' : 'no --stereo: GUI v2 terminals run as TUI' };
    const names = LAYOUT.map(spec => spec.name);
    const started = await launchFleet(w, LAYOUT, { guiLauncher: gui?.launcher });
    // Arm: every Pi gets a first turn (its session file exists), then reports its recovery command.
    result.arming = {};
    for (const spec of LAYOUT) {
      const armed = await awaitArmed(w, spec.name, { since: started[spec.name].at, session: false });
      if (armed.ms === null) log(id, `${spec.name}: not armed within 90 s (${armed.snapshot?.kind}/${armed.snapshot?.status})`);
      // A GUI v2 stand-in made its first turn itself, before it staged its pane; typing into its pane would reach no Pi.
      if (!started[spec.name].asGui) await firstTurn(w, spec.name, `Hello from the harness to ${spec.name}`);
      const again = await awaitArmed(w, spec.name, { since: Date.now(), timeoutMs: 30_000 });
      result.arming[spec.name] = { firstArmedMs: armed.ms, armedAfterTurnMs: again.ms, asGui: started[spec.name].asGui };
      log(id, `${spec.name}: armed after ${armed.ms}ms, session ${again.snapshot?.recoverSession ? 'known' : 'unknown'}`);
    }
    if (gui) await gui.afterArmed?.(w, LAYOUT);
    const before = {};
    for (const name of names) before[name] = await snapshot(w, name);
    w.before = before;
    // What each terminal must be after the fault: Pi on its session, a GUI v2 pane on its session, or, when the GUI v2
    // start is broken on purpose, Pi (TUI) on the GUI v2 pane's session. Never a shell.
    w.expected = Object.fromEntries(names.map(name => [name, before[name].kind === 'gui-v2-runtime'
      ? (kind === 'gui-start-failure' ? 'pi-same-session' : 'gui-v2-same-session') : 'pi-same-session']));
    result.expected = w.expected;
    result.before = before;
    // Baseline: the stop notices of children reach their parents before any fault.
    result.noticesBefore = {};
    for (const spec of LAYOUT.filter(s => s.parent)) {
      result.noticesBefore[spec.name] = gui && (spec.mode === 'gui' || LAYOUT.find(s => s.name === spec.parent).mode === 'gui')
        ? { ok: null, reason: 'a GUI v2 pane is not a Pi terminal: messages and exit notes to or from it are not checked' }
        : await reportReaches(w, spec.parent, spec.name, 'before');
    }
    for (const name of names) before[name] = await snapshot(w, name);
    log(id, `before: ${names.map(n => `${n}=${before[n].kind}${before[n].recover?.length ? '+recover' : ''}`).join(' ')}`);

    // Some terminals are in the middle of a turn when the fault comes. The scripted provider holds the answer, so the turn is
    // still running; after the recovery the Pi must continue it on its own (user decision, LPT-2246).
    result.midTurn = {};
    for (const name of o.midTurn.filter(name => before[name]?.kind === 'pi')) {
      result.midTurn[name] = await startMidTurn(w, name, provider);
      log(id, `${name}: mid-turn ${result.midTurn[name].ok ? 'running' : `NOT running (${result.midTurn[name].reason})`}`);
    }
    result.faultAt = Date.now();
    result.fault = await fault(w, kind, o, id);
    result.faultEndedAt = Date.now();
    const watched = await settle(w, names, before, o.settle);
    result.waited = watched.waited;
    result.timeline = watched.timeline;
    for (const [name, mid] of Object.entries(result.midTurn)) {
      if (!mid.ok) continue;
      // The continuation is a new request holding the marker, made after the fault; allow the rest of the window for it.
      // A program that survived the fault (the Core died, the holder did not) was never interrupted: its turn simply runs on.
      const survived = (await snapshot(w, before[name].address, name)).pid === before[name].pid;
      const until = result.faultEndedAt + o.settle * 1000;
      while (!survived && !continuedSince(provider, mid.marker, result.faultAt) && Date.now() < until) await sleep(500);
      mid.continuedRequests = continuedSince(provider, mid.marker, result.faultAt);
      mid.survived = survived;
      mid.continued = survived || mid.continuedRequests > 0;
      const end = await snapshot(w, before[name].address, name);
      mid.finalStatus = end.status;
      log(id, `${name}: turn ${survived ? 'was not interrupted (the program survived)' : mid.continued ? 'continued' : 'NOT continued'} (${mid.continuedRequests} request(s) after the fault), status ${end.status}`);
    }
    result.after = {};
    for (const name of names) {
      const s = watched.last[name].s;
      result.after[name] = { ...s, verdict: watched.last[name].v, screen: await screenTail(w, before[name].address, 40) };
    }
    // Addresses, not names: a recovered terminal may have lost its name.
    const at = name => before[name].address;
    result.noticesAfter = {};
    for (const spec of LAYOUT.filter(s => s.parent)) {
      if (result.noticesBefore[spec.name].ok === null) { result.noticesAfter[spec.name] = result.noticesBefore[spec.name]; continue; }
      const ok = result.after[spec.name].verdict === 'pi-same-session' && result.after[spec.parent].verdict === 'pi-same-session';
      result.noticesAfter[spec.name] = ok ? await reportReaches(w, at(spec.parent), at(spec.name), 'after') : { ok: false, reason: 'child or parent is not Pi on its session' };
    }
    // The destructive check last: a child ends and its parent must hear of it.
    result.exitNotices = {};
    for (const [child, parent] of [['exe1', 'mgra'], ['exe3', 'mgrb']]) {
      if (result.noticesBefore[child].ok === null) { result.exitNotices[child] = { ok: null, reason: result.noticesBefore[child].reason }; continue; }
      result.exitNotices[child] = result.after[parent].verdict === 'pi-same-session' && result.after[child].verdict !== 'gone'
        ? await exitNoticeReaches(w, at(parent), at(child)) : { ok: false, reason: 'parent is not Pi on its session' };
    }
    result.coreLog = coreLog(w).split('\n').filter(Boolean).slice(-60);
    const holderLog = join(stateDir(w), 'holder.log');
    result.holderLog = existsSync(holderLog) ? readFileSync(holderLog, 'utf8').split('\n').filter(Boolean).slice(-20) : [];
    result.providerRequests = provider.requests.length;
    result.lost = names.filter(name => result.after[name].verdict !== w.expected[name]);
    // Relaunch order: parents before children, with the Core's spacing between launches. Judged only when every terminal had a
    // single attempt (a restart storm relaunches in several passes).
    result.stagger = staggerReport(result.after);
    result.shellSeen = names.filter(name => (result.timeline[name] ?? []).some(step => step.kind === 'shell' || step.kind === 'pi-in-shell'));
    const singlePass = ['core-kill', 'holder-kill', 'reboot'].includes(kind);
    result.failures = [
      ...result.lost.map(name => `${name}: ${result.after[name].verdict}, expected ${w.expected[name]}`),
      ...result.shellSeen.map(name => `${name}: a bare shell ran at some point after the fault`),
      ...Object.entries(result.midTurn).filter(([, mid]) => !mid.ok || !mid.continued).map(([name, mid]) => `${name}: interrupted turn not continued (${mid.reason ?? 'no request after the fault'})`),
      ...(singlePass && result.stagger.complete && !result.stagger.parentsFirst ? ['relaunches are not parents-first: ' + result.stagger.order.join(' → ')] : []),
      ...(singlePass && result.stagger.complete && result.stagger.minGapMs < 600 ? [`relaunches are not spaced: smallest gap ${result.stagger.minGapMs} ms`] : []),
    ];
    log(id, `after (${watched.waited}s): ${names.map(n => `${n}=${result.after[n].verdict}`).join(' ')}`);
  } catch (error) {
    result.error = String(error.stack || error);
    log(id, `ERROR ${result.error.split('\n')[0]}`);
  } finally {
    await powerOff(w, { wipeRuntime: false });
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
const lost = results.some(r => r.error || r.failures?.length);
process.exit(options.expectFailures ? (lost ? 0 : 1) : (lost ? 1 : 0));
