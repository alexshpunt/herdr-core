// A scripted OpenAI-compatible chat provider for the crash harness. No network, no credentials:
// it answers every request with a short canned reply and records what it was asked.
//
// Directives in the latest user message:
//   `SLOW:<ms>`            the reply waits that long first, every time (a turn that is still running when the fault hits).
//   `SLOWONCE:<ms>:<key>`  the same, but only the first time this key is seen: the continuation of an interrupted turn
//                          is answered at once.
//   `@@CALL:<base64url JSON>@@`  answers with tool calls instead of text: the JSON is `[{name, arguments}, ...]`. This is how a
//                          scripted conductor starts its managers with the `subagent` tool. Once a tool result follows,
//                          the reply is text again.
// Everything else is answered at once.
import { createServer } from 'node:http';
import { appendFileSync } from 'node:fs';

/** Starts the provider; `log` is a JSON-lines file of requests. Resolves with `{ port, close(), requests }`. */
export function startFakeProvider({ port = 0, log } = {}) {
  const requests = [];
  const seenOnce = new Set();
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
      const last = messages.at(-1);
      // A tool result came back: the scripted calls are done, the answer is text.
      const call = last?.role === 'tool' ? undefined : /@@CALL:([A-Za-z0-9_-]+)@@/.exec(text)?.[1];
      const calls = call ? JSON.parse(Buffer.from(call, 'base64url').toString('utf8')) : [];
      const entry = { at: Date.now(), model: body.model, stream: body.stream === true, messages: messages.length, user: text.slice(0, 2000),
        lastRole: last?.role, calls: calls.map(item => item.name), authorized: Boolean(req.headers.authorization),
        // Every user message of the conversation (cut): a continued turn is found by the message it started from.
        users: messages.filter(message => message.role === 'user').map(message => (typeof message.content === 'string' ? message.content
          : Array.isArray(message.content) ? message.content.map(part => part?.text ?? '').join('') : '').slice(0, 200)) };
      requests.push(entry);
      if (log) appendFileSync(log, JSON.stringify(entry) + '\n');
      const slow = /SLOW:(\d+)/.exec(text);
      if (slow) await new Promise(resolve => setTimeout(resolve, Number(slow[1])));
      const once = /SLOWONCE:(\d+):(\S+)/.exec(text);
      if (once && !seenOnce.has(once[2])) {
        seenOnce.add(once[2]);
        await new Promise(resolve => setTimeout(resolve, Number(once[1])));
      }
      const answer = `Fake reply ${requests.length}: noted.`;
      const base = { id: `chatcmpl-fake-${requests.length}`, object: 'chat.completion.chunk', created: Math.floor(Date.now() / 1000), model: body.model ?? 'fake-1' };
      if (calls.length) {
        const toolCalls = calls.map((item, index) => ({ index, id: `call_fake_${requests.length}_${index}`, type: 'function',
          function: { name: item.name, arguments: JSON.stringify(item.arguments ?? {}) } }));
        if (body.stream) {
          res.writeHead(200, { 'content-type': 'text/event-stream', 'cache-control': 'no-cache' });
          const send = chunk => res.write(`data: ${JSON.stringify({ ...base, ...chunk })}\n\n`);
          send({ choices: [{ index: 0, delta: { role: 'assistant', content: null, tool_calls: toolCalls }, finish_reason: null }] });
          send({ choices: [{ index: 0, delta: {}, finish_reason: 'tool_calls' }] });
          send({ choices: [], usage: { prompt_tokens: 10, completion_tokens: 5, total_tokens: 15 } });
          res.end('data: [DONE]\n\n');
        } else {
          res.writeHead(200, { 'content-type': 'application/json' });
          res.end(JSON.stringify({ ...base, object: 'chat.completion', choices: [{ index: 0, message: { role: 'assistant', content: null, tool_calls: toolCalls }, finish_reason: 'tool_calls' }],
            usage: { prompt_tokens: 10, completion_tokens: 5, total_tokens: 15 } }));
        }
        return;
      }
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
