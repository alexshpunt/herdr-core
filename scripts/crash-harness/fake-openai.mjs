// A scripted OpenAI-compatible chat provider for the crash harness. No network, no credentials:
// it answers every request with a short canned reply and records what it was asked.
//
// A user message containing `SLOW:<ms>` makes the reply wait that long first (a turn that is still
// running when the fault hits). Everything else is answered at once.
import { createServer } from 'node:http';
import { appendFileSync } from 'node:fs';

/** Starts the provider; `log` is a JSON-lines file of requests. Resolves with `{ port, close(), requests }`. */
export function startFakeProvider({ port = 0, log } = {}) {
  const requests = [];
  const server = createServer((req, res) => {
    const chunks = [];
    req.on('data', chunk => chunks.push(chunk));
    req.on('end', async () => {
      const url = req.url ?? '';
      if (req.method === 'GET' && url.endsWith('/models')) {
        res.writeHead(200, { 'content-type': 'application/json' });
        res.end(JSON.stringify({ object: 'list', data: [{ id: 'fake-1', object: 'model' }] }));
        return;
      }
      if (req.method !== 'POST' || !url.endsWith('/chat/completions')) {
        res.writeHead(404).end();
        return;
      }
      let body = {};
      try { body = JSON.parse(Buffer.concat(chunks).toString('utf8')); } catch { /* answered below */ }
      const messages = Array.isArray(body.messages) ? body.messages : [];
      const user = [...messages].reverse().find(message => message.role === 'user');
      const text = typeof user?.content === 'string'
        ? user.content
        : Array.isArray(user?.content) ? user.content.map(part => part?.text ?? '').join('') : '';
      const entry = { at: Date.now(), model: body.model, stream: body.stream === true, messages: messages.length, user: text.slice(0, 2000),
        authorized: Boolean(req.headers.authorization) };
      requests.push(entry);
      if (log) appendFileSync(log, JSON.stringify(entry) + '\n');
      const slow = /SLOW:(\d+)/.exec(text);
      if (slow) await new Promise(resolve => setTimeout(resolve, Number(slow[1])));
      const answer = `Fake reply ${requests.length}: noted.`;
      const base = { id: `chatcmpl-fake-${requests.length}`, object: 'chat.completion.chunk', created: Math.floor(Date.now() / 1000), model: body.model ?? 'fake-1' };
      if (body.stream) {
        res.writeHead(200, { 'content-type': 'text/event-stream', 'cache-control': 'no-cache' });
        const send = chunk => res.write(`data: ${JSON.stringify({ ...base, ...chunk })}\n\n`);
        send({ choices: [{ index: 0, delta: { role: 'assistant', content: '' }, finish_reason: null }] });
        send({ choices: [{ index: 0, delta: { content: answer }, finish_reason: null }] });
        send({ choices: [{ index: 0, delta: {}, finish_reason: 'stop' }] });
        send({ choices: [], usage: { prompt_tokens: 10, completion_tokens: 5, total_tokens: 15 } });
        res.end('data: [DONE]\n\n');
      } else {
        res.writeHead(200, { 'content-type': 'application/json' });
        res.end(JSON.stringify({ ...base, object: 'chat.completion', choices: [{ index: 0, message: { role: 'assistant', content: answer }, finish_reason: 'stop' }],
          usage: { prompt_tokens: 10, completion_tokens: 5, total_tokens: 15 } }));
      }
    });
  });
  return new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen(port, '127.0.0.1', () => resolve({
      port: server.address().port,
      requests,
      close: () => new Promise(done => { server.closeAllConnections?.(); server.close(done); }),
    }));
  });
}

if (import.meta.url === `file://${process.argv[1]}`) {
  const provider = await startFakeProvider({ port: Number(process.argv[2] ?? 0), log: process.argv[3] });
  console.log(`fake provider on http://127.0.0.1:${provider.port}/v1`);
}
