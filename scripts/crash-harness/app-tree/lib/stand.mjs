// The isolated stand of the App tree test: a Core and Pi in WSL under one scratch folder, and the released Herdr App on
// Windows with its own profile. Nothing here reads the user's home, a live Core, a live App profile or a credential.
//
//   WSL:      <runtime>/home          HOME of the Core and everything it starts; Pi's agent dir is <home>/.pi/agent,
//                                     with a fake provider and no credentials
//             <runtime>/bin/hc        wrapper that runs the Core in a clean environment (`env -i`), the way a Core
//                                     started by a login does; the App and the harness both call it
//   Windows:  <winWork>/<id>/p        HERDR_APP_HOME of the App; `wsl` and `core` in its settings.json point the App
//                                     at the wrapper, so it talks to this Core only
import { execFile, spawn, spawnSync } from 'node:child_process';
import { cpSync, existsSync, mkdirSync, readdirSync, readFileSync, rmSync, writeFileSync, appendFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { promisify } from 'node:util';

const run = promisify(execFile);
export const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));
const WINDOWS = '/mnt/c/Windows/System32';

/** What differs between two boots of a host and reaches programs: session ids, per-boot sockets. */
export function bootVariables(boot) {
  return { XDG_SESSION_ID: String(10 + boot), WSL_INTEROP: `/run/WSL/${300 + boot * 7}_interop`, SSH_AUTH_SOCK: `/tmp/ssh-boot${boot}/agent.sock`, BOOT_ORDINAL: String(boot) };
}

/**
 * Lays out the runtime of one case. `o`: { stand, work, winWork, distro, appExe }.
 * `stand` holds bin/herdr-core, pi-dist, stereo, paste, ide (see setup.sh).
 */
export function createRuntime(id, o, { providerPort }) {
  const rt = join(o.work, id);
  const w = {
    id, rt, o, boot: 0, session: id, home: join(rt, 'home'), bin: join(rt, 'bin'), run: join(rt, 'run'),
    state: join(rt, 'state'), config: join(rt, 'config'), proj: join(rt, 'proj'), logs: join(rt, 'logs'),
    sock: join(rt, 'run', 'core.sock'), hc: join(rt, 'bin', 'hc'), providerPort,
    piBin: join(o.stand, 'pi-dist', 'node_modules', '.bin'), coreBinary: join(o.stand, 'bin', 'herdr-core'),
    appHome: join(o.winWork, id, 'p'), localData: join(o.winWork, id, 'local'),
  };
  w.agent = join(w.home, '.pi', 'agent');
  if (`${w.run}/core.sock`.length > 100 || join(w.appHome, 'herdr-app.sock').length > 90) throw new Error(`paths too long for unix sockets: use a shorter --work/--win-work or case id (${w.run}, ${w.appHome})`);
  rmSync(rt, { recursive: true, force: true });
  rmSync(join(o.winWork, id), { recursive: true, force: true });
  for (const dir of [w.home, w.bin, w.run, w.state, w.proj, w.logs, w.agent, join(w.config, 'herdr-core'), w.appHome, w.localData]) mkdirSync(dir, { recursive: true });
  writeFileSync(join(w.config, 'herdr-core', 'config.toml'), 'draft_wait = 5\n');
  writeBoot(w);
  writeWrapper(w);
  writeAgentDir(w);
  return w;
}

export function writeBoot(w) {
  writeFileSync(join(w.rt, 'boot.env'), Object.entries(bootVariables(w.boot)).map(([key, value]) => `${key}=${value}`).join('\n') + '\n');
}

