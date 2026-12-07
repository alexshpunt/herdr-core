#!/usr/bin/env node
// Runs `hc` inside a case's sandbox, for looking at a case while it runs or after it stopped.
// Usage: hc-in.mjs <sandbox-root> <hc args...>   (the sandbox's own session and marker are read from its core state)
import { readdirSync } from 'node:fs';
import { join } from 'node:path';
import { execFileSync } from 'node:child_process';
import { coreEnvironment } from './lib/sandbox.mjs';

const [root, ...args] = process.argv.slice(2);
const state = join(root, 'xdg/state/herdr-core');
const session = readdirSync(state)[0];
const w = { id: root.split('/').pop(), root, home: join(root, 'home'), run: join(root, 'run'), bin: join(root, 'bin'), agent: join(root, 'agent'),
  hc: join(root, 'bin/hc'), session, xdg: { config: join(root, 'xdg/config'), state: join(root, 'xdg/state'), data: join(root, 'xdg/data'), cache: join(root, 'xdg/cache') } };
process.stdout.write(execFileSync(w.hc, args, { env: coreEnvironment(w), encoding: 'utf8', input: '', timeout: 30_000 }));
