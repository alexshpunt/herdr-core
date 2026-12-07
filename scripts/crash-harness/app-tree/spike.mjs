// Temporary: brings the stand up and prints what the App says.
import { startFakeProvider } from '../fake-openai.mjs';
import { createRuntime, hc, writeAppProfile, installStereoMod, startApp, app, appDo, closeApp, sleep, powerOffWsl } from './lib/stand.mjs';

const o = { stand: '/home/user/dev/lpt2251', work: '/home/user/dev/lpt2251/run', winWork: '/mnt/c/Users/user/dev/lpt2251/run', distro: 'Ubuntu',
  appExe: '/mnt/c/Users/user/dev/lpt2251/app/herdr-app/herdr-app.exe' };
const id = process.argv[2] ?? 's1';
const provider = await startFakeProvider({ log: `${o.work}/${id}.provider.jsonl` });
const w = createRuntime(id, o, { providerPort: provider.port });
try {
  console.log('server start', await hc(w, ['server', 'start']));
  console.log('exec env', String(await hc(w, ['exec', 'env'])).split('\n').filter(l => /^(HOME|PATH|PI_|HC_|XDG)/.test(l)).join(' | '));
  writeAppProfile(w);
  console.log('mod', installStereoMod(w));
  console.log('app', JSON.stringify(await startApp(w)));
  await sleep(3000);
  console.log('ls', JSON.stringify(app(w, ['ls'])).slice(0, 800));
  console.log('workflow.get', JSON.stringify(appDo(w, 'workflow.get')).slice(0, 1500));
  console.log('machine.list', JSON.stringify(appDo(w, 'machine.list')).slice(0, 500));
  if (process.argv[3] === 'hold') await sleep(Number(process.argv[4] ?? 60) * 1000);
} finally {
  await closeApp(w);
  await powerOffWsl(w);
  await provider.close();
}
