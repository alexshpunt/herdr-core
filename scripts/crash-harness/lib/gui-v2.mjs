// GUI v2 terminals: a Stereo View checkout (`--stereo`) provides the real pane runtime (`src/rpc-pane-runtime.ts`), and
// `gui-v2-launch.mjs` stands in for the App's mode switch. What it does not replace: Pi, the Pi RPC child, the pane
// broker, the recovery plan and the `recover` command are the real ones. The model is the fake provider.
import { existsSync, readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { hc, launcherEnvironment } from './sandbox.mjs';
import { depthOf } from './fleet.mjs';

const LAUNCHER = join(dirname(fileURLToPath(import.meta.url)), '..', 'gui-v2-launch.mjs');
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));

/** The variables a GUI v2 terminal's own Core record holds: the App's, without Pi's. Pi's come from the launcher itself. */
const APP_VARIABLES = ['PATH', 'HC_BIN', 'HARNESS_ID'];
/** The variables a running Pi has. The runtime stores the allow-listed ones in its plan and restores them after a loss. */
const PI_VARIABLES = ['PI_CODING_AGENT_DIR', 'PI_OFFLINE', 'PI_SKIP_VERSION_CHECK', 'PI_TELEMETRY'];

export async function prepareGui(w, o) {
  if (!o.stereo) return undefined;
  const runtime = join(o.stereo, 'src', 'rpc-pane-runtime.ts');
  if (!existsSync(runtime)) throw new Error(`--stereo ${o.stereo} has no src/rpc-pane-runtime.ts`);
  if (!existsSync(join(o.stereo, 'node_modules'))) throw new Error(`--stereo ${o.stereo} has no node_modules: run npm ci there`);
  if (!existsSync(join(w.agent, 'extensions', 'pi-agent-paste'))) throw new Error('GUI v2 needs the Paste Composer in the agent dir: pass --paste <pi-agent-paste checkout>');
  return {
    runtime,
    /** The program and the Core-side environment of one GUI v2 terminal. */
    launcher(w, spec) {
      const all = launcherEnvironment(w);
      const config = {
        stereo: o.stereo, piCli: w.piCli, hc: w.hc, name: spec.name, depth: depthOf(spec),
        sessionFile: join(w.root, 'gui-sessions', `${spec.name}.jsonl`),
        env: Object.fromEntries(PI_VARIABLES.map(name => [name, all[name]])),
      };
      return { program: [process.execPath, LAUNCHER, JSON.stringify(config)], env: Object.fromEntries(APP_VARIABLES.map(name => [name, all[name]])) };
    },
    /** Waits until every GUI v2 terminal shows GUI v2: the route and view labels, and a Pi RPC child behind them. */
    async afterArmed(w, layout, { timeoutMs = 90_000 } = {}) {
      const begin = Date.now();
      const pending = new Set(layout.filter(spec => spec.mode === 'gui').map(spec => spec.name));
      while (pending.size && Date.now() - begin < timeoutMs) {
        for (const name of [...pending]) {
          const record = await hc(w, ['get', name, '--json'], { allowFail: true });
          if (record.labels?.['herdr.view'] === 'gui-v2' && record.labels['herdr.rpc']) pending.delete(name);
        }
        if (pending.size) await sleep(500);
      }
      if (pending.size) throw new Error(`GUI v2 did not start for ${[...pending].join(', ')} within ${timeoutMs / 1000}s`);
    },
    /** What to do to the recovery plan of a GUI v2 terminal so that its GUI start fails at the next recovery. */
    breakStart(record, how) {
      const plan = record.recover?.[3];
      if (record.recover?.[2] !== 'recover' || !plan) throw new Error('not a GUI v2 recovery command');
      if (how === 'missing') return { file: plan, how, action: 'delete' };
      if (how === 'version') {
        const value = JSON.parse(readFileSync(plan, 'utf8'));
        return { file: plan, how, action: 'write', content: JSON.stringify({ ...value, version: 99 }) };
      }
      throw new Error(`unknown way to break a GUI v2 start: ${how}`);
    },
  };
}