/** `hc` for everything: the App (through wsl.exe), the harness and every program the Core starts (HC_BIN). */
function writeWrapper(w) {
  const user = process.env.USER ?? 'user';
  const path = [w.piBin, w.bin, dirname(process.execPath), '/usr/local/bin', '/usr/bin', '/bin'].join(':');
  writeFileSync(w.hc, `#!/bin/sh
exec /usr/bin/env -i $(cat '${w.rt}/boot.env') HOME='${w.home}' USER='${user}' LOGNAME='${user}' SHELL=/bin/bash PATH='${path}' LANG=C.UTF-8 TERM=xterm-256color \\
  HC_SESSION='${w.session}' HC_SOCKET='${w.sock}' HC_BIN='${w.hc}' XDG_CONFIG_HOME='${w.config}' XDG_STATE_HOME='${w.state}' XDG_RUNTIME_DIR='${w.run}' \\
  PI_OFFLINE=1 PI_SKIP_VERSION_CHECK=1 PI_TELEMETRY=0 '${w.coreBinary}' "$@"
`, { mode: 0o755 });
}

/** Pi's agent dir: one provider, the fake one, no credentials; the packages the user's Pi runs for Herdr. */
function writeAgentDir(w) {
  const { stand } = w.o;
  writeFileSync(join(w.agent, 'models.json'), JSON.stringify({ providers: { fake: {
    baseUrl: `http://127.0.0.1:${w.providerPort}/v1`, api: 'openai-completions', apiKey: 'fake-key-not-a-secret',
    models: [{ id: 'fake-1', name: 'Fake 1', reasoning: false, input: ['text'], cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 }, contextWindow: 128000, maxTokens: 4096 }],
  } } }, null, 2));
  writeFileSync(join(w.agent, 'settings.json'), JSON.stringify({
    defaultProvider: 'fake', defaultModel: 'fake-1', defaultThinkingLevel: 'off', quietStartup: true, defaultProjectTrust: 'always',
    retry: { enabled: false }, compaction: { enabled: false },
    packages: [join(stand, 'ide'), join(stand, 'ide', 'integrations', 'herdr'), join(stand, 'paste'), join(stand, 'stereo')],
  }, null, 2));
  // The App starts an agent as the bare command `pi`, which the Core finds through a login shell; /etc/profile rebuilds PATH,
  // so the stand's own Pi (the npm build GUI v2 requires) must come first again from the profile of the scratch home.
  writeFileSync(join(w.home, '.profile'), `export PATH='${w.piBin}':"$PATH"\n`);
}

/** Process environment of a command run in the stand: nothing is inherited from the caller. */
export function cleanEnvironment(extra = {}) {
  return { PATH: `${dirname(process.execPath)}:/usr/local/bin:/usr/bin:/bin:${WINDOWS}`, HOME: '/nonexistent-harness-home', LANG: 'C.UTF-8', ...extra };
}

