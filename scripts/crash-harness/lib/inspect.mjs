// What a terminal runs: the core's record joined with the real process behind it.
import { readFileSync, readlinkSync } from 'node:fs';
import { basename } from 'node:path';
import { hc } from './sandbox.mjs';

const SHELLS = new Set(['bash', 'sh', 'zsh', 'fish', 'dash', 'nu']);

function cmdline(pid) {
  try { return readFileSync(`/proc/${pid}/cmdline`, 'utf8').split('\0').filter(Boolean); } catch { return undefined; }
}
function cwdOf(pid) {
  try { return readlinkSync(`/proc/${pid}/cwd`); } catch { return undefined; }
}

/** What kind of program a command line is: pi (any cli.js / pi entry), shell, gui-stand-in or something else. */
export function classify(argv = []) {
  if (!argv.length) return 'none';
  if (argv.some(arg => /\/(pi-coding-agent\/dist\/bundle\/cli\.js|bin\/pi)$/.test(arg) || basename(arg) === 'pi')) return 'pi';
  if (argv.some(arg => basename(arg) === 'gui-v2-pane.mjs')) return 'gui-v2-stand-in';
  if (argv.some(arg => basename(arg) === 'rpc-pane-runtime.ts')) return 'gui-v2-runtime';
  if (SHELLS.has(basename(argv[0]).replace(/^-/, ''))) return 'shell';
  return 'other';
}

function option(argv, name) {
  const at = argv.indexOf(name);
  return at >= 0 ? argv[at + 1] : undefined;
}

/** One terminal as it is now. Never throws: a terminal that cannot be read reports `error`. */
export async function snapshot(w, ref, name = ref) {
  const t = await hc(w, ['get', ref, '--json'], { allowFail: true, timeout: 15_000 });
  if (t.error) return { name, error: t.error };
  const argv = (t.pid && cmdline(t.pid)) || t.argv || [];
  const foreground = t.foreground?.argv ?? [];
  const kind = classify(argv) !== 'shell' ? classify(argv) : classify(foreground) === 'pi' ? 'pi-in-shell' : 'shell';
  const piArgv = kind === 'pi' ? argv : kind === 'pi-in-shell' ? foreground : [];
  return {
    name, recordName: t.name ?? null, address: t.address, state: t.state, reason: t.reason, pid: t.pid, kind, argv: argv.slice(0, 12),
    // The session a Pi runs on: its own --session, else the one its recovery command names (a fresh launch has none yet).
    session: option(piArgv, '--session') ?? (kind === 'pi' || kind === 'pi-in-shell' ? option(t.recover ?? [], '--session') : undefined), cwd: (t.pid && cwdOf(t.pid)) ?? t.cwd, recordCwd: t.cwd,
    status: t.status?.state ?? null, turn: t.turn, restartable: t.restartable, parent: t.parent, keep: t.keep,
    recover: t.recover ?? null, recoverSession: option(t.recover ?? [], '--session'),
    labels: t.labels ?? {}, wakeError: t.wake_error ?? null, exitCode: t.exit_code ?? null,
  };
}

/** The verdict for one terminal against what it was before the fault. */
export function verdict(before, after) {
  if (after.error) return 'gone';
  if (after.state !== 'live') return 'gone';
  // `herdr.pi` is Pi's own report (pid, socket, token): it changes with every Pi process by design.
  const sameLabels = Object.entries(before.labels).every(([key, value]) => key === 'herdr.pi' || after.labels[key] === value);
  const where = after.cwd === before.cwd && sameLabels && after.parent === before.parent;
  if (after.kind === 'pi' || after.kind === 'pi-in-shell') {
    if (after.session !== before.session) return 'pi-other-session';
    return where ? 'pi-same-session' : 'pi-moved';
  }
  if (after.kind === 'shell') return 'bash';
  return `other:${after.kind}`;
}
