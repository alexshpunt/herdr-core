// The human-readable summary of an App tree run: one section per case, one row per agent.
import { VOLATILE_LABELS } from '../../lib/inspect.mjs';

const cell = value => String(value ?? '-').replace(/\|/g, '/');
const base = path => (path ? path.split('/').slice(-1)[0].replace(/\.jsonl$/, '').slice(-13) : '-');
const yes = ok => (ok === undefined ? '-' : ok ? 'yes' : '**NO**');

export function markdownReport(results, options) {
  const lines = ['# App tree crash test report', '',
    `Cases: ${options.cases.join(', ')}. Recovery window: ${options.settle} s. Storm: ${options.stormRestarts} restarts, ${options.stormUptime} s apart.`, ''];
  for (const r of results) {
    lines.push(`## ${r.case} (${r.id})`, '');
    if (r.error) { lines.push('**Harness error:**', '', '```', r.error.split('\n').slice(0, 8).join('\n'), '```', ''); }
    if (!r.before) continue;
    lines.push(`App: ${r.app?.version ?? '-'} (isolated profile; update check off). Core ${r.coreVersion}. Isolation: ${r.isolation.ok ? `ok (terminals through the Core: ${r.isolation.wslVariables} variables, no credential; the App process inherits ${r.isolation.windowsVariables} Windows variables, of which ${r.isolation.windowsInherited?.length ?? 0} look sensitive by name: ${(r.isolation.windowsInherited ?? []).join(', ') || 'none'}; values are not read, no terminal sees them)` : r.isolation.problems.join('; ')}.`);
    lines.push(`Fault: ${r.fault?.steps.join(' / ') ?? '-'}. Every agent watched for ${r.waited ?? '-'} s after the fault.`, '');
    lines.push('| agent | mode | parent | before | after | verdict | same session | same folder | same space/tab | name | notice before | notice after |',
      '| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |');
    for (const [name, b] of Object.entries(r.before)) {
      const a = r.after?.[name];
      if (!a) continue;
      const p = r.placementBefore[b.address];
      const q = r.placementAfter?.[b.address];
      const sameLabels = Object.entries(b.labels).every(([k, v]) => VOLATILE_LABELS.has(k) || a.labels?.[k] === v);
      const spec = (r.expected?.[name] ?? '').startsWith('gui') ? 'GUI v2' : 'TUI';
      const parent = name === 'cond' ? '-' : { mgra: 'cond', mgrb: 'cond', exe1: 'mgra', exe2: 'mgra', exe3: 'mgrb' }[name];
      lines.push(`| ${name} (${b.address}) | ${spec} | ${parent} | ${cell(b.kind)} ${base(b.session)} | ${cell(a.kind)} ${base(a.session)} | **${a.verdict}** | ${yes(a.session === b.session)} | ${yes(a.cwd === b.cwd)} | ${yes(p && q && p.space === q.space && p.tab === q.tab)}${sameLabels ? '' : ' (labels differ)'} | ${yes(r.sameNames?.[name])} | ${r.noticesBefore?.[name] ? yes(r.noticesBefore[name].ok) : '-'} | ${r.noticesAfter?.[name] ? yes(r.noticesAfter[name].ok) : '-'} |`);
    }
    lines.push('');
    const mid = Object.entries(r.midTurn ?? {});
    if (mid.length) {
      lines.push('Interrupted turns (in the middle of a turn when the fault came): ' + mid.map(([name, m]) => `**${name}** ${m.ok ? (m.survived ? `not interrupted (the program survived), status ${m.finalStatus}` : m.continued ? `continued (${m.continuedRequests} request(s) after the fault), status ${m.finalStatus}` : 'NOT continued') : `not started (${m.reason})`}`).join('; '), '');
    }
    if (r.continuePrompts) {
      lines.push('"Turn cut off" prompts received (expected): ' + Object.keys(r.continuePrompts).map(name => `${name} ${r.continuePrompts[name]} (${r.continueExpected[name]})`).join(', '), '');
    }
    if (r.stagger) {
      lines.push(`Relaunch order (last attempt of each terminal): ${r.stagger.order.join(' → ') || '-'}; gaps ${r.stagger.gapsMs.join(', ') || '-'} ms. Terminals with a Core parent: ${r.stagger.coreParents} of ${r.stagger.rows.length}${r.stagger.complete ? '' : '; not judged (several passes or no attempt)'}.`, '');
    }
    const gui = Object.entries(r.after ?? {}).filter(([name]) => r.before[name].kind === 'gui-v2-runtime');
    if (gui.length) {
      lines.push('GUI v2 panes: ' + gui.map(([name, a]) => `**${name}** ${a.verdict}, view \`${a.labels?.['herdr.view'] ?? '-'}\`, restored: ${a.gui?.restored?.join(', ') || 'none'}`).join('; '), '');
    }
    lines.push(r.failures?.length ? `**Result: FAIL** — ${r.failures.join('; ')}` : r.error ? '**Result: ERROR**' : '**Result: PASS**', '');
    const lost = Object.entries(r.after ?? {}).filter(([name, a]) => a.verdict !== r.expected[name]);
    for (const [name, a] of lost) {
      lines.push(`- **${name}** → ${a.verdict}: ${(r.timeline[name] ?? []).map(step => `t+${step.t}s ${step.key}`).join(' → ')}`, '  ```', ...(a.screen ?? []).slice(-4).map(line => '  ' + line.slice(0, 160)), '  ```');
    }
    if (lost.length) lines.push('');
  }
  return lines.join('\n');
}
