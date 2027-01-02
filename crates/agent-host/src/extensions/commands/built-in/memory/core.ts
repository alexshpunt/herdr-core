// Memory: what the agents know, for all their chats. The agent host has the records and decides what an agent can
// read and write. Here are only the commands and their texts.
import { readFile } from "node:fs/promises";
import { resolve } from "node:path";

import { type Needs, addRecall } from "./recall.ts";

type Context = { folder: string; terminal: string | null };
type Option = { value?: string; description: string };
type Command<Args> = {
  description: string;
  options: Record<string, Option>;
  run(args: Args, context: Context): Promise<{ text: string; json: object }>;
};
type Core = Needs & {
  addCommand<Args>(usage: string, command: Command<Args>): void;
  host<Result>(method: string, path: string, body?: object): Promise<Result>;
  ownAgent(context: Context): Promise<string | null>;
};
type Brief = {
  id: string;
  project: string;
  catalog: string;
  name: string;
  summary: string;
  kind: string;
  date: string;
};
type Stored = Brief & { version: number };
type Catalog = { project: string; is_own: boolean; name: string; description: string; records: number };
type Listed = { catalogs?: Catalog[]; records?: Brief[]; notes: string[] };
type Found = { records: Brief[]; notes: string[] };
type Chat = string | { chat: string; name: string };
type Link = { id: string; name: string; summary: string };
type Step = { version: number; time: string; what: string; by: Chat; summary: string };
type Shown = Stored & {
  current_version?: number;
  deleted?: boolean;
  text: string;
  page?: number;
  pages?: number;
  from: Chat;
  links: Link[];
  linked_from: Link[];
  history?: Step[];
};
type Models = {
  chosen: string | null;
  models: { id: string; name: string; by: string; isReady: boolean }[];
  local: { state: string; received: number; total: number; reason?: string };
};
type Content = {
  catalog?: string;
  about?: string;
  summary?: string;
  kind?: string;
  date?: string;
  text?: string;
  file?: string;
};

const KINDS = ["fact", "reading", "interpretation", "episode", "decision", "lesson"];
const CONTENT: Record<string, Option> = {
  catalog: { value: "NAME", description: "The catalog. `circus memory ls` shows them, and a new name makes a new one" },
  about: { value: "TEXT", description: "What belongs into the catalog, in one line. A new catalog needs it" },
  summary: {
    value: "TEXT",
    description: "What the record says, in one line. Other agents decide by it if they read the record",
  },
  kind: { value: "KIND", description: `${KINDS.join(", ")} (default for a new record: fact). A reading is what a source says, and an interpretation is how somebody understands the facts` },
  date: {
    value: "DAY",
    description: "The day that the record is about, as 2026-12-24 (default for a new record: today)",
  },
  text: {
    value: "TEXT",
    description: "The details in Markdown, with the reason and the source. [[m12]] or [[catalog/name]] is a link to a record",
  },
  file: { value: "FILE", description: "Take the text from this file" },
};

