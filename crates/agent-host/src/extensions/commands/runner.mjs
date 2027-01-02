// Runs the extensions that add commands to `circus`, all in this one process. The agent host starts it and talks to it in
// lines of JSON. The first line has the extensions, and each other line has an ID and wants an answer.
import { AsyncLocalStorage } from "node:async_hooks";
import { spawn } from "node:child_process";
import { request } from "node:http";
import { dirname, isAbsolute, sep } from "node:path";
import { createInterface } from "node:readline";
import { pathToFileURL } from "node:url";
import { parseArgs } from "node:util";

import { decisions } from "./decisions.mjs";
import { refusal } from "./json-files.mjs";
import { keysOf } from "./keys.mjs";
import { createLineProcess } from "./line-process.mjs";

const exit = process.exit.bind(process);
const print = process.stdout.write.bind(process.stdout);
const tell = (message) => print(`${JSON.stringify(message)}\n`);

// The output belongs to the host. What an extension prints goes to the log of the host.
process.stdout.write = process.stderr.write.bind(process.stderr);
process.exit = () => {
  throw new Error("An extension cannot call process.exit: all extensions run in this process");
};

/** The name of the extension whose code runs. */
const running = new AsyncLocalStorage();
const commands = [];
/** What the host can ask, by the name of the extension and of the question. No command of circus shows it. */
const answers = new Map();
/** Who hears what happens in a chat, in the order of the extensions. */
const listeners = [];
/** Who can pick the records of the memory for a message, at most one for each extension. */
const pickers = [];
/** What the host can stop, by the ID of its question. */
const stops = new Map();
let extensions = [];

const textOf = (error) => (error instanceof Error ? error.message || error.name : String(error));

/** Nobody waits for the code that failed, so the state of the process is unknown now. */
process.on("uncaughtException", (error) => {
  const stack = String(error?.stack);
  const byStack = () => extensions.find(({ main }) => stack.includes(dirname(main) + sep))?.name;
  const extension = running.getStore() ?? byStack();
  console.error(error);
  if (extension) print(`${JSON.stringify({ crashed: { extension, message: textOf(error) } })}\n`, () => exit(1));
  else exit(1);
});

