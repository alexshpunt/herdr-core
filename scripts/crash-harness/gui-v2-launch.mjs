#!/usr/bin/env node
// The program of a GUI v2 terminal in the harness: what the App's switch to GUI v2 does, without the App.
//
// 1. A real Pi (print mode, fake provider) makes the first turn, so the session file is what Pi writes.
// 2. Stereo View's `stageRpcPane` writes the recovery plan and returns the recovery record.
// 3. The record goes to the Core through `keepRecovery`, the call the runtime itself uses to re-arm.
// 4. `start()` replaces this process with the pane broker, which runs Pi in RPC mode and publishes the GUI v2 labels.
//
// Argument: one JSON object {stereo, piCli, hc, name, depth, sessionFile, env}. `env` holds the variables a running Pi has
// (agent dir, offline, telemetry); the terminal's own Core record does not.
import { execFileSync, spawnSync } from 'node:child_process';
import { randomBytes } from 'node:crypto';
import { existsSync, mkdirSync, readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { pathToFileURL } from 'node:url';

const config = JSON.parse(process.argv[2] ?? '{}');
Object.assign(process.env, config.env);
const flags = ['--herdr-workflow-model', 'fake/fake-1', '--herdr-workflow-thinking', 'off', '--herdr-depth', String(config.depth)];

mkdirSync(dirname(config.sessionFile), { recursive: true });
if (!existsSync(config.sessionFile)) {
  const first = spawnSync(process.execPath, [config.piCli, '-p', `Hello from the harness to ${config.name}`, '--session', config.sessionFile,
    '--model', 'fake/fake-1', '--thinking', 'off', ...flags], { env: process.env, encoding: 'utf8', timeout: 120_000 });
  if (first.status !== 0) { console.error(`GUI v2 stand-in: the first turn failed: ${String(first.stderr).slice(-300)}`); process.exit(1); }
}
const lines = readFileSync(config.sessionFile, 'utf8').split('\n').filter(Boolean).map(line => JSON.parse(line));
const sessionId = lines[0].id;
const leafId = lines.at(-1).id ?? null;

const runtime = await import(pathToFileURL(join(config.stereo, 'src', 'rpc-pane-runtime.ts')).href);
const keep = await import(pathToFileURL(join(config.stereo, 'src', 'rpc-pane-keep.ts')).href).catch(() => undefined);
const staged = runtime.stageRpcPane({ sessionId, sessionFile: config.sessionFile, leafId, model: 'fake/fake-1', thinking: 'off', entry: config.piCli,
  args: ['--session', config.sessionFile, ...flags, '--model', 'fake/fake-1', '--thinking', 'off'] },
process.env.PI_CODING_AGENT_DIR, config.hc, 'tui', randomBytes(16).toString('hex'));
// The App installs the command with the input fence; the stand-in has no fence. A Stereo View with the recovery record
// uses the call the runtime itself re-arms with; an older one (to compare against) gets the argv through `hc keep`.
if (keep && staged.record) await keep.keepRecovery(keep.socketCore(process.env.HC_TERMINAL_SOCKET), process.env.HC_TERMINAL_ID, staged.record);
else execFileSync(config.hc, ['keep', process.env.HC_TERMINAL_ID, '--json', '--', ...staged.recover], { stdio: 'ignore' });
staged.start();