export default function memory(core: Core) {
  addRecall(core);
  const ask = async <Result>(path: string, body: object, context: Context) =>
    core.host<Result>("POST", `/memory/${path}`, { ...body, terminal: await core.ownAgent(context) });

  core.addCommand<{ words: string[]; project?: string; global?: boolean; limit?: string }>(
    "memory search <words...>",
    {
      description:
        "Find what agents and your user stored about a subject, in the global memory and in the outermost project around " +
        "your chat with all projects in it. A record needs only one of the words, and the best ones come first",
      options: {
        project: { value: "NAME", description: "Only this project of `circus memory ls`" },
        global: { description: "Only the global memory" },
        limit: { value: "N", description: "How many records to print (default: 10, at most 100)" },
      },
      async run({ words, limit, ...where }, context) {
        const body = { words, part: toPart(where), limit: limit === undefined ? undefined : toCount(limit, "limit") };
        const found = await ask<Found>("search", body, context);
        const next = found.records.length
          ? "Read one with `circus memory show ID`."
          : "Nothing here has one of these words. Try others.";
        return { text: join([list(found.records), next, ...found.notes]), json: { ...found, next } };
      },
    },
  );

  core.addCommand<{ catalog?: string; project?: string; global?: boolean }>("memory ls [catalog]", {
    description: "List the catalogs of the memory with what belongs into them, or the records of one catalog",
    options: {
      project: { value: "NAME", description: "Only this project" },
      global: { description: "Only the global memory" },
    },
    async run({ catalog, ...where }, context) {
      const listed = await ask<Listed>("list", { catalog, part: toPart(where) }, context);
      const text = listed.records ? list(listed.records) : listCatalogs(listed.catalogs ?? []);
      return { text: join([text, ...listed.notes]), json: listed };
    },
  });

  core.addCommand<{ id: string; page?: string; history?: boolean; version?: string }>("memory show <id>", {
    description: "Read a record with its links, its source and the version that a change of it needs",
    options: {
      page: { value: "N", description: "The next page of a long text" },
      history: { description: "Also who changed it, and when" },
      version: { value: "N", description: "An older version of it, as --history shows it" },
    },
    async run({ id, page, history, version }, context) {
      const body = {
        number: toNumber(id),
        page: page === undefined ? undefined : toCount(page, "page"),
        version: version === undefined ? undefined : toCount(version, "version"),
        history,
      };
      const shown = await ask<Shown>("show", body, context);
      return { text: describe(shown), json: shown };
    },
  });

  core.addCommand<Content & { name: string; global?: boolean }>("memory add <name>", {
    description:
      "Store what other chats of your project need later, such as a decision or a lesson. Search first: a record that " +
      "exists needs a correction. Your user sees it in the chat and can undo it",
    options: {
      ...CONTENT,
      global: {
        description:
          "Store it in the global memory, which the agents of all projects read. Only for what is useful in every " +
          "project. From a private project, only when your user asks for it",
      },
    },
    async run({ global, name, ...content }, context) {
      const { catalog, summary } = content;
      if (!catalog || !summary) throw refusal(`--${catalog ? "summary" : "catalog"} is missing`, "memory add");
      const body = { kind: "fact", ...(await toContent(content, context)), name, part: toPart({ global }) };
      return told("Stored", await ask<Stored>("add", body, context));
    },
  });

  core.addCommand<Content & { id: string; version?: string; name?: string; to?: string }>("memory edit <id>", {
    description: "Correct a record or move it to another catalog. What you leave out stays as it is",
    options: {
      version: { value: "N", description: "Required: the version that you read" },
      name: { value: "TEXT", description: "Another name" },
      ...CONTENT,
      to: {
        value: "PLACE",
        description:
          "Move it to your own project or to the global memory: project or global. For global, the same holds as for " +
          "`circus memory add --global`",
      },
    },
    async run({ id, version, name, to, ...content }, context) {
      if (to !== undefined && to !== "global" && to !== "project") {
        throw refusal(`--to needs project or global, not ${to}`, "memory edit");
      }
      const part = to && (to === "global" ? "global" : "own");
      const body = { ...toTarget(id, version, "edit"), ...(await toContent(content, context)), name, part };
      return told("Changed", await ask<Stored>("correct", body, context));
    },
  });

  core.addCommand<{ id: string; version?: string }>("memory delete <id>", {
    description: "Delete a record that is wrong or has no use any more. It can be undone",
    options: { version: { value: "N", description: "Required: the version that you read" } },
    async run({ id, version }, context) {
      return told("Deleted", await ask<Stored>("delete", toTarget(id, version, "delete"), context));
    },
  });

  core.addCommand<{ id: string; version?: string }>("memory undo <id>", {
    description: "Take back the last change of a record, also a deletion",
    options: { version: { value: "N", description: "Required: the version that this change made" } },
    async run({ id, version }, context) {
      return told("Undone", await ask<Stored>("undo", toTarget(id, version, "undo"), context));
    },
  });

  core.addCommand<{ catalog: string; name?: string; about?: string; global?: boolean }>("memory catalog <catalog>", {
    description: "Give a catalog of your project another name or description",
    options: {
      name: { value: "TEXT", description: "Another name" },
      about: { value: "TEXT", description: "What belongs into it, in one line" },
      global: { description: "A catalog of the global memory" },
    },
    async run({ catalog, name, about, global }, context) {
      if (name === undefined && about === undefined) throw refusal("Give it --name or --about", "memory catalog");
      const body = { catalog, name, about, part: toPart({ global }) };
      const changed = await ask<{ name: string; description: string }>("catalog", body, context);
      return { text: `${changed.name}: ${changed.description}`, json: changed };
    },
  });

  core.addCommand<{ global?: boolean }>("memory export", {
    description:
      "Print all records of your project with their texts as JSON, for a program. To read, use `circus memory search`: " +
      "it needs much less of your context",
    options: { global: { description: "The global memory" } },
    async run({ global }, context) {
      const all = await ask<object>("export", { part: toPart({ global }) }, context);
      return { text: JSON.stringify(all), json: all };
    },
  });

  core.addCommand<{ file: string; global?: boolean }>("memory import <file>", {
    description:
      "Store many records of another program at once, all or none. The file has the JSON of `circus memory export`; `id` and " +
      "`version` are not needed. A record with the catalog and the name of an old one corrects it, so you can run it again",
    options: { global: { description: "Store them in the global memory. The same holds as for `circus memory add --global`" } },
    async run({ file, global }, context) {
      const content = await contentOf(resolve(context.folder, file), "memory import");
      let all: object;
      try {
        all = JSON.parse(content);
      } catch {
        throw refusal(`${file} is no JSON`, "memory import");
      }
      const body = { ...all, part: toPart({ global }) };
      const counts = await ask<Record<"added" | "corrected" | "unchanged", number>>("import", body, context);
      const { added, corrected, unchanged } = counts;
      return { text: `Added ${added}, corrected ${corrected}, unchanged ${unchanged}.`, json: counts };
    },
  });

  core.addCommand<{ id?: string }>("memory model [id]", {
    description:
      "Show what can pick the records for each message of your user, or choose it. An agent gets these records without a " +
      "search. With a decision model, the message, the answer before it and up to 100 summaries go to its service, so " +
      "choose one only when your user asks for it. An extension gets the same. `local` picks without a model and checks nothing, and `none` turns it off",
    options: {},
    async run({ id }) {
      if (id !== undefined) await core.host("POST", "/memory/model", { model: id === "none" ? null : id });
      const told = await core.host<Models>("GET", "/memory/models");
      return { text: describeModels(told), json: told };
    },
  });
}

