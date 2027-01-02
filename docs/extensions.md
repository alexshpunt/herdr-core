# Extensions

An extension adds commands to `circus`, and it can [bring an agent](#bring-an-agent). It is a TypeScript file, so it needs no build. All agents and people on the machine can run its commands, and `circus --help` lists them. An agent that writes one reads `circus --skill extensions`, [the steps and the usual mistakes](../skills/circus-extensions/SKILL.md), and then this page, `circus --skill extensions interface`.

It needs [Node.js](https://nodejs.org) 22.18 or later.

## Write one

`{extensions}` is the folder `.circus/extensions` in your home folder. Put this into `{extensions}/notes/core.ts`:

```ts
import { appendFile } from "node:fs/promises";
import { join } from "node:path";

export default function (core) {
  core.addCommand("notes add <text>", {
    description: "Write a line to notes.md in this folder",
    options: {
      tag: { value: "TAG", multiple: true, description: "A word to find the note by" },
      urgent: { description: "Put a mark before the note" },
    },
    async run({ text, tag = [], urgent }, { folder }) {
      const line = [urgent ? "!" : "-", text, ...tag.map((name) => `#${name}`)].join(" ");
      await appendFile(join(folder, "notes.md"), `${line}\n`);
      return { text: `Noted: ${text}`, json: { line } };
    },
  });
}
```

Then run it:

```bash
circus notes add "Buy milk" --tag shop
```

A saved change works in the next call. A command that runs already finishes with the old code. What the extension had only in memory is lost. Keep its data in another folder: a file that it writes into its own folder counts as a change too.

The name of the folder is the name of the extension. It has only small letters, digits and `-`. A `package.json` can name another script or another name: `{ "circus": { "name": "notes", "core": "./src/core.ts" } }`. Node.js does not run TypeScript inside `node_modules`, so a package there must contain JavaScript.

## The interface

`core.addCommand(usage, command)` adds a command.

- `usage` has the words of the command and then its arguments: `<name>` is required, `[name]` is optional, and `[name...]` or `<name...>` takes all the rest as a list.
- `options` are by their name. One with a `value` takes a text, and one without is a switch. With `multiple` it can come several times, and `run` gets a list.
- `run(args, context)` gets the arguments and options by their names. `context` has the `folder` of the caller, its `terminal` if it has one, and `caller`, the name that the core knows it by.
- `run` returns a text, or `{ text, json }`. A person sees the text, and a program or an agent gets the JSON.
- An error that `run` throws becomes the error of the command, with exit code 1. Give it a `kind` and a `hint` if the caller can do something about it: `Object.assign(new Error("no such note"), { kind: "not_found", hint: "see circus notes ls" })`. A kind that `circus` itself uses has its own exit code, such as 3 for `not_found`.

`core.addProgram(words, program)` adds a command that starts a program, such as `core.addProgram("board", { description: "The board", start })`. Use it for a program that reads its arguments itself, needs input or shows its output while it runs.

- `start(context)` returns `{ file, args, env }`: the full path of the program, its first arguments, and variables for its environment. A variable that the caller sets wins. `args` and `env` are optional.
- `circus` starts the program in the terminal of the caller, in its own place. All words after the command go to the program without a change, also `--help` and `--json`. Its output and its exit code are those of the command.
- An error that `start` throws becomes the error of the command, as with `run`.

`core.call(method, params)` calls the API of the core, such as `core.call("terminal.list", {})`. `circus schema` shows all methods.

`core.host(method, path, body)` asks the [agent host](../crates/agent-host/README.md#requests), such as `core.host("GET", "/helpers")`. It gives the value of a JSON answer, and any other answer as text.

`core.ownAgent(context)` gives the terminal of the agent that runs the command, or `null` for a person at a shell. Do not take `context.terminal` for it: some agents run each command in a terminal of its own, below the terminal of the agent.

`core.ownChat(context)` gives the chat of that agent in Circus, `{ agent, session }`, or `null` if the caller has none.

`core.run(argv, context)` runs the command of another extension and gives its `{ text, json }`, such as `await core.run(["tasks", "show", "CIR-1"], context)`. It cannot run a program or a command of `circus` itself. An older core has no `core.run`, so check it before the call.

`core.keys` keeps the keys of services, so that they are not in your settings. `await core.keys.set("weather", key)` saves one, `await core.keys.get("weather")` gives it back or `undefined`, and `await core.keys.set("weather", undefined)` forgets it. They are in the file `<extension>-keys.json` beside the folder of the extensions. In WSL they are encrypted for the Windows account of the user, and elsewhere only the user can read the file.

`core.decisions` asks a decision model, which does not chat: it answers each question with the probability of a yes. `await core.decisions.list()` gives the models, `[{ id, name, by, isReady, … }]`, and `await core.decisions.decide(id, { state: { text }, questions: { late: { instructions: "Is the order late?", criteria: { true: "It is late", false: "It is in time" } } } })` gives `{ late: 0.93 }`. All extensions share the keys of these services, and the models of the installed Pi use its login. The state goes to the service of the model, so let your user choose it.

## Tell the agents about it

An agent finds your extension in the list of `circus --skill` and reads `circus --skill notes` before it uses it. Write this
text into `skill/SKILL.md` in the folder of the extension:

```md
---
name: notes
description: "Write down a thought for later, and find it again"
---

