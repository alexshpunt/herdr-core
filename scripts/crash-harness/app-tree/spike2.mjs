// Temporary: Core and Pi with the packages, no App.
import { startFakeProvider } from '../fake-openai.mjs';
import { createRuntime, hc, sleep, powerOffWsl } from './lib/stand.mjs';

const o = { stand: '/home/user/dev/lpt2251', work: '/home/user/dev/lpt2251/run', winWork: '/mnt/c/Users/user/dev/lpt2251/run', distro: 'Ubuntu',
  appExe: '/mnt/c/Users/user/dev/lpt2251/app/herdr-app/herdr-app.exe' };
const id = process.argv[2] ?? 's3';
const provider = await startFakeProvider({ log: `${o.work}/${id}.provider.jsonl` });
const w = createRuntime(id, o, { providerPort: provider.port });
try {
  await hc(w, ['server', 'start']);
  const out = await hc(w, ['run', '--bg', '--keep', '--name', 'p1', '--cwd', w.proj, '--', 'pi', '--model', 'fake/fake-1']);
  console.log('run', JSON.stringify(out));
  await sleep(15000);
  console.log(await hc(w, ['read', 'p1'], { allowFail: true }));
  await hc(w, ['send', 'p1', 'hello'], { allowFail: true });
  await sleep(8000);
  console.log(await hc(w, ['read', 'p1'], { allowFail: true }));
  console.log(JSON.stringify(await hc(w, ['get', 'p1', '--json'], { allowFail: true })).slice(0, 3000));
} finally {
  await powerOffWsl(w);
  await provider.close();
}