function describeModels({ chosen, models, local }: Models): string {
  const ready = models.filter(({ isReady }) => isReady);
  const line = ({ id, name, by }: Models["models"][number]) => `- ${id}: ${name}, ${by}${id === chosen ? " (chosen)" : ""}`;
  const megabytes = (bytes: number) => Math.round(bytes / 1e6);
  const meaning: Record<string, string> = {
    loading: `The local model for the search by meaning loads: ${megabytes(local.received)} of ${megabytes(local.total)} MB.`,
    failed: `The memory searches only by words, because the local model did not load: ${local.reason}`,
  };
  return join([
    ["What can pick the records:", ...ready.map(line)].join("\n"),
    !chosen && "Nothing is chosen, so an agent finds records only with `circus memory search`.",
    chosen && meaning[local.state],
  ]);
}

function toPart({ project, global }: { project?: string; global?: boolean }) {
  if (project !== undefined && global) throw refusal("--project and --global exclude each other", "memory");
  return project === undefined ? global && "global" : { project };
}

function toNumber(id: string): number {
  const number = /^(?:\[\[)?m(\d{1,15})(?:\]\])?$/.exec(id)?.[1];
  if (!number) throw refusal(`${id} is no record. An ID is m12, as \`circus memory search\` prints it`, "memory");
  return Number(number);
}