# Notes

- `circus notes add <text>` writes a line to `notes.md` in the folder of the caller.
- Put the name of a person only into a tag. The user shares the file.

## Files

- `{folder}/words.json`: the tags that the user likes. The user can edit it.
```

- `description` is the line in the list. Agents decide by it if they read on, so tell what your extension is good for.
- In the text, tell what is possible, the usual steps, the settings and the mistakes. Leave out the options: `--help` has them.
- A command that the text does not name comes at its end by itself. So a new command is never lost.
- More Markdown files in `skill/` are pages for details, such as `skill/formats.md` for `circus --skill notes formats`. Their first
  heading stands at the end of `SKILL.md`.
- Never write a path of your machine. Circus puts the real place in for a name in braces, such as `{folder}` above, the folder
  of your extension. The other names are `circus`, the folder for the settings of all extensions, `extensions`, `home`,
  `config`, `settings`, `state`, `agents` and `log`: `circus --skill places` tells what is there. The name of a package of your
  extension stands for its folder.
- `circus --skill places` also shows the part `## Files`. Name there each file that the user or an agent can want, what is in it,
  and how to change it.
- An edit counts at once. Without this file, Circus makes a short text from `description` in `package.json`, from
  `circus.title` and from the commands.

## Hear what happens in a chat

`core.on("rest", hear)` calls `hear` when an agent of any kind comes to the end of its work in a chat of Circus. The host does not call it after a stop of the user or a failure.

```ts
core.on("rest", async ({ agent, session, byUser }) => {
  if (byUser) return { from: "Notes", text: "Write down what you learned." };
});
```

- `byUser`: a message of the user came since the last rest.
- An answer `{ from, text }` goes to the agent as a message of `from` and starts its next turn. Without an answer nothing happens.
- The host drops the answer if another message comes first, or if one waits.
- An older core has no `core.on`, so check it before the call.

## Pick the records of the memory

With each message of your user, an agent gets the records of the memory that help with it. `core.addRecordPicker` lets your extension pick them in place of a decision model. Put this into `{extensions}/topics/core.ts`:

```ts
export default function (core) {
  core.addRecordPicker({
    name: "By topic",
    description: "The newest records of the catalog that fits the message best",
    pick({ records }) {
      const near = records.slice(0, 10).map(({ catalog }) => catalog);
      const count = (catalog) => near.filter((other) => other === catalog).length;
      const topic = near.toSorted((a, b) => count(b) - count(a))[0];
      const found = records.filter(({ catalog }) => catalog === topic);
      return found.sort((a, b) => b.date.localeCompare(a.date)).map(({ id }) => id);
    },
  });
}
```

Your user then chooses it in Settings → Memory under **Picked by**, for all projects or for one, and sees under **Try it** what it picks.