/** `hc` through the wrapper. Resolves with parsed JSON when the output is JSON, else text. */
export async function hc(w, args, { timeout = 30_000, input, allowFail = false, env = {} } = {}) {
  try {
    const child = run(w.hc, args, { env: cleanEnvironment(env), timeout, maxBuffer: 64 * 1024 * 1024, encoding: 'utf8' });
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

/** Pids of every process that carries this runtime's HOME: the Core, its holders, programs and `hc` clients. */
export function marked(w) {
  const mine = `HOME=${w.home}`;
  const pids = [];
  for (const name of readdirSync('/proc')) {
    if (!/^\d+$/.test(name) || Number(name) === process.pid) continue;
    try { if (readFileSync(`/proc/${name}/environ`, 'utf8').split('\0').includes(mine)) pids.push(Number(name)); } catch { /* gone or not ours */ }
  }
  return pids;
}

/** The Core and holder processes: `herdr-core serve` and `herdr-core hold`. */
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

export function killAll(pids) { for (const pid of pids) { try { process.kill(pid, 'SIGKILL'); } catch { /* gone */ } } }

/** SIGKILL everything of the runtime in WSL, then forget the runtime dir like a reboot does. */
export async function powerOffWsl(w, { wipeRuntime = true } = {}) {
  for (let round = 0; round < 6; round++) {
    const pids = marked(w);
    if (!pids.length) break;
    killAll(pids);
    await sleep(200);
  }
  if (wipeRuntime) { rmSync(w.run, { recursive: true, force: true }); mkdirSync(w.run, { recursive: true, mode: 0o700 }); }
}

export function coreLog(w) { const file = join(w.state, 'herdr-core', w.session, 'core.log'); return existsSync(file) ? readFileSync(file, 'utf8') : ''; }
export function stateDir(w) { return join(w.state, 'herdr-core', w.session); }

// ---- the App (Windows) ----

/** Windows path of a WSL path. */
export function winPath(path) { return spawnSync('wslpath', ['-w', path], { encoding: 'utf8' }).stdout.trim(); }

/** The App's environment: only what it needs, handed to Windows through WSLENV; nothing of the caller's. */
export function appEnvironment(w) {
  // WSLENV hands the listed variables to a Windows program as they are (`/w`), so the paths are already Windows paths.
  // HERDR_RELEASES_URL points the App's update check at nothing: a release App would otherwise download a newer App and
  // update the Core of the stand by itself.
  return cleanEnvironment({ WSLENV: 'HERDR_APP_HOME/w:LOCALAPPDATA/w:HC_SESSION/w:HERDR_RELEASES_URL/w', HERDR_APP_HOME: winPath(w.appHome),
    LOCALAPPDATA: winPath(w.localData), HC_SESSION: w.session, HERDR_RELEASES_URL: 'http://127.0.0.1:9' });
}

/** The App's profile: where its Core is, a quiet first start. The Stereo View mod is installed beside it. */
export function writeAppProfile(w, { defaultView = 'tui' } = {}) {
  const json = (file, value) => writeFileSync(join(w.appHome, file), JSON.stringify(value) + '\n');
  json('window.json', { state: 'windowed', bounds: [0, 0, 1600, 1000] });
  json('settings.json', { wsl: w.o.distro, core: w.hc, zoom: 1, default_pane_view: defaultView, telemetry: false });
  json('shared.json', { 'frame.welcomed': 'skipped' });
  // The App's WebView2 (live pages) is Chromium: with a fresh profile it probes the Windows logon with an empty password,
  // and ZinPC's account was locked out that way. Tell it the password is set, in each place it keeps its Local State.
  const localState = JSON.stringify({ password_manager: { os_password_blank: false, os_password_last_changed: '9223372036854775807' } });
  for (const dir of [join(w.appHome, 'browser'), join(w.appHome, 'browser', 'EBWebView')]) {
    mkdirSync(dir, { recursive: true });
    writeFileSync(join(dir, 'Local State'), localState);
  }
}

/** Installs this checkout's Stereo View mod, with the Paste Composer, into the App profile (as the user's install does). */
export function installStereoMod(w) {
  const result = spawnSync(process.execPath, [join(w.o.stand, 'stereo', 'scripts', 'install-herdr-mod.mjs'), w.appHome, '--paste', join(w.o.stand, 'paste')], { encoding: 'utf8' });
  if (result.status !== 0) throw new Error(`install-herdr-mod failed: ${result.stderr || result.stdout}`);
  return result.stdout.trim();
}

/** Runs one App command line (`status`, `ls`, `do <action> <json>`). Resolves with the parsed reply. */
export function app(w, args, { timeout = 30_000, allowFail = false } = {}) {
  const began = Date.now();
  const result = spawnSync(w.o.appExe, args, { env: appEnvironment(w), encoding: 'utf8', timeout, killSignal: 'SIGKILL', stdio: ['ignore', 'pipe', 'pipe'] });
  if (Date.now() - began > 4000) console.log(`  (slow App call ${args.join(' ').slice(0, 60)}: ${Date.now() - began} ms, status ${result.status}${result.error ? `, ${result.error.code}` : ''})`);
  let value;
  try { value = JSON.parse(result.stdout); } catch { value = { error: `${result.stdout}${result.stderr}`.trim().slice(0, 600) || `exit ${result.status}` }; }
  if (!allowFail && (result.status !== 0 || value?.error)) throw new Error(`herdr-app ${args.join(' ').slice(0, 160)}: ${value?.error ?? `exit ${result.status}`}`);
  return value;
}
export const appDo = (w, action, params = {}, opts) => app(w, ['do', action, JSON.stringify(params)], opts);

/** Starts the App (a window on the Windows desktop) and waits until its control socket answers. */
export async function startApp(w, { timeoutMs = 60_000 } = {}) {
  const log = join(w.logs, 'app.log');
  const out = (await import('node:fs')).openSync(log, 'a');
  const child = spawn(w.o.appExe, [], { env: appEnvironment(w), detached: true, stdio: ['ignore', out, out] });
  child.unref();
  const begin = Date.now();
  while (Date.now() - begin < timeoutMs) {
    const status = app(w, ['status'], { allowFail: true, timeout: 10_000 });
    if (status && !status.error && status.pid) { w.appPid = status.pid; return status; }
    await sleep(500);
  }
  throw new Error(`the App did not answer within ${timeoutMs / 1000}s; see ${log}`);
}

/**
 * A screenshot of the App's window only (the desktop is shared with other work, so the rest of it is never kept). The window
 * must be on top to be seen whole. Never throws.
 */
export function screenshot(w, file) {
  try {
    // Off unless asked for: the desktop is shared, and a window can be covered by another team's window.
    if (!w.appPid || process.env.HARNESS_SCREENSHOTS !== '1') return null;
    const target = winPath(file);
    const script = [
      'Add-Type -AssemblyName System.Drawing',
      "Add-Type -TypeDefinition @'",
      'using System; using System.Runtime.InteropServices;',
      'public class WinRect {',
      '  [StructLayout(LayoutKind.Sequential)] public struct RECT { public int L, T, R, B; }',
      '  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);',
      '}',
      "'@",
      `$p = Get-Process -Id ${w.appPid} -ErrorAction Stop`,
      '$r = New-Object WinRect+RECT',
      '[void][WinRect]::GetWindowRect($p.MainWindowHandle, [ref]$r)',
      '$wd = $r.R - $r.L; $ht = $r.B - $r.T',
      'if ($wd -lt 10 -or $ht -lt 10) { exit 3 }',
      '$bmp = New-Object System.Drawing.Bitmap $wd, $ht',
      '$g = [System.Drawing.Graphics]::FromImage($bmp)',
      '$g.CopyFromScreen($r.L, $r.T, 0, 0, $bmp.Size)',
      `$bmp.Save('${target}')`,
    ].join('\r\n');
    const scriptFile = join(dirname(file), 'shot.ps1');
    writeFileSync(scriptFile, script);
    spawnSync(`${WINDOWS}/WindowsPowerShell/v1.0/powershell.exe`, ['-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'Bypass', '-File', winPath(scriptFile)], { env: cleanEnvironment(), stdio: 'ignore', timeout: 30_000 });
    return existsSync(file) ? file : null;
  } catch { return null; }
}

/** Kills the App hard (a reboot takes it down without a goodbye). */
export function killApp(w) {
  if (!w.appPid) return;
  spawnSync(`${WINDOWS}/taskkill.exe`, ['/PID', String(w.appPid), '/F'], { stdio: 'ignore', timeout: 20_000 });
  w.appPid = undefined;
}

/** Closes the App the way a person does; kills it when it does not leave. */
export async function closeApp(w) {
  if (!w.appPid) return;
  app(w, ['do', 'window.close'], { allowFail: true, timeout: 20_000 });
  for (let i = 0; i < 20; i++) {
    if (app(w, ['status'], { allowFail: true, timeout: 5_000 }).error) { w.appPid = undefined; return; }
    await sleep(500);
  }
  killApp(w);
}

export { appendFileSync, cpSync };