/** Splits `agents last <t>` into the words of the command and its arguments. */
function parseUsage(usage) {
  const parts = usage.trim().split(/\s+/);
  const first = parts.findIndex((part) => /^[<[]/.test(part));
  const words = first < 0 ? parts : parts.slice(0, first);
  const positionals = (first < 0 ? [] : parts.slice(first)).map((part, at, all) => {
    const [, open, name, many, close] = /^([<[])([a-z][a-z0-9-]*)(\.\.\.)?([>\]])$/.exec(part) ?? [];
    if (!name || (open === "<") !== (close === ">")) throw new Error(`${part} in "${usage}" is not <name> or [name]`);
    if (many && at < all.length - 1) throw new Error(`${part} in "${usage}" must be the last argument`);
    return { name, required: open === "<", many: Boolean(many) };
  });
  if (!words.length || !words.every((word) => /^[a-z0-9][a-z0-9-]*$/.test(word))) {
    throw new Error(`"${usage}" does not begin with the words of a command`);
  }
  const gap = positionals.findIndex(({ required }) => !required);
  if (gap >= 0 && positionals.slice(gap).some(({ required }) => required)) {
    throw new Error(`"${usage}" has a required argument after an optional one`);
  }
  return { words, positionals };
}

/** The options that every command of circus has. They do not come here. */
const COMMON = {
  json: { description: "JSON output even in a terminal" },
  help: { description: "Print help" },
};

function helpOf({ words, usage, description, options }) {
  const rows = Object.entries({ ...options, ...COMMON }).map(([name, option]) => [
    `--${name}${option.value ? ` <${option.value}>` : ""}`,
    option.description ?? "",
  ]);
  const width = Math.max(...rows.map(([flag]) => flag.length));
  const list = rows.map(([flag, text]) => `  ${flag.padEnd(width)}  ${text}`.trimEnd());
  const after = usage.trim().split(/\s+/).slice(words.length);
  const line = ["circus", ...words, "[OPTIONS]", ...after].join(" ");
  return `${description}\n\nUsage: ${line}\n\nOptions:\n${list.join("\n")}\n`;
}

function addCommand(extension, usage, { description, options = {}, run }) {
  if (typeof description !== "string" || !description) throw new Error(`"${usage}" has no description`);
  if (typeof run !== "function") throw new Error(`"${usage}" has no function run`);
  const { words, positionals } = parseUsage(usage);
  const names = [...positionals.map(({ name }) => name), ...Object.keys(options)];
  const common = Object.keys(options).find((name) => Object.hasOwn(COMMON, name));
  if (common) throw new Error(`"${usage}" cannot have an option of its own with the name ${common}`);
  const twice = names.find((name, at) => names.indexOf(name) < at);
  if (twice) throw new Error(`"${usage}" has two arguments with the name ${twice}`);
  const other = commands.find((command) => command.words.join(" ") === words.join(" "));
  if (other) throw new Error(`the extension ${other.extension} already has the command circus ${words.join(" ")}`);
  const help = helpOf({ words, usage, description, options });
  commands.push({ extension, usage: usage.trim(), words, description, help, positionals, options, run });
}

function addProgram(extension, usage, { description, start }) {
  if (typeof start !== "function") throw new Error(`"${usage}" has no function start`);
  if (parseUsage(usage).positionals.length) throw new Error(`"${usage}" has arguments, but its program reads them`);
  addCommand(extension, usage, { description, run: start });
  const help = `${description}\n\nUsage: circus ${usage} [ARGS]...\n\nThe program reads its arguments itself.\n`;
  Object.assign(commands.at(-1), { isProgram: true, help });
}

/** The arguments and options of a call by their names. */
function readArguments({ words, positionals, options }, argv) {
  const wanted = Object.entries(options).map(([name, { value, multiple = false }]) => [
    name,
    { type: value ? "string" : "boolean", multiple },
  ]);
  const hint = `see \`circus ${words.join(" ")} --help\``;
  let parsed;
  try {
    parsed = parseArgs({ args: argv, options: Object.fromEntries(wanted), allowPositionals: true });
  } catch (error) {
    throw refusal("usage", textOf(error), hint);
  }

  const rest = parsed.positionals;
  const values = { ...parsed.values };
  for (const { name, required, many } of positionals) {
    if (required && !rest.length) throw refusal("usage", `<${name}> is missing`, hint);
    if (many) values[name] = rest.splice(0);
    else if (rest.length) values[name] = rest.shift();
  }
  if (rest.length) throw refusal("usage", `unexpected argument "${rest[0]}"`, hint);
  return values;
}

/** What a command returned, for people and for programs. */
function readResult(result) {
  if (result === undefined) return { text: "", json: null };
  if (typeof result === "string") return { text: result, json: { text: result } };
  if (typeof result?.text !== "string") throw new Error("run must return a text or an object with a text");
  return { text: result.text, json: result.json ?? { text: result.text } };
}

/** What `circus` needs to start a program. */
function readProgram({ file, args = [], env = {} } = {}) {
  if (typeof file !== "string" || !isAbsolute(file)) throw new Error("start must return a file with its full path");
  const texts = [...args, ...Object.values(env)];
  if (!texts.every((text) => typeof text === "string")) throw new Error("args and env of a program must be texts");
  return { file, args, env };
}

/** Calls a method of Circus Core. `circus schema` lists them. */
async function call(program, method, params = {}) {
  const output = await new Promise((resolve, reject) => {
    const child = spawn(program, ["connect"], { stdio: ["pipe", "pipe", "inherit"] });
    let output = "";
    child.stdout.setEncoding("utf8").on("data", (part) => (output += part));
    child.on("error", reject);
    // A core that ended does not read, and then there is no answer either.
    child.stdin.on("error", () => {});
    child.on("close", () => resolve(output));
    child.stdin.end(`${JSON.stringify({ id: 1, method, params })}\n`);
  });
  if (!output) throw refusal("unavailable", `Circus Core gave no answer to ${method}`);
  const { result, error } = JSON.parse(output.split("\n", 1)[0]);
  if (error) throw refusal(error.data?.kind ?? "internal", error.message, error.data?.hint);
  return result;
}

/** An agent can run its commands in terminals of their own, below its terminal. */
const MAX_DEPTH = 8;
/** The address of a terminal on this machine. */
const LOCAL = /^t[0-9a-z]+$/;

/** The terminal of the agent that runs a command: the terminal of the command itself, or one above it. */
async function ownAgent(program, terminal) {
  let next = terminal;
  for (let depth = 0; next && depth < MAX_DEPTH; depth += 1) {
    let found;
    try {
      found = await call(program, "terminal.get", { terminal: next });
    } catch (error) {
      if (error.kind === "not_found") return null;
      throw error;
    }
    // A terminal has a status if an agent runs in it.
    if (found.status) return next;
    // An agent on another machine has its chat there.
    next = found.parent && LOCAL.test(found.parent) ? found.parent : null;
  }
  return null;
}

/** Asks the agent host over HTTP. The README of the host lists the paths. */
async function ask(socketPath, method, path, body) {
  const { status, type, text } = await new Promise((resolve, reject) => {
    const headers = { "content-type": "application/json" };
    const asked = request({ socketPath, method, path, headers }, (answer) => {
      let text = "";
      answer.setEncoding("utf8").on("data", (part) => (text += part));
      answer.on("error", reject);
      answer.on("end", () => resolve({ status: answer.statusCode, type: answer.headers["content-type"], text }));
    });
    asked.on("error", reject);
    asked.end(body === undefined ? undefined : JSON.stringify(body));
  });
  if (status >= 300) {
    throw Object.assign(refusal(status < 500 ? "invalid_params" : "unavailable", text), { status });
  }
  return type?.startsWith("application/json") ? JSON.parse(text) : text;
}

/** The chat of the agent that runs a command. An agent that somebody started by hand has none. */
async function ownChat({ core, host }, terminal) {
  const own = await ownAgent(core, terminal);
  if (!own) return null;
  try {
    const { agent, session } = await ask(host, "GET", `/terminals/${encodeURIComponent(own)}/chat`);
    return { agent, session };
  } catch (error) {
    if (error.status === 404) return null;
    throw error;
  }
}

/** Runs the command of any extension for another one, which then needs no copy of its texts. */
async function runCommand(argv, context) {
  const command = commands
    .filter(({ words }) => words.every((word, at) => argv[at] === word))
    .sort((one, other) => other.words.length - one.words.length)[0];
  if (!command) throw refusal("not_found", `no extension has the command circus ${argv.join(" ")}`);
  if (command.isProgram) throw refusal("invalid_params", `circus ${command.words.join(" ")} starts a program`);
  const values = readArguments(command, argv.slice(command.words.length));
  return readResult(await running.run(command.extension, () => command.run(values, context)));
}

/** What a picker can do with the settings of the user. */
const USES = ["strictness", "wishes"];

function addRecordPicker(extension, { name, description = "", uses = [], pick } = {}) {
  if (typeof name !== "string" || !name.trim()) throw new Error("a record picker needs a name");
  if (typeof pick !== "function") throw new Error(`the record picker "${name}" needs a function pick`);
  const unknown = uses.find((use) => !USES.includes(use));
  if (unknown !== undefined) throw new Error(`a record picker can use ${USES.join(" and ")}, not ${unknown}`);
  if (pickers.some((picker) => picker.extension === extension)) throw new Error("an extension has only one record picker");
  pickers.push({ extension, name, description, uses, pick });
}

/** The records that a picker chose, the best first. Each is an ID, or an ID with a score. */
function readPicked(picked, records) {
  if (!Array.isArray(picked)) throw new Error("pick must return a list of IDs");
  const known = new Set(records.map(({ id }) => id));
  return picked.map((one) => {
    const { id, score = null } = typeof one === "object" && one ? one : { id: one };
    if (!known.has(id)) throw new Error(`pick returned ${JSON.stringify(id)}, which is not the ID of a record that it got`);
    if (score !== null && !(score >= 0 && score <= 1)) throw new Error(`the score of ${id} is not between 0 and 1`);
    return { id, score };
  });
}

async function load({ name, main }, reach) {
  const { core: program, host } = reach;
  tell({ loading: name });
  try {
    await running.run(name, async () => {
      const module = await import(pathToFileURL(main).href);
      if (typeof module.default !== "function") throw new Error("it has no default export that is a function");
      await module.default({
        addCommand: (usage, command) => addCommand(name, usage, command),
        addProgram: (usage, program) => addProgram(name, usage, program),
        call: (method, params) => call(program, method, params),
        host: (method, path, body) => ask(host, method, path, body),
        ownAgent: ({ terminal }) => ownAgent(program, terminal),
        ownChat: ({ terminal }) => ownChat(reach, terminal),
        run: runCommand,
        answer: (question, run) => answers.set(`${name}/${question}`, run),
        addRecordPicker: (picker) => addRecordPicker(name, picker),
        on: (event, hear) => listeners.push({ extension: name, event, hear }),
        keys: keysOf(name),
        decisions,
        createLineProcess,
      });
    });
  } catch (error) {
    for (const all of [commands, listeners, pickers]) {
      for (let at = all.length - 1; at >= 0; at -= 1) {
        if (all[at].extension === name) all.splice(at, 1);
      }
    }
    console.error(error);
    const isOld = error?.code === "ERR_UNKNOWN_FILE_EXTENSION" && !process.features.typescript;
    const old = `Node.js ${process.version} cannot run TypeScript: install Node.js 22.18 or later`;
    tell({ failed: { extension: name, message: isOld ? old : textOf(error) } });
  }
}

async function start({ extensions: wanted, ...reach }) {
  extensions = wanted;
  // One after the other, so that the host knows which one hangs.
  for (const extension of extensions) await load(extension, reach);
  const facts = ({ extension, words, usage, description, help, isProgram = false }) => ({
    ...{ extension, words, usage, description, help },
    is_program: isProgram,
  });
  tell({ ready: { commands: commands.map(facts), pickers: pickers.map(({ pick, ...picker }) => picker) } });
}

/** A line with a command runs it. One without only asks whether this process still works. */
async function answer({ id, command: words, argv, context, question, picker, params, stop }) {
  if (stop) return stops.get(id)?.abort();
  if (picker) return answerWith(id, picker, (signal) => pickRecords(picker, params, signal));
  if (question?.startsWith("on/")) return tellListeners(id, question.slice("on/".length), params);
  if (question) return answerHost(id, question, params);
  if (!words) return tell({ answer: { id, done: { text: "", json: null } } });
  const command = commands.find((known) => known.words.join(" ") === words.join(" "));
  await tellOutcome(id, command.extension, async () =>
    command.isProgram
      ? { program: readProgram(await command.run(context)) }
      : { done: readResult(await command.run(readArguments(command, argv), context)) },
  );
}

/** Each listener can answer with what the agent should read. One that fails does not stop the others. */
async function tellListeners(id, event, params) {
  const said = [];
  for (const { extension, hear } of listeners.filter((listener) => listener.event === event)) {
    try {
      const answer = await running.run(extension, () => hear(params));
      if (answer) said.push({ from: answer.from ?? extension, text: answer.text });
    } catch (error) {
      console.error(`the extension ${extension} failed at ${event}:`, error);
    }
  }
  tell({ answer: { id, done: { text: "", json: said } } });
}

async function answerHost(id, question, params) {
  const [extension] = question.split("/");
  await answerWith(id, extension, (signal) => {
    const run = answers.get(question);
    if (!run) throw refusal("unavailable", `the extension ${extension} is off`);
    return run(params, signal);
  });
}

async function pickRecords(extension, params, signal) {
  const { pick } = pickers.find((picker) => picker.extension === extension);
  return { records: readPicked(await pick(params, { signal }), params.records) };
}

/** The host can stop this. */
async function answerWith(id, extension, run) {
  const stop = new AbortController();
  stops.set(id, stop);
  await tellOutcome(id, extension, async () => ({ done: { text: "", json: (await run(stop.signal)) ?? null } }));
  stops.delete(id);
}

async function tellOutcome(id, extension, run) {
  try {
    tell({ answer: { id, ...(await running.run(extension, run)) } });
  } catch (error) {
    if (typeof error?.kind === "string") {
      return tell({ answer: { id, failed: { kind: error.kind, message: textOf(error), hint: error.hint ?? "" } } });
    }
    console.error(error);
    const message = `the extension ${extension} failed: ${textOf(error)}`;
    tell({ answer: { id, failed: { kind: "extension_failed", message, hint: "" } } });
  }
}

let isFirst = true;
createInterface({ input: process.stdin })
  .on("line", (line) => {
    const message = JSON.parse(line);
    if (isFirst) start(message);
    else answer(message);
    isFirst = false;
  })
  // The host ended, or it has a newer process.
  .on("close", () => exit(0));
