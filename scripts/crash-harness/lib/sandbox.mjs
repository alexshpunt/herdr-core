// The isolated world of one harness case: its own HOME, XDG tree, HC_SESSION, Pi agent dir (no credentials)
// and an environment built from nothing, so neither the caller's shell nor ~/.bashrc leaks in.
import { cpSync, existsSync, mkdirSync, readdirSync, readFileSync, rmSync, symlinkSync, writeFileSync } from 'node:fs';
import { execFile } from 'node:child_process';
import { dirname, join } from 'node:path';
import { promisify } from 'node:util';

const run = promisify(execFile);

/** Lays out the scratch tree under `root` (short: unix sockets live in `root/run`). */
export function createSandbox({ root, id, coreBinary, piCli, integration, paste, providerPort, workflow = true, startDelayMs = 0, restoreScreen = false }) {
  const w = {
    id, root, home: join(root, 'home'), run: join(root, 'run'), bin: join(root, 'bin'), agent: join(root, 'agent'),
    projects: join(root, 'proj'), logs: join(root, 'logs'), session: `crash-${id}`.slice(0, 40),
    xdg: { config: join(root, 'xdg/config'), state: join(root, 'xdg/state'), data: join(root, 'xdg/data'), cache: join(root, 'xdg/cache') },
    piCli, providerPort, boot: 0, startDelayMs,
  };
  rmSync(root, { recursive: true, force: true });
  for (const dir of [w.home, w.run, w.bin, w.agent, w.projects, w.logs, ...Object.values(w.xdg)]) mkdirSync(dir, { recursive: true });
  for (const name of ['hc', 'herdr-core']) symlinkSync(coreBinary, join(w.bin, name));
  Object.assign(w, { hc: join(w.bin, 'hc') });
  // The laptop's config has draft_wait only. `restoreScreen` keeps each screen across a loss, so what a recovery
  // printed (and why a program ended) stays readable; it changes no recovery logic.
  mkdirSync(join(w.xdg.config, 'herdr-core'), { recursive: true });
  writeFileSync(join(w.xdg.config, 'herdr-core', 'config.toml'), `draft_wait = 5\n${restoreScreen ? 'restore_screen = true\n' : ''}`);
  // Pi: one provider, the fake one. No auth.json, no keys anywhere.
  writeFileSync(join(w.agent, 'models.json'), JSON.stringify({ providers: { fake: {
    baseUrl: `http://127.0.0.1:${providerPort}/v1`, api: 'openai-completions', apiKey: 'fake-key-not-a-secret',
    models: [{ id: 'fake-1', name: 'Fake 1', reasoning: false, input: ['text'], cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
      contextWindow: 128000, maxTokens: 4096 }],
  } } }, null, 2));
  writeFileSync(join(w.agent, 'settings.json'), JSON.stringify({ defaultProvider: 'fake', defaultModel: 'fake-1', defaultThinkingLevel: 'off',
    quietStartup: true, packages: [] }, null, 2));
  writeFileSync(join(w.agent, 'herdr-features.json'), JSON.stringify({ version: 1, workflow, usage: false, usageSince: 0 }));
  if (integration) cpSync(integration, join(w.agent, 'extensions', 'herdr-orchestration'), { recursive: true, dereference: true });
  // GUI v2 runs Pi in RPC mode and needs the Paste Composer's control command there.
  if (paste) cpSync(paste, join(w.agent, 'extensions', 'pi-agent-paste'), { recursive: true, dereference: true, filter: source => !/(^|\/)(\.git|tests?|node_modules)(\/|$)/.test(source) });
  return w;
}

/** What differs between two boots of a systemd/WSL host and reaches programs: session ids, per-boot sockets. */
export function bootVariables(boot) {
  return {
    XDG_SESSION_ID: String(10 + boot), WSL_INTEROP: `/run/WSL/${300 + boot * 7}_interop`,
    SSH_AUTH_SOCK: `/tmp/ssh-boot${boot}/agent.sock`, BOOT_ORDINAL: String(boot),
  };
}

/** Every variable a case's core, holder and programs start from. Nothing is inherited. */
export function coreEnvironment(w, extra = {}) {
  const path = [w.bin, dirname(process.execPath), '/usr/local/bin', '/usr/bin', '/bin'].join(':');
  const delay = join(dirname(new URL(import.meta.url).pathname), '..', 'start-delay.cjs');
  return {
    PATH: path, HOME: w.home, USER: process.env.USER ?? 'harness', LOGNAME: process.env.USER ?? 'harness', SHELL: '/bin/bash', LANG: 'C.UTF-8',
    XDG_RUNTIME_DIR: w.run, XDG_CONFIG_HOME: w.xdg.config, XDG_STATE_HOME: w.xdg.state, XDG_DATA_HOME: w.xdg.data, XDG_CACHE_HOME: w.xdg.cache,
    HC_SESSION: w.session, HC_BIN: w.hc, HARNESS_ID: w.id,
    PI_CODING_AGENT_DIR: w.agent, PI_OFFLINE: '1', PI_SKIP_VERSION_CHECK: '1', PI_TELEMETRY: '0',
    NODE_OPTIONS: `--require ${delay}`, HARNESS_PI_START_DELAY_MS: String(w.startDelayMs ?? 0),
    ...bootVariables(w.boot ?? 0),
    ...extra,
  };
}

