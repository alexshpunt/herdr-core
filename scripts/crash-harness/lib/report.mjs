// The human-readable summary of a harness run: one table per case, one row per terminal.
import { VOLATILE_LABELS } from './inspect.mjs';
const cell = value => String(value ?? '-').replace(/\|/g, '/');
const base = path => (path ? path.split('/').slice(-1)[0].replace(/\.jsonl$/, '').slice(-13) : '-');

export function markdownReport(results, options) {
  const lines = ['# Crash harness report', '',
    `Cases: ${options.cases.join(', ')}. Core: \`${options.core}\`. Pi start delay: ${options.startDelay}s. Storm: ${options.stormRestarts} restarts, ${options.stormUptime}s apart.`, ''];
  for (const r of results) {
    lines.push(`## ${r.case} (${r.id})`, '');
    if (r.error) { lines.push('**Harness error:**', '', '```', r.error.split('\n').slice(0, 6).join('\n'), '```', ''); continue; }
    lines.push(`Isolation: ${r.isolation.ok ? 'ok' : r.isolation.problems.join('; ')}. GUI v2: ${r.guiV2.real ? 'real Stereo View runtime' : r.guiV2.note}. Core ${r.coreVersion}.`);
    lines.push(`Fault: ${r.fault.steps.join(' / ')}. Watched ${r.waited}s.`, '');
    lines.push('| terminal | mode | before | after | verdict | same session | same folder | same tab/space | name | parent | armed again | child report | exit note |',
      '| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |');
    for (const [name, b] of Object.entries(r.before)) {
      const a = r.after[name];
      const sameLabels = Object.entries(b.labels).every(([k, v]) => VOLATILE_LABELS.has(k) || a.labels?.[k] === v);
      const notice = r.noticesAfter[name]?.ok ? 'yes' : r.noticesAfter[name] ? 'no' : '-';
      const exit = r.exitNotices?.[name] ? (r.exitNotices[name].ok ? 'yes' : 'no') : '-';
      lines.push(`| ${name} | ${r.arming[name].asGui ? 'GUI v2' : 'TUI'} | ${cell(b.kind)} ${base(b.session)} | ${cell(a.kind)} ${base(a.session)} | **${a.verdict}** | ${a.session === b.session ? 'yes' : 'no'} | ${a.cwd === b.cwd ? 'yes' : 'no'} | ${sameLabels ? 'yes' : 'no'} | ${a.recordName === b.recordName ? 'kept' : 'lost'} | ${a.parent === b.parent ? 'same' : cell(a.parent)} | ${a.recover?.length ? 'yes' : 'no'} | ${notice} | ${exit} |`);
    }
    lines.push('');
    const mid = Object.entries(r.midTurn ?? {});
    if (mid.length) {
      lines.push('Interrupted turns (the Pi was in the middle of a turn when the fault came): ' + mid.map(([name, m]) => `**${name}** ${m.ok ? (m.survived ? `not interrupted (the program survived), status ${m.finalStatus}` : m.continued ? `continued (${m.continuedRequests} request(s) after the fault), status ${m.finalStatus}` : 'NOT continued') : `not started (${m.reason})`}`).join('; '), '');
    }
    if (r.stagger) {
      lines.push(`Relaunch order (last attempt of each terminal): ${r.stagger.order.join(' → ') || '-'}; gaps ${r.stagger.gapsMs.join(', ') || '-'} ms; parents first: ${r.stagger.complete ? (r.stagger.parentsFirst ? 'yes' : 'NO') : 'not judged (several passes or no attempt: the last attempt of a terminal that was retried is later than its pass)'}.`, '');
    }
    lines.push(r.failures?.length ? `**Result: FAIL** — ${r.failures.join('; ')}` : '**Result: PASS**', '');
    const gui = Object.entries(r.after).filter(([name]) => r.before[name].kind === 'gui-v2-runtime');
    if (gui.length) {
      lines.push('GUI v2 terminals (expected: ' + [...new Set(gui.map(([name]) => r.expected[name]))].join(', ') + '):', '');
      for (const [name, a] of gui) {
        lines.push(`- **${name}** → ${a.verdict}; view \`${a.labels?.['herdr.view'] ?? '-'}\`, Pi RPC child ${a.gui?.rpcPid ?? 'none'}; restored launch settings: ${a.gui?.restored?.join(', ') || (a.labels?.['herdr.rpc.error'] ? `none (notice: ${a.labels['herdr.rpc.error'].slice(0, 120)})` : 'none')}`);
      }
      lines.push('');
    }
    const lost = Object.entries(r.after).filter(([name, a]) => a.verdict !== (r.expected?.[name] ?? 'pi-same-session'));
    if (lost.length) {
      lines.push('Lost terminals, last screen lines and how each got there:', '');
      for (const [name, a] of lost) {
        lines.push(`- **${name}** → ${a.verdict}: ${(r.timeline[name] ?? []).map(step => `t+${step.t}s ${step.key}`).join(' → ')}`);
        lines.push('  ```', ...a.screen.slice(-4).map(line => '  ' + line.slice(0, 160)), '  ```');
      }
      lines.push('');
    }
    const arm = Object.entries(r.arming).map(([n, a]) => `${n} ${a.firstArmedMs ?? 'never'}ms`).join(', ');
    lines.push(`Time from launch to a recovery command: ${arm}.`, '');
  }
  return lines.join('\n');
}