/** An agent that did not read the record would write over the change of another one. */
function toTarget(id: string, version: string | undefined, command: string) {
  const number = toNumber(id);
  if (version === undefined) {
    throw refusal(`--version is missing. \`circus memory show ${id}\` tells it`, `memory ${command}`);
  }
  return { number, version: toCount(version, "version") };
}

function toCount(text: string, option: string): number {
  if (!/^\d{1,16}$/.test(text)) throw refusal(`--${option} needs a number, not ${text}`, "memory");
  return Number(text);
}

async function toContent({ file, ...content }: Content, { folder }: Context): Promise<Omit<Content, "file">> {
  const { kind, date } = content;
  if (kind !== undefined && !KINDS.includes(kind)) {
    throw refusal(`--kind is one of ${KINDS.join(", ")}, not ${kind}`, "memory add");
  }
  if (date !== undefined && !/^\d{4}-\d{2}-\d{2}$/.test(date)) {
    throw refusal(`--date needs a day such as 2026-12-24, not ${date}`, "memory add");
  }
  if (file === undefined) return content;
  if (content.text !== undefined) throw refusal("--text and --file exclude each other", "memory add");
  return { ...content, text: await contentOf(resolve(folder, file), "memory add") };
}

async function contentOf(file: string, command: string): Promise<string> {
  try {
    return await readFile(file, "utf8");
  } catch (error) {
    throw refusal(`${file} did not open: ${error instanceof Error ? error.message : error}`, command);
  }
}

function told(what: string, record: Stored): { text: string; json: Stored } {
  const { id, project, catalog, name, version } = record;
  return { text: `${what}: ${id}, ${project} / ${catalog} / ${name}. Its version is ${version}.`, json: record };
}

function join(parts: (string | false | undefined)[]): string {
  return parts.filter(Boolean).join("\n\n");
}

function list(records: Brief[]): string {
  const places = Map.groupBy(records, ({ project, catalog }) => `${project} / ${catalog}`);
  const line = ({ id, name, summary, kind, date }: Brief) => `- ${id} ${name} (${kind}, ${date}): ${summary}`;
  return [...places].map(([place, records]) => [place, ...records.map(line)].join("\n")).join("\n\n");
}

function listCatalogs(catalogs: Catalog[]): string {
  if (!catalogs.length) return "There are no records that you can read.";
  const projects = [...Map.groupBy(catalogs, ({ project }) => project)].map(([project, catalogs]) =>
    [
      `${project}${catalogs[0].is_own ? " (your own)" : ""}`,
      ...catalogs.map(({ name, description, records }) => `- ${name} (${records}): ${description}`),
    ].join("\n"),
  );
  return projects.join("\n\n");
}

function describe(record: Shown): string {
  const { id, project, catalog, name, summary, kind, date, version, current_version, deleted } = record;
  const { text, page, pages } = record;
  const links = (title: string, links: Link[]) =>
    links.length && [title, ...links.map(({ id, name, summary }) => `- ${id} ${name}: ${summary}`)].join("\n");
  const steps = record.history?.map(({ version, time, what, by, summary }) =>
    `- ${version} · ${time.slice(0, 16)}Z · ${what} by ${nameOf(by)}: ${summary}`,
  );
  return join([
    `${id} ${project} / ${catalog} / ${name}\n${summary}`,
    text,
    page && pages && page < pages && `Page ${page} of ${pages}. Continue with --page ${page + 1}.`,
    links("It links to:", record.links) || undefined,
    links("Linked from:", record.linked_from) || undefined,
    steps && ["Changes:", ...steps].join("\n"),
    `${kind}, ${date}, from ${nameOf(record.from)}. Version ${version}.`,
    current_version && `This is an old version. The current one is ${current_version}.`,
    deleted && "It is deleted. `circus memory undo` brings it back.",
  ]);
}

function nameOf(chat: Chat): string {
  if (typeof chat === "string") return chat;
  // A chat whose history the user deleted has no name any more.
  return chat.name ? `“${chat.name}” (${chat.chat})` : chat.chat;
}

function refusal(message: string, command: string): Error {
  return Object.assign(new Error(message), { kind: "invalid_params", hint: `see \`circus ${command} --help\`` });
}