- `pick(asked, { signal })` gets `message`, `reply`, the last answer of the agent, and `records`, each with its `id`, `name`, `summary`, `kind`, `date` and `catalog`. These are the 100 records that are nearest to the message by words and by meaning, the nearest first. The core selects them, so a record that the chat cannot read is never there.
- It returns the IDs of the records that help, the best first. `{ id, score }` with a score from 0 to 1 shows under **Try it** how sure it is. An ID that is not in `records` is a fault. The agent gets at most `most` of them, so do not count them yourself.
- `strictness` is `sure`, `normal` or `more`, and `wishes` is what your user wrote about what helps. Write `uses: ["strictness", "wishes"]` beside `pick` for those that you read. Your user sees only these settings.
- It has 20 seconds together with the search, and then `signal` ends. If it fails, the agent gets a few records that nobody checked, and the chat shows the reason.
- If you send the texts to a service, say so in `description`. Your user sees it before the choice.
- An extension has one record picker. An older core has no `core.addRecordPicker`, so check it before the call.

## Data in a chat

An extension can store data in the history of a chat, such as a vote on a message. It works for all agents, and all windows of Circus get it at once:

```ts
const chat = await core.ownChat(context);
await core.host("POST", "/entries", { ...chat, type: "vote", data: { message: id, vote: "yes" } });
const votes = await core.host("GET", `/entries?${new URLSearchParams({ ...chat, type: "vote" })}`);
```

- `context` is a text that the agent gets again after a compaction of its context. The last one of a type counts, and an empty text takes it back.
- `note` is a text that goes with the next message to the agent, once. It starts no turn.
- Each entry is `{ type: "custom", customType: "vote", id, timestamp, data }`, and the list has the order in which they came.
- Nobody can change or delete an entry. To take one back, add another one that says so, and let the last one count.
- They stay with the history of the chat, also after it is closed. A closed chat takes no new ones.
- The half of the extension in the window reads them with `circus.chat.entries("vote")`.
- `POST /agents/<agent>/history` with `{ session: chat.session }` gives the last part of the conversation, with the IDs of the messages.

## Bring an agent

An extension can bring an agent that speaks [ACP](https://agentclientprotocol.com), version 1 or 2. Put it into the `package.json` of the extension, such as `{extensions}/team-agent/package.json`. An extension with only an agent needs no `core.ts`:

```json
{
  "circus": {
    "agents": {
      "team": {
        "name": "Team agent",
        "command": ["node", "{folder}/agent.mjs", "--acp"],
        "env": { "TEAM_MODE": "fast" }
      }
    }
  }
}
```

`team` is the ID of the agent: small letters, digits and `-`. `{folder}` is the folder of the extension. The command must read ACP from its input and write only ACP to its output. `env` is optional, and so is `icon`, the path of an SVG file, such as `{folder}/icon.svg`. Circus draws only its shape.

The agent is in the list at once, next to the ones of Circus, for the chats of the user and for `circus agents start --agent team`. Turn the extension off or delete its folder to remove the agent.

An ID that Circus or the file `{circus}/agents.json` of the user has already is refused, and the other agents stay. `core.host("GET", "/registered")` and the settings of the interface tell each fault with its reason.

For an agent without an extension, write the same entry into `{circus}/agents.json`, a file in the folder `.circus` of your home folder: `{ "team": { "name": "Team agent", "command": ["/opt/team/agent", "--acp"] } }`.

## Rules

- A command of `circus` itself always wins. An extension cannot replace `circus send`.
- An extension of yours replaces one of Circus or a built-in one with the same name. [Helpers](../crates/agent-host/src/extensions/commands/built-in/helpers/core.ts), which has `circus agents start`, is built in.
- All extensions run in one Node.js and can do everything that you can. Install only code that you trust.
- One that ends Node.js or blocks it for 5 seconds stays off until one of its files changes. Commands of other extensions that ran at that moment fail, and work again in the next call. Terminals and chats do not notice it.
- What an extension prints goes to the log of the host, `{log}`. That is `agents.log` in the state folder of the core.
