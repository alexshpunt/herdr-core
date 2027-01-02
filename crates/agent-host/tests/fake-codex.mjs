// Speaks ACP v2 like the adapters of Codex and Claude Code: a session lives as long as its process, and a replay leaves
// out the message that is not complete. Like Codex, it ends a turn that waits for a permission when somebody opens the
// session again. The text of a prompt chooses what happens:
//   "away"  one part of the answer, the next one after the file `go-on` appears, then a permission
//   "alone" the same without the permission
//   "exit"  the process ends in the middle of the work
// A prompt during the work waits for its end, and so does the answer. The file `instructions` has the ones of the last
// request that opened a session, and `openings` has all these requests with the variable CODEMODE_CALLS_SOCKET,
// one in each line. The file `prompts` has all prompts, one in each line.
import { appendFileSync, existsSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { setTimeout as sleep } from "node:timers/promises";

const LOOK_AGAIN_MS = 10;
const PERMISSION = 1;
const session = `session-${process.pid}`;
const model = { configId: "model", name: "Model", type: "select", currentValue: "small", options: [{ value: "small", name: "Small" }] };
const setup = { configOptions: [model] };
const messages = [];
let answer;
let call;
let folder;
let works = false;
/** The prompts that wait, by their key. */
const waiting = new Map();
let asks = false;

const send = (message) => console.log(JSON.stringify({ jsonrpc: "2.0", ...message }));
const update = (update) => send({ method: "session/update", params: { sessionId: session, update } });
const say = ({ role, messageId }, text) =>
  update({ sessionUpdate: `${role}_message_chunk`, messageId, content: { type: "text", text } });

function write(text) {
  answer.text += text;
  say(answer, text);
}

function setCall(status) {
  call = { toolCallId: "t1", title: "write", kind: "edit", status };
  update({ sessionUpdate: "tool_call_update", ...call });
}

function tellState() {
  const state = asks ? "requires_action" : "running";
  update({ sessionUpdate: "state_update", ...(works ? { state } : { state: "idle", stopReason: asks ? "cancelled" : "end_turn" }) });
}

async function workAway(thenGoOn) {
  write("One ");
  while (!existsSync(join(folder, "go-on"))) await sleep(LOOK_AGAIN_MS);
  write("two ");
  thenGoOn();
  writeFileSync(join(folder, "went-on"), "");
}

function askPermission() {
  asks = true;
  setCall("in_progress");
  const options = [
    { optionId: "once", kind: "allow_once", name: "Allow once" },
    { optionId: "reject", kind: "reject_once", name: "Reject" },
  ];
  const params = { sessionId: session, title: "write", subject: { type: "tool_call", toolCall: call }, options };
  tellState();
  send({ id: PERMISSION, method: "session/request_permission", params });
}

function finish() {
  setCall("completed");
  write("Done");
  answer.isComplete = true;
  works = false;
  tellState();
  startWaiting();
}

function startWaiting() {
  const starts = [...waiting.values()].map(({ start }) => start);
  waiting.clear();
  for (const start of starts) start();
}

/** Takes a prompt with the same key only once. */
function wait(text, key = Symbol("no key")) {
  if (!waiting.has(key)) {
    const { promise, resolve } = Promise.withResolvers();
    waiting.set(key, { promise, start: () => resolve(take(text)) });
  }
  return waiting.get(key).promise;
}

function take(text) {
  const user = { role: "user", messageId: `u${messages.length}`, text, isComplete: true };
  answer = { role: "agent", messageId: `a${messages.length}`, text: "", isComplete: false };
  messages.push(user, answer);
  update({ sessionUpdate: "user_message", messageId: user.messageId, content: [{ type: "text", text }] });
  works = true;
  tellState();
  if (text === "away") workAway(askPermission);
  if (text === "alone") workAway(finish);
  if (text === "exit") setImmediate(() => process.exit(3));
  return { messageId: user.messageId };
}

function replay() {
  // The agent did not read the request yet when it wrote this.
  if (works) write("more ");
  for (const message of messages.filter(({ isComplete }) => isComplete)) {
    update({ sessionUpdate: `${message.role}_message`, messageId: message.messageId, content: [] });
    say(message, message.text);
  }
  if (call) update({ sessionUpdate: "tool_call_update", ...call });
  update({ sessionUpdate: "replay_complete" });
  tellState();
}

const requests = {
  initialize: () => ({ protocolVersion: 2, capabilities: { session: { systemPrompt: {}, additionalDirectories: {} } }, info: { name: "fake", version: "1" } }),
  "session/list": () => ({ sessions: [] }),
  "session/new": ({ cwd }) => {
    folder = cwd;
    return { sessionId: session, ...setup };
  },
  "session/fork": (params) => requests["session/new"](params),
  "session/resume": ({ cwd, replayFrom }) => {
    folder ??= cwd;
    if (asks) works = false;
    if (replayFrom) replay();
    return setup;
  },
  "session/close": () => ({}),
  "session/delete": () => ({}),
  "session/prompt": ({ prompt, idempotencyKey }) => {
    const [{ text }] = prompt;
    appendFileSync(join(folder, "prompts"), `${JSON.stringify(prompt)}\n`);
    return works ? wait(text, idempotencyKey) : take(text);
  },
};

for await (const line of createInterface({ input: process.stdin })) {
  const { id, method, params, result } = JSON.parse(line);
  // Each request that opens a session has a folder.
  if (params?.cwd) {
    writeFileSync(join(params.cwd, "instructions"), JSON.stringify(params.systemPrompt ?? null));
    const calls = process.env.CODEMODE_CALLS_SOCKET ?? null;
    appendFileSync(join(params.cwd, "openings"), `${JSON.stringify({ method, params, calls })}\n`);
  }
  if (requests[method]) {
    // Another process has another session. All of them can copy or delete one that is on the disk.
    const isKnown = !params?.sessionId || params.sessionId === session || ["session/delete", "session/fork"].includes(method);
    if (!isKnown) send({ id, error: { code: -32002, message: "No such session" } });
    // Without a wait here: the next line can be what the answer needs.
    else Promise.resolve(requests[method](params)).then((result) => send({ id, result }));
  } else if (id === PERMISSION && works && result.outcome.optionId === "once") {
    asks = false;
    finish();
  } else if (method && id !== undefined) {
    // As the adapters do. The host asks Codex to trust its hook, and would wait for the answer.
    send({ id, error: { code: -32601, message: `Method not found: ${method}` } });
  }
}