/** Runs `hc` in the case's environment. Resolves with parsed JSON when the output is JSON, else text. */
export async function hc(w, args, { timeout = 30_000, input, allowFail = false, env = {} } = {}) {
  try {
    const child = run(w.hc, args, { env: { ...coreEnvironment(w), ...env }, timeout, maxBuffer: 64 * 1024 * 1024, encoding: 'utf8' });
    // A command that ends before it reads its input closes the pipe: that is its answer, not a harness failure.
    child.child.stdin.on('error', () => { /* the command's own exit code and stderr say why */ });
    child.child.stdin.end(input ?? '');
    const { stdout } = await child;
    const text = stdout.trim();
    try { return JSON.parse(text); } catch { return text; }
  } catch (error) {
    if (allowFail) return { error: String(error.stderr || error.message).trim().slice(0, 500), code: error.code };
    throw new Error(`hc ${args.join(' ').slice(0, 120)} failed: ${String(error.stderr || error.message).trim().slice(0, 500)}`);
  }
}

/** What the sandbox's core inherits when something starts it implicitly (an `hc` call, as after a crash): the
 *  variables `hc` itself needs. Everything else (PI_CODING_AGENT_DIR, NODE_OPTIONS, ...) is lost, as for the real user. */
export function clientEnvironment(w) {
  const keep = ['HOME', 'USER', 'LOGNAME', 'SHELL', 'LANG', 'XDG_RUNTIME_DIR', 'XDG_CONFIG_HOME', 'XDG_STATE_HOME', 'XDG_DATA_HOME', 'XDG_CACHE_HOME', 'HC_SESSION', 'PATH'];
  const all = coreEnvironment(w);
  return Object.fromEntries(keep.map(key => [key, all[key]]));
}

/** What a launcher such as the App hands to `terminal.run` as `env`: it becomes the terminal's `restart_env`. */
export function launcherEnvironment(w) {
  const all = coreEnvironment(w);
  const names = ['PATH', 'HC_BIN', 'HARNESS_ID', 'PI_CODING_AGENT_DIR', 'PI_OFFLINE', 'PI_SKIP_VERSION_CHECK', 'PI_TELEMETRY', 'NODE_OPTIONS', 'HARNESS_PI_START_DELAY_MS'];
  return Object.fromEntries(names.map(key => [key, all[key]]));
}

/** One JSON-RPC call through `hc connect` (the API over stdin/stdout, as the App uses it). Resolves with `result`. */
export async function rpc(w, method, params, { timeout = 30_000 } = {}) {
  const { spawn } = await import('node:child_process');
  return new Promise((resolve, reject) => {
    const child = spawn(w.hc, ['connect'], { env: clientEnvironment(w), stdio: ['pipe', 'pipe', 'pipe'] });
    let out = '';
    const timer = setTimeout(() => { child.kill('SIGKILL'); reject(new Error(`rpc ${method} timed out`)); }, timeout);
    child.stdout.on('data', chunk => {
      out += chunk;
      const line = out.split('\n').find(l => l.trim().startsWith('{') && l.includes('"id":1'));
      if (!line) return;
      clearTimeout(timer);
      child.stdin.end();
      const message = JSON.parse(line);
      if (message.error) reject(new Error(`rpc ${method}: ${JSON.stringify(message.error)}`)); else resolve(message.result);
    });
    child.on('error', reject);
    child.stdin.write(`${JSON.stringify({ jsonrpc: '2.0', id: 1, method, params })}\n`);
  });
}

/** Pids of every process that carries this case's marker, from /proc (the core, its holders, programs, children). */
export function marked(w) {
  // The sandbox's own HOME is the marker: it survives the core's clean login environment (HARNESS_ID would not).
  const mine = `HOME=${w.home}`;
  const pids = [];
  for (const name of readdirSync('/proc')) {
    if (!/^\d+$/.test(name) || Number(name) === process.pid) continue;
    try {
      if (readFileSync(`/proc/${name}/environ`, 'utf8').split('\0').includes(mine)) pids.push(Number(name));
    } catch { /* gone or not ours */ }
  }
  return pids;
}

/** The case's core and holder processes: `herdr-core serve` and `herdr-core hold`. */
export function infrastructure(w) {
  const found = { core: [], holder: [] };
  for (const pid of marked(w)) {
    try {
      const argv = readFileSync(`/proc/${pid}/cmdline`, 'utf8').split('\0');
      if (!argv[0].endsWith('herdr-core') && !argv[0].endsWith('/hc')) continue;
      if (argv[1] === 'serve') found.core.push(pid);
      if (argv[1] === 'hold') found.holder.push(pid);
    } catch { /* gone */ }
  }
  return found;
}

/** SIGKILL everything of the case, then forget the runtime dir like a reboot does. */
export async function powerOff(w, { wipeRuntime = true } = {}) {
  for (let round = 0; round < 5; round++) {
    const pids = marked(w);
    if (!pids.length) break;
    for (const pid of pids) { try { process.kill(pid, 'SIGKILL'); } catch { /* gone */ } }
    await new Promise(resolve => setTimeout(resolve, 200));
  }
  if (wipeRuntime) {
    rmSync(w.run, { recursive: true, force: true });
    mkdirSync(w.run, { recursive: true, mode: 0o700 });
  }
}

export function stateDir(w) { return join(w.xdg.state, 'herdr-core', w.session); }
export function coreLog(w) { const file = join(stateDir(w), 'core.log'); return existsSync(file) ? readFileSync(file, 'utf8') : ''; }
