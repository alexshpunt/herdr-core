# Agent host

This crate is a part of `circus`. It starts agents and passes [ACP v2 messages](./protocol/README.md) between them and an interface. Pi speaks its own protocol and OpenCode speaks ACP v1, so the host converts them. It writes every message to a journal, so that we see what each agent really sends. It has no page of its own.

## Run

There is nothing to start. Herdr Core runs the host as [a child process](../herdr-core/src/agents.rs) of its own: when an interface first asks for it, and with the core from then on. A crash of the host does not reach the core or a terminal, and the core starts the host again. When the core ends, the host ends too. The agents work on, because [they are not children of the host](#agents-that-outlive-the-host).

An interface connects with `circus agents connect`, or with `circus agents connect --on <machine>` for another machine. The command passes HTTP/2 without TLS over its input and output. Many requests and the live journal share this one stream. The method `agents.start` of the core tells the address of the socket.

On Windows, the host and the keepers listen on named pipes in place of Unix sockets. What depends on the system is in [platform](./src/platform).

The agents must be installed and logged in. Each session has a process of its own:

| Agent | Command that the host starts |
| --- | --- |
| Codex | `codex-acp` |
| Claude Code | `claude-agent-acp` |
| Pi | `pi --mode rpc` |
| OpenCode | `opencode acp` |

The user can add every other agent that speaks [ACP](https://agentclientprotocol.com), see [Agents of the user](#agents-of-the-user).

On a Windows without Git, Pi finds no Bash. Then [the bridge](./src/extensions/bridge.js) gives the agent the tool `powershell` of Pi in place of `bash`. It changes no settings, and it changes nothing if Bash is there or if you chose the tools yourself.

The core starts the host through your login shell, so the host finds the same programs as you. On Windows it takes the environment of your user account from the registry, as for a new terminal. Everything that it remembers is in the folder `agents` in the state of the core, such as `~/.local/state/herdr-core/default/agents`, or the same folder below `%LOCALAPPDATA%` on Windows:

| Path | Content |
| --- | --- |
| `journal/` | The [journal](#journal) |
| `history.sqlite` | The [history](#history) |
| `list.sqlite`, `list-backups/` | The [list of projects and chats](#list-of-projects-and-chats) and its backups |
| `work.sqlite`, `work-backups/` | The [data about the work of agents](./src/work/README.md), such as the [clowns](#clowns), and its backups |
| `sessions/` | The [running sessions](#agents-that-outlive-the-host) |
| `settings.json` | The settings of the interface. An edit of the file counts too |
| `recordings/` | The voice messages, with their words in a `.txt` next to each one |
| `mcp/` | The [MCP servers for the scripts](#mcp-servers-for-the-scripts) with their secrets, and the logins of codemode. Only the user can open it |
| `extensions.json` | The [extensions](#extensions) that the interface brings with it |
| `brought/` | The files of their commands. `circus` asks the host for a command that it does not know only if this folder or the one of the user has an extension |
| `packages/` | The [packages of the extensions](#extensions) |
| `agents/` | The [agents from the registry](#agents-of-the-user) with their programs, and a copy of its list |
| `programs/` | The [programs for the agents](#programs-for-the-agents) |
| `lock` | One host at a time has the folder. The host of a new core waits here for the end of the former one |

The journal and the history hold your real messages. The errors of the host are in `agents.log` next to the folder.

## How it works

| Part | What it does |
| --- | --- |
| [connection.rs](./src/connection.rs) | Runs one agent: the handshake and the messages in both directions |
| [process.rs](./src/process.rs) | Runs a process that reads and writes lines, and ends it |
| [spool.rs](./src/spool.rs) | Keeps bytes that the host needs only for a while: up to 1 MB in memory, the rest in a file |
| [entries.rs](./src/entries.rs) | Gives the stored entries of a Pi session one at a time |
| [history](./src/history) | Keeps the conversations of all agents for the screen |
| [list](./src/list) | Keeps the projects and chats of all windows, with their order, names and drafts |
| [work](./src/work/README.md) | Keeps data about the work of agents that is no conversation, such as tasks |
| [safe_file.rs](./src/safe_file.rs) | Makes the backups of the list and the work, and replaces a damaged file |
| [agent_process.rs](./src/agent_process.rs) | Opens the process of a session: a kept one, or a child of the host |
| [keeper](./src/keeper) | Keeps an agent and its last output while no host runs |
| [terminal](./src/terminal) | What the terminal of a session shows and takes: the status, the title, the text and the typed messages |
| [acp](./src/acp) | Runs the processes of an agent that speaks ACP and shows them to the interface as one agent |
| [context](./src/context) | Reads [what fills the context](./protocol/README.md#what-fills-the-context) of an agent that does not tell it. Each agent has a reader, and `AgentSpec` names it. The same readers give [the system prompts](#system-prompts) |
| [pi](./src/pi) | Converts Pi RPC to ACP v2 |
| [acp_v1](./src/acp_v1) | Converts ACP v1 to v2 |
| [convert](./src/convert) | What both converters use: [diffs](./src/convert/patch.rs) and [sink.rs](./src/convert/sink.rs), which passes the results on, each with the record that caused it |
| [mcp](./src/mcp) | Keeps the [MCP servers for the scripts](#mcp-servers-for-the-scripts) |
| [schema.rs](./src/schema.rs) | Checks each message against the pinned schema. A message that breaks the schema still goes through |
| [journal](./src/journal) | Keeps every message in order, in the files of the run |
| [server.rs](./src/server.rs) | Serves the live journal and takes messages to agents |

### Extensions

At its start and each time a window asks for `GET /agents`, the host looks for packages of Pi that have an extension of Circus ([installed.rs](./src/extensions/installed.rs)). It reads `circus.name`, `circus.title`, `circus.entries`, `circus.instructions` and `circus.packages` from the `package.json` of each one ([extensions](./src/extensions)).

An interface can have extensions of its own, which are not packages of Pi. It sends all of them with `PUT /extensions`. The host keeps them in a file, so an agent that starts without a window knows them too. Apps of different versions can be open at the same time, so each one names its version. While the newest one is connected, the host ignores the extensions of an older one. After it closed, its extensions stay until the next app brings its own, also an older one. They come before the packages, and the first extension with a name wins. With `files`, such an extension also has [commands of `circus`](#commands-of-circus): these are the texts of all files of its folder for the core. The host writes them into `brought/<name>/` and changes nothing there while they are the same.

For all extensions:

- The folder `skill` of an extension has its texts for the agents: `SKILL.md` and its pages. `circus --skill` of the core prints them, and [skills.rs](./src/extensions/skills.rs) finds them for it. It reads only files, so it needs no host. The host itself does not use these texts. [How to write them](../../docs/extensions.md#tell-the-agents-about-it).
- Pi starts with a small extension of the host, the [bridge](./src/extensions/bridge.js). Before the first message, and after each change of the extensions or of `extensions_off` in the settings, the host writes `/circus-switch` with `{name, on, instructions}` to the input of Pi, and the bridge emits `circus:switch` with `{name, on}` there. It never starts a turn. A Pi without the bridge gets no command.
- The `instructions` string in `settings.json` goes to all agents on this host, including helpers. It is empty by default. It uses the same delivery as extension instructions, with its own switch `user_instructions`. A blank value turns the switch off. Project files stay in effect. A project can have a text of its own too, see [Instructions of the user](#instructions-of-the-user).
- `circus.instructions` is a list of lines for the agent. While the extension is on, the bridge puts them in a section of the system prompt, from the next turn on. An ACP agent that advertises `session.systemPrompt` gets them with the request that opens the session in a new process. A process that already works keeps what it has, because Codex refuses a change during a turn. Claude Code keeps the first system prompt of a conversation until it compacts it. OpenCode does not advertise it, so the host writes them into `opencode-instructions.md` and names this file in `instructions` of the variable `OPENCODE_CONFIG_CONTENT`. All its sessions share the file. The host brings it up to date at the start of each process and before each message, and OpenCode reads it before each turn.
- `circus.packages` names what the extension needs on the machine, such as programs with their guides: `{"studio": {"url": "https://…/studio-1.2.0.tar.gz", "sha256": "…"}}`. While the extension is on, the host downloads the archive with `curl`, compares its SHA-256 and unpacks it with `tar` ([packages.rs](./src/extensions/packages.rs)). The archive has one folder at its top, which the host leaves out. `{studio}` in the instructions becomes the path `packages/<extension>/studio/current`, which is the same for all versions. The agents get no instructions of the extension before all its packages are there. After a failure the host tries again each minute. The former version stays for the programs that still run, and older ones go. The packages stay on the disk when the extension is turned off or removed.
- `_app.circus/session/send` with `{sessionId, name, type, data}` reaches the extensions in Pi in the same way, as `circus:data`.
- An extension of Pi can give voice messages to the model. It emits `circus:voice` with `{message: true}` in `session_start` or later, and with `{message: false}` when that ends, such as in `model_select` for a model that does not hear. The bridge passes this to the host, and the session gets `_meta["app.circus/audio"]`. The host keeps each recording as a file in `recordings/`, and the message in Pi has the line `<voice-message path="/…/recording.wav"/>` in its place. So the queue, a retry and a replay work as for each text. The extension finds this line in `before_provider_request`, reads the file and adds the sound to the request of the model.
- While no extension takes voice messages, the bridge puts the words from `recording.txt` in the place of this line, in each request to the model. The session keeps the line. So after a change of the model the new one gets the words or the sound, as it can.
- The bridge also tells the host if Pi signs in with a subscription for the model of the session. Then `usage_update` has `_meta["app.circus/subscription"]: true`, so an interface does not show `cost` as money that was paid. In all other cases the field is missing, because an API key can belong to a plan too.
- The bridge also knows the limits of the account at the provider of the model: Claude, Codex, GitHub Copilot and OpenCode Go ([circus-limits.js](./src/extensions/circus-limits.js)). The host asks for them with `/circus-limits`, and the bridge looks again when the model changes and after a turn. `quota/status_update` and the answer to `quota/status` have the limits of all providers that the sessions of Pi use. Each pool names its provider in `_meta["app.circus/provider"]` as `{id, name}`.
  - Pi has the logins, and only Pi refreshes them. The host never gets a token. The token goes only to the official address of the provider, so with another address in the settings of Pi nobody asks.
  - All Pi of a machine share the answers in the folder `limits`. Together they ask a provider at most once in five minutes, and not for 15 minutes or longer after it refused too many requests. The files have no token and no name.
  - These answers have no description and can change. An unknown answer hides the limits, and the chat does not wait for them.
  - `provider_limits: false` in the settings stops the requests and removes the limits.
- OpenCode tells no limits, so the host answers `quota/status` for it: [opencode-limits.mjs](./src/providers/opencode-limits.mjs) reads the logins from the database of OpenCode and asks the same providers, with the same answers in `limits`. Only OpenCode refreshes its logins, so a token that has ended gives no question. This needs Node.js with `node:sqlite`.
- A model call that failed because of a used up limit ends with the ACP error `-32003`. Pi passes on only the words of the provider, so the host knows such an error by its words ([limits.rs](./src/pi/limits.rs)).
- An extension of Pi can write a message in the name of the user, such as Plannotator after an approval. Directly before such a message, the bridge stores a `custom` entry `circus:extension-message` with the time of the message. The message gets `_meta["app.circus/fromExtension"]`. A message without it counts as one of the user.
- `_app.circus/entries` gives the interface the `custom` entries of the session whose type is in `circus.entries`. The host keeps a copy of them, and the last page of the history has it as `entries`. So the interface has them while the agent sleeps.
- An extension can also store data in a chat without the agent, so this works for each kind of agent: `POST /entries`. Such an entry has the form of a `custom` entry of Pi, and the interface gets it in the same way. Entries are only added, and a closed chat takes no new ones.

#### Commands of `circus`

An extension can also add commands to `circus`, for all agents and without a window ([how to write one](../../docs/extensions.md)). [commands](./src/extensions/commands/mod.rs) runs them.

- One Node.js runs all of them, because one for each takes about 25 MB. It starts with the first command and runs [runner.mjs](./src/extensions/commands/runner.mjs), which the host talks to in lines of JSON.
- Before each command the host compares the names, sizes and times of the files of all extensions, without `node_modules`. After a change it starts a new Node.js, because Node.js cannot unload a module. The former one ends after its last command.
- The folders come in this order, and the first extension with a name wins: `~/.circus/extensions` of the user, the ones that the interface brings, and the built-in ones.
- [keys.mjs](./src/extensions/commands/keys.mjs) keeps the keys of services for all extensions.
- While a command runs, the host asks Node.js each second whether it still answers. After 5 seconds without an answer it is over.
- When Node.js ends, the host takes the extension that caused it out until its files change. It knows the extension from the error, from what was loading, or else it takes the command that started last. This guess can be wrong. Then the right one follows with the next crash.
- [Helpers](./src/extensions/commands/built-in/helpers/core.ts) is built in and never goes out because of a command, so `circus agents start` stays. It also chooses the profile and the fallback. `POST /helpers` knows no profiles.

#### Voice messages as text

Circus brings the extension `voice`, which turns a recording into text and makes the sound of spoken messages. An interface uses the extension of the machine of the user, also for a chat on another machine. So the other machine gets no key.

### Instructions of the user

The user tells all agents something, and the agents of one project something more ([the code](./src/instructions)). An agent gets the text for all projects first and then those of the projects around its chat, the nearest project last. Circus never changes a file of the repository, such as `AGENTS.md`.

- The texts and all their versions are a topic of [`work.sqlite`](./src/work/README.md). The present text for all projects is also in `instructions` of `settings.json`, because older windows and hosts know it only there. The host makes a version of each text that comes into the settings another way. A window sends all settings as it read them, so `PUT /settings` leaves out a text that an agent replaced meanwhile.
- **The project of a chat** is its place in the list. A helper counts as its first owner, and a clown as the project to which it is bound. The list has a new chat only after its first message, so an interface names the row of the project in `_meta["app.circus/project"]` of `session/new`. A chat in no project gets the instructions of the project whose `folder` is around its own, but never those of a private project.
- **An ACP agent** gets them with the request that opens its session, if it advertises `session.systemPrompt`. After that, a changed text comes once, in front of the next message, and so do those of another project after a move. The host keeps which texts a conversation has, and looks again after a compaction. OpenCode has the text for all projects from [its file](#extensions), so its messages have only those of projects. A fork begins with the texts of its source, and belongs to the project of it until the list has the fork.
- **Pi** has the present ones in each turn, through the switch `project_instructions`.
- A chat from before this feature counts as one that knows the text for all projects.
- Each change makes a version, also an undo. It needs the version that the caller read, or else it is refused with status 409. After a change of an agent, its chat gets an entry of the type `instructions` with `{place, version}`. The interface finds it with `GET /entries`, shows the change there and offers the undo.
- An agent changes only the text of its own project and, with `--global`, the one for all projects.
- **A chat on another machine** gets those of its project too, although the list and the texts are on the computer of the user ([brought.rs](./src/instructions/brought.rs)). An interface asks the host there with `POST /instructions/share` and `{machine, projects}`, where `machine` is the name in the list and `projects` has the rows of the projects in which a chat begins. It brings the answer unchanged to the host of the machine with `PUT /instructions/brought`. It does this before `session/new` and after each change of the list and of the instructions.
  - The answer has only the projects that have a chat on this machine, and those around them. So the text of a private project gets to no machine on which it has no chat.
  - The host of the machine keeps what each computer brought, so the chats go on without the interface. What its own list knows of a chat comes first. An agent there can read these texts, but it cannot change them.

### Programs for the agents

Agents can use six programs without an install by the user, as commands of `circus`. After its start, the host installs them in the background ([programs](./src/programs/mod.rs), [install.mjs](./src/programs/install.mjs)), and the built-in extension [programs](./src/extensions/commands/built-in/programs/core.ts) adds the commands.

| Command | Program | For |
| --- | --- | --- |
| `circus browser` | [agent-browser](https://github.com/vercel-labs/agent-browser), with the connections to Windows of [pi-agent-computer-use](https://github.com/alexshpunt/agent-computer-use) | web pages |
| `circus codemode` | [agent-ide-axi](https://github.com/alexshpunt/agent-ide/tree/develop/packages/agent-ide-axi) | scripts that work with files and commands, only on Linux. See [Codemode](#codemode) |
| `circus desktop` | [desktop-axi](https://github.com/alexshpunt/agent-computer-use/tree/develop/packages/desktop-axi) | the windows of Windows, only on Windows and in WSL |
| `circus github` | [gh-axi](https://github.com/alexshpunt/gh-axi), with [gh](https://cli.github.com) | GitHub |
| `circus linear` | [linear-axi](https://github.com/alexshpunt/linear-axi) | Linear |
| `circus websearch` | [websearch-axi](https://github.com/alexshpunt/websearch-axi), with a key of [Serper](https://serper.dev), Brave, Tavily, Exa or Parallel | the web and pictures |

- **Each program has only one name.** The programs are not in `PATH`, and `circus` always starts its own fixed version. Another version that the user installed stays as it is. Our programs name the commands of `circus` in their texts, and the text for the agents explains this for agent-browser.
- **The open browser of the user** is one option away: `circus browser --auto-connect` uses Chrome, and `--auto-connect edge` uses Edge, also from WSL. The browser asks the user for each connection. `--cdp PORT` connects to the pages of a program that started with a debugging port. With `--machine HOST` both work on another computer with Windows, over SSH.
- **Downloads** have a fixed version and a checksum. They need Node.js 24 or later and about 1 GB, mostly for Chrome and the driver of desktop-axi. After a failure the host tries again, first after a minute and later once a day. The command tells the reason to the agent, and `agents.log` has it too.
- **The web search** needs a key of one service. The user adds it on the page **Web search** in Settings of Circus or with `circus search-services connect`, and chooses there which service searches. The keys are in `~/.circus/websearch-keys.json`, see [`core.keys`](../../docs/extensions.md). If the chosen service has no pictures, another one with a key finds them.
- **On Windows** the host takes the Node.js of the user from `PATH`. If there is none, or if it is too old for what starts, it takes the newest one from `%LOCALAPPDATA%\Programs\circus-node\<version>`. Circus puts it there and does not add it to `PATH`.
- **On Windows** a command is a small script for Node.js in place of one for `sh`, because `cmd` changes line breaks and percent signs in the words of the caller. `circus` passes the output of the program on, so a browser in the background does not keep the output of `circus` open.
- **Chrome** needs libraries and fonts that a small Linux does not have. The installer takes them with `apt-get` from the servers of the distribution and unpacks them into its own folder. This needs no password and does not change the system. On a Linux without `apt-get`, `circus browser` is there only if the system has these libraries.
- **Each chat has a browser and windows of its own.** An agent without a chat has them for its terminal. The browser ends after 30 minutes without a command. `AGENT_BROWSER_SESSION`, `AGENT_BROWSER_IDLE_TIMEOUT_MS` and `DESKTOP_AXI_SESSION` change this. On the desktop, people see the title of the chat and the number of its terminal, such as `Fix the login · t33n3`.
- **The text for the agents** is an extension with the name `programs`. It names only programs that are there, and not `circus codemode`: an agent has it as a tool or works with its own tools.
- **An update** keeps the old version of a program as long as a process runs from it. A later start of the host removes it.
- The host installs only on Linux and Windows, x86_64. `programs` in `extensions_off` turns off the commands and the text and, from the next start, the install. `HC_NO_PROGRAMS=1` in the environment of the core turns off only the install.

### Adapters

Codex and Claude Code speak no ACP, so a program stands between them and the host. An adapter of the user in `PATH` comes first. If there is none, the host installs its own one with the same installer as the programs above ([adapters.rs](./src/programs/adapters.rs)).

- **The chats run the agent inside of the adapter**, not the program of the user, so the versions can differ. `/installs?versions=true` tells both: `version` and `chat_version` ([bundled.rs](./src/programs/bundled.rs)).
- **Only for an agent that is there**, because each adapter brings its agent: 170 MB to download and 400 MB on the disk. The host installs it after its start, or when the first chat needs it. That chat waits. After a failure it tells the reason, and the next start of the agent tries again.
- **The versions are fixed.** [adapters](./src/programs/adapters) has the lists of npm with a hash for each package, and no package runs a script. For a new version, change `package.json`, run `npm install --package-lock-only` next to it, and change the name of the folder in `install.mjs`.
- **The names** on npm begin with `@agentclientprotocol/`. The packages without it are from other people.
- **An agent that was installed while the host runs** needs no restart. After `PATH`, the host looks in the folders of the official installers, such as `~/.local/bin` ([platform](./src/platform/mod.rs)).

### Agents of the user

The user adds an agent in the settings of the interface, in the file `~/.circus/agents.json`, or with [an extension](../../docs/extensions.md#bring-an-agent). Each way describes the agent in the same form:

```json
{
  "team": {
    "name": "Team agent",
    "command": ["node", "/home/ada/team-agent/main.mjs", "--acp"],
    "env": { "TEAM_KEY": "…" }
  }
}
```

- **The key is the ID** of the agent, as in `circus agents start --agent team`. It has only small letters, digits and `-`, and it cannot be the one of an agent of Circus. An agent in the file comes before one of an extension with the same ID.
- **`command`** is the program with its arguments. It speaks ACP over its input and output. `env` is optional, and so is `icon`, the path of an SVG file. Circus draws only its shape.
- **The agent tells its version of ACP** ([hello.rs](./src/registered/hello.rs)). The host says hello in v2. Almost every agent of v1 answers with its own version. Some repeat the 2 and go on in v1, so only an answer with `capabilities` counts as v2.
- **A change works at once.** The host reads the files again for each list of the agents, and for an ID that it does not know. An agent whose description changed starts again with its next message.
- **A fault touches only its own agent.** `GET /registered` tells the file, the ID and the reason. While the file is no valid JSON, the agents stay as they were.
- **The file can have keys**, so only the user can read it. `GET /agents` does not tell the variables.
- **An agent that an interface adds must answer first.** `PUT /registered/{id}` starts it once and refuses it with its own error.

[registry.rs](./src/registered/registry.rs) reads [the registry of ACP](https://agentclientprotocol.com/registry), at most once an hour, and keeps a copy for the time without a network. [known.json](./src/registered/known.json) adds what the registry does not have: more agents, the command of each agent for a program that the user installed, and the entries to hide, because Circus has these agents itself.

[install.rs](./src/registered/install.rs) installs an agent of the registry for Circus alone, with npm, as an archive or with `uvx`. It checks the SHA-256 if the registry has one. A program of the user in `PATH` comes first, and Circus never updates that one. `POST /registry/{id}` with a newer version installs it next to the former one, so a running chat goes on with the files that it has. The variables that the user set stay.

ACP has no field for instructions. So such an agent gets those of the extensions, of the user and of the projects with its first message, and a new text with the next one, as [the instructions](./src/instructions) of OpenCode come.

An agent of v1 offers its logins in `authMethods`, and `auth/login` starts one. Some agents keep it only in the process that got it. So the host keeps the ID of the last login that worked in `agent-logins` ([login.rs](./src/acp_v1/login.rs)), and a process that refuses a session with `-32000` logs in with it once. A login that needs a terminal stays `terminal`, because the host does not show what it prints.

What an agent cannot do is missing and breaks nothing else. An agent of v1 that can neither load nor resume a session works until its process ends, and then it tells the user to start a new chat. The [history](#history) keeps the messages in each case.

On 2027-01-02, 42 of the 45 agents in the registry answered the handshake in an empty container with Linux. None of them had a login, so this says nothing about their answers to a message. `node scenarios/registry.mjs` tries it again.

### Codemode

With `codemode_agents` in the settings, such as `["claude", "codex"]`, an agent works with files and commands only through one tool, `codemode`. A script in it has the functions `read`, `write`, `edit`, `bash`, `tmux` and `lsp` of [Agent IDE](https://github.com/alexshpunt/agent-ide), so the same work goes the same way in each agent. The list is empty at first. Pi does not need it: it has the functions as an extension.

| Agent | How it gets the tool | How it loses its own tools |
| --- | --- | --- |
| Claude Code | `mcpServers` of the request that opens the session | `disallowedTools` in the same request |
| Codex | codemode runs the scripts of its own script tool, `exec` | codemode starts Codex with settings for this |
| OpenCode | the variable `OPENCODE_CONFIG_CONTENT` | a [plugin](./src/codemode/opencode.js) in the same variable |

- [codemode](./src/codemode/mod.rs) makes these additions. Settings of the user in the same variables stay.
- **A change of the setting** counts from the next start of an agent. The start file of the keeper has the additions, so the next host repeats them for an agent that runs. With other servers in a later request, Claude Code would start its session again.
- **Before each start of an agent** the host runs a small script with the program. If this fails, the agent keeps its own tools, and the chat gets a notice with the reason.
- The program tells the chat about each edit and command with [`POST /calls`](#requests). The variable `CODEMODE_CALLS_SOCKET` has the socket.
- **The MCP servers** in the settings of an agent stay, except those that [scripts have](#mcp-servers-for-the-scripts).
- **The own tools of OpenCode** that have no counterpart in codemode, such as `webfetch` and `generate_image`, are functions of a script: `tools.opencode.webfetch(...)`. The plugin offers them as an [MCP server](./src/codemode/opencode-tools.js) inside the process of OpenCode and gives its address to the codemode program in the variable `CODEMODE_AGENT_SERVER`. The model does not have them. If the server does not start, `webfetch` and `websearch` stay with the model.
- **The web tools of Claude Code** are functions of a script too: `tools.claude.WebSearch(...)` and `tools.claude.WebFetch(...)`. Nobody can call the own tools of a session of Claude Code from outside, so they run in a [second process](./src/codemode/claude.rs), `claude mcp serve`, which starts at the first call. Its other tools are not in scripts: those for helpers and schedules would not belong to the chat. `codemode check-agent-server` tries the process before each start of the agent. If it fails, the log of the agent has the reason, and `WebSearch` and `WebFetch` stay with the model.
- **Codex has a script tool of its own**, and codemode runs its scripts, so the model does not have two script tools. The variable `CODEX_PATH` names a [launcher](./src/codemode/codex.rs) that starts `codemode codex` in place of Codex. This program starts the real Codex, whose command is in `CODEMODE_CODEX`. A script then has the functions of codemode and also the tools of Codex, such as `tools.web__run(...)`.
- **This way of Codex is under development**, so `codemode check-codex` tries it before each start with a stand-in for the model. It takes some seconds, but only once for each version of Codex. If it fails, the log of the agent has the reason, and Codex gets the tool as Claude Code does, with `mcpServers`. It then loses its own tools by `features` and a list of models without `apply_patch`, both in the variable `CODEX_CONFIG`. The [scenarios](./scenarios/codex-tools.mjs) cover both ways.
- **After the end of a script**, a new error in a file and the end of a background command wake the agent with [`POST /notices`](#requests). If the host does not take the notice, the result of the next script has it.
- After an update of an agent, run [its scenarios](./scenarios/codemode.mjs) with codemode, `run.mjs claude codemode`: new names of tools or settings could give the agent its own tools back, or leave it without any.
- The program is only for Linux. On Windows without WSL, `codemode` of `GET /agents` is `false` for all agents.

### MCP servers for the scripts

The user has one list of MCP servers, and the scripts of [codemode](#codemode) can call their tools in each agent. The program codemode is the only client of these servers. [mcp](./src/mcp/mod.rs) keeps the list and asks the program what the settings show.

| File in `mcp/` | Who writes it | Content |
| --- | --- | --- |
| `servers.json` | The host | For each server the address or the command, its secrets, the line about its purpose, and the tools that are off |
| `logins/` | codemode | The logins, with the ID of the server as the name |

- The variable `CODEMODE_MCP_SERVERS` has the path of the list, for an agent, for `circus codemode` and for the commands of the host. The program reads the list for each script, so a change needs no restart of an agent.
- **The state of a server** comes from `codemode mcp-servers check <id>`, a login from `login <id>`, and `logout <id>` deletes it ([program.rs](./src/mcp/program.rs)). The host stops the program with SIGTERM when the user cancels or changes something. The states are only in its memory, so each host asks for them when it starts.
- **A removed server** can come back for 5 minutes. Then its login goes too, or at the next start of the host.
- **The settings of Claude Code, Codex and OpenCode** can give servers to the list ([found.rs](./src/mcp/found.rs)). The host only reads them and does not look for logins.
- **An agent with codemode loses its own copy** of a server in the list, so that the model does not have the same tools twice. A copy has the same address, or the same command with no other value for a variable. If the server does not work or needs a login, the agent keeps its copy. This counts from the next start of the agent.
- The secrets are only in the file and in the answer to the windows. The host takes them out of each reason of a failure.

### History

The host writes each message, call and compaction to a SQLite file as the agent tells it. It never reads the session files of the agents. Only the [context](./src/context) and the [system prompts](#system-prompts) come from them.

When the interface asks for a replay, the agent tells its conversation to the host. The host [merges](./src/history/merge.rs) it with the file and sends the last part of the result:

- Where both know an item, the agent wins. An item that the agent forgot stays.
- An item with another ID is the same one if its content and its time fit.
- What Pi did without a host is a part of the replay too. The stored entries tell when it happened, and the events tell what is not over yet. An item that only the events have gets the time of the item before it.
- Pi does not change what it stored. So the host marks the last item that is complete, and the next replay compares only the part from there.

The history of a long chat can have hundreds of megabytes, so it is not in memory during a replay. The entries that Pi sends and the items that the host makes from them wait in files without a name ([spool.rs](./src/spool.rs)), and the host reads them one at a time. The system deletes such a file when the host closes it or ends. If the disk fails or is too slow, the rest stays in memory, and `agents.log` tells it.

A fork [has only its own part](./src/history/forks.rs) in the file. The table `forks` has its source and the last item that both share, and the host reads the shared part from the source:

- A call without a result is not shared, and neither is a message that the agent still writes. The fork gets its own copy of them.
- Some agents give the shared messages other IDs in the fork. The interface gets the IDs of the source. The table `fork_cursors` has the cursors of the fork next to these messages, because the agent takes no others.
- If the source goes back to an earlier message, its forks first get a copy of what it loses.
- If a fork has something between the shared messages that the source does not have, it gets its own copy from there on.
- The search finds a shared message in the source. It finds it in the fork only if the request does not have the source.

The interface gets the end of the conversation at once, without the agent: `POST /agents/<id>/history` with `{session, before}` answers `{updates, before}` from the file, also while the agent sleeps, starts or replays. Without `before` it is the last part. The next `before` tells where the older part ends, or is `null` if there is none. Each part begins with a message of the user. A part has no data of the pictures in results of tools, because the interface does not show them.

An extension can show a code block of its language in another way, and the interface can ask which chats have one: `POST /blocks` with `{language, sessions: [{agent, session}]}` answers `[{agent, session, messages: [{from_user, id, text, time}]}]`. `messages` has the messages of the agent with such a block, and each message of the user after the first of them, in their order. A message that an extension or the core wrote in the name of the user is not one of them. It comes from the file too, so no agent has to run. The host does not read the block: it looks for the text ` ```language `, so another language that begins with the same name counts too. The first request for a language makes an index in the file. For a history of 800 MB this takes 5 seconds.

The interface can find words in many chats at once: `POST /search` with `{words, messages, steps, sessions: [{agent, session, before}], limit}` answers `[{agent, session, count, places, hits: [{id, from, quote, time, title, failed}]}]`. Only a call has a `title`, and `failed` is there only when it is true. All words have to be in one message or one step, and capital letters do not matter. `messages` and `steps` tell where to look. A step is a thought, or a call with its input and its text output. `since` and `until` limit the time. With `failed` only the calls that failed count, and `words` can be empty. With `before` only the items before this key count, for the part of a chat that the interface did not load. The newest hit is the first, `limit` cuts the hits of each chat, and `count` and `places` count all of them. `from` is `user`, `agent`, `step` or `circus`: an extension or the core wrote it in the name of the user. A chat without a hit is not in the answer. The search stops when the interface does not wait any more.

The host [reads](./src/history/search.rs) the texts for each search, with connections of its own. An [index](./src/history/index.rs) in the file tells which texts can have the words:

- It has each three letters that follow each other, so a search also finds a part of a word. A text that it names can still be a wrong one, so the hits come from the texts themselves.
- A text that is new or that changed waits for the index, and each search reads everything that waits. The host takes it into the index within 30 seconds. A call waits until it ended.
- The host makes the index of an older history in the background, and goes on after a restart. For 3 GB with 172,000 messages and steps this took 96 seconds and added 9% to the file. A chat could wait up to 0.3 seconds with a change meanwhile.
- In this history a search for a rare word takes 0.01 seconds in place of 0.3. If the disk has to read the file first, it takes 0.7 seconds in place of 4.5.
- For words of one or two letters, and for words that can be in more than an eighth of the texts, the host reads the whole history. Several readers share the pieces of a long chat.
- Triggers in the file keep the index right, so an older host can write into the same file.

During a replay the host tells nothing of the conversation. Then it tells the last part with everything in it, and `replay_complete` has the same `before` in `_meta["app.circus/history"]`.

A small model of the agent writes one line about each finished work in the loaded part of a conversation ([summaries](./src/summaries)). The history keeps the line in the first step of the work, as `_meta["app.circus/workLine"]`.

Work with more calls than `summaries.part_size` in the settings, 10 at first, also gets a line for each part with that number of calls. A part gets its line as soon as its calls end and the agent makes another one, so also while the agent works. The first step of the part keeps it as `_meta["app.circus/workPart"]`: `line` is the text and `last` is the ID of the last step in the part. If no step has this ID, the part ends before the next one or at the end of the work. The model writes the line of the whole work from the lines of its parts. Another part size changes only work without lines.

For a step that the interface knows already, a line comes as an update without `content` and `status`.

The history stays, also when the user deletes the chat, when an agent [closes its helper](#requests) and after `session/delete`. Such a closed chat is only out of sight: the windows do not show it, and a host that starts later does not bring it back. What its agent still says while it ends goes to the history too.

Only the user removes a history: `POST /chats/deleted` [deletes it for good](./src/history/delete.rs), and `circus` has no command for it.

- The messages, the steps, the pictures and all other rows of the chat go in one step. A recording goes too if no other chat has it.
- Forks read a part of their source, so they go with it. The request names the forks that the user saw. If they are other ones now, or if one of the chats is open, nothing changes. A fork that an older host stored has its own copy of all messages, and it stays.
- The text also leaves `history.sqlite` and its log. SQLite writes zeros over the rows that it deletes, but older versions left copies of rows in unused parts of the pages. So the host [clears these parts](./src/history/unused.rs) in the background, also after its next start. Before that it writes the index of the search again without the words of the chat. The chats go on meanwhile. `GET /chats/deleted` tells `clearing` until nothing is left. If the disk is full, the host tries again after an hour.
- The [journal](#journal) is not changed. It loses its old lines when it is full.
- A task keeps what an agent wrote into it, because the task belongs to its project and not to the chat.
- The agent keeps its own copy of the session. The table `deleted` has the agent and the ID of the session, so that late words of the agent do not come back. When the user opens the session again, its history begins again with the copy of the agent.

Only the [pictures in the steps](./src/history/pictures.rs) go away, because they are half of the file. They go when an agent closes its helper, and when the user deletes the chat: a window sends `POST /chats/closed` or removes the row of the chat from the list. The texts, the calls and the pictures of the user stay. A chat that sleeps or that is in the archive keeps all its pictures.

- A closed chat keeps them while a fork of it is open, because the fork reads them from there.
- If the user opens the session again, its agent tells the pictures again, and they stay.
- A host with this rule for the first time takes the pictures of all chats that are not in the list and have no terminal. It waits until the list has a chat. A chat that only the list of another computer has loses its pictures here until somebody opens it again.
- The file does not get smaller. SQLite puts new data into the free space first.

#### Search of the agents

An agent finds its own former work and that of others with `circus history` ([the command](./src/extensions/commands/built-in/history/core.ts), [the requests](./src/server/history.rs)). It uses the search of the interface and reads all conversations of the file, also those of closed and deleted chats.

- What an agent gets is decided by [the check of private projects](#private-projects) and by `agents_read` in the settings: `all` for all chats, which is the first value, `project` for the chats of its project, or `own` for its own chat. A chat that is closed to the agent answers in the same way as one that is not there.
- A text about the command goes to all agents, as the extension `history` ([extensions](./src/extensions/mod.rs)). `history` in `extensions_off` turns off the command and the text.
- The ID of a result is `<agent>/<session>/<step>`. The interface opens a link `#step-<ID>` in an answer at this step. A pipe in an ID is `%7C` there, because an agent writes the ID into a command of a shell.
- A chat without a known project can be private, so no other agent gets it. This is so for the chats that were deleted before the list kept the project of a deleted chat. The answer has their number.
- The searches of the agents themselves are not in the results.
- Without the agent of a terminal, the caller counts as an agent outside of all private projects.

#### System prompts

The history has the system prompt, the tools, the instruction files and the skills of each session, with a new version each time they change ([prompts.rs](./src/history/prompts.rs)). A version is whole and in the file once, also when many sessions have it. No search reads the versions.

- The host looks after the first answer of a session, at the end of each turn, and with the next answer after a compaction or a new start of the agent ([connection/prompts.rs](./src/connection/prompts.rs)). A change that comes and goes within a turn can be missed. A failure stops no turn and is a note in the journal.
- Another date, working folder, Git status or model makes no new version. A new version still has them.
- The sources are the bridge for Pi, the transcript of Claude Code, the session file of Codex and the database of OpenCode. Their formats are not documented, so a format that is not known makes a part missing, and `missing` names it. OpenCode writes neither its own prompt nor its tools. Of Claude Code, the lists that grow while it works, such as the tools that load on demand, are left out.
- After an update of an agent, run the tests `own_…` of [context](./src/context) with `--ignored` on a machine that uses the agent.
- Each new version writes the note `_circus/prompt_changed` with the session into the journal.
- A version has the time from the source, or else the start of the turn that had it first.
- When the user [deletes a history](#history), its versions go too, but not those that another session had.

### Memory

The [memory](./src/memory) has what agents and the user want to keep for other chats, such as a decision and its reason. It is a topic of [`work.sqlite`](./src/work/README.md), so it stays on this machine and has backups. Agents use it with `circus memory` ([the command](./src/extensions/commands/built-in/memory/core.ts), [the requests](./src/server/memory.rs)).

- A record is in a catalog, and a catalog belongs to a project or to the global memory. A catalog has a description and no catalogs in it. A catalog without records is out of sight.
- A record has a name, a summary of one line, a kind (`fact`, `reading`, `interpretation`, `episode`, `decision` or `lesson`), the day that it is about, a text and the chat that stored it. Its number, such as `m12`, stays when it moves. A text links to a record with `[[m12]]`. A writer can also use the catalog and the name, such as `[[notes/Retries]]`, for a record of the same place. The memory stores the number then.
- `circus memory export` gives all records of one place with their texts, and `circus memory import` stores such a file, all or none ([the code](./src/memory/bulk.rs)). An import keeps the date and the first chat of each record. A record with the catalog and the name of an old one corrects it, and an equal one makes no version. The chat gets no entry for an import.
- A record stays when the user [deletes the history](#history) of its chat.
- Each change makes a new version and keeps the old one, with the chat and the time. An undo is a change too. A change needs the version that the caller read, or else it is refused with status 409.
- **There are two places.** Each agent reads the global memory. The memory of a project is only for the agents that work in what belongs together: the outermost project around the chat and all projects in it, as for [the tasks](#tasks). A private project shares nothing with those around it. An agent never reads the memory of an unrelated project, also when that one is not private. With `project` and with `own` in `agents_read` of the settings, an agent reads only its own project and those inside of it, and the global memory.
- An agent writes to its own project, or with `--global` to the global memory. A chat in no project has only the global memory, and a write there without `--global` is refused, so that nothing becomes global by mistake.
- A [clown](#clowns) that is bound to a project counts as an agent of it, and no other rule counts for it. The clowns that are bound to none have a project of their own, which has no row in the list: `clowns`. They share its memory.
- Until 2026-12-31 the memory had a personal part and one of each clown. [The start of the host](./src/memory/former.rs) gives a personal record to the project of the chat that stored it, and the records of the clowns to `clowns`. The other personal records go to `former-personal-memory-<time>.md` in the data folder, which only the user can read, and out of the memory.
- After each change of an agent, its chat gets an entry of the type `memory` with `{number, version}`. The interface finds it with `GET /entries`, shows the change there and offers the undo.
- A text about the command goes to all agents, as the extension `memory`. `memory` in `extensions_off` turns off the command and the text.
- The search compares the first five letters of each word, so it finds other forms of a word too. A word of three or four letters also finds longer ones, and one of four or five letters also finds the word without its last letter. A hit in the summary counts more than one in the name, and that more than one in the text.

#### Records with each message

An agent does not know what is in the memory, so it does not search for it. So it gets the records that match each message of the user. A decision model picks them, if the user chose one. It does not chat: it answers a question with the probability of a yes. Without one, this computer picks a few records and nobody checks them.

1. [The host](./src/connection/recall.rs) starts the search when a message of the user comes, and the message never waits for it. A message of another agent or of Circus starts no search and no model, because an agent can search with `circus memory`. A command, such as `/compact`, starts none either. The search has 20 seconds.
2. [The host](./src/server/recall.rs) takes the 100 best records that `circus memory search` would find for this chat without options, by their words and by [their meaning](./src/memory/meaning.rs). So the size of the request does not grow with the memory.
3. [The decision model](./src/extensions/commands/built-in/memory/judge.ts) compares these with the message and the last answer of the agent. Each model has a limit of its own for a match, because the same number means something else in another model. For a model whose limit nobody measured with real messages, [the memory measures it](./src/extensions/commands/built-in/memory/measure.ts) when the user chooses it. It asks about 32 records of a shop that does not exist, so no text of the user goes out. For Jev this gives the same limit as the real messages, 0.65. A model that picks mostly wrong records there is refused. The limits are in `~/.circus/memory-limits.json`.
4. The names and summaries go to the agent as `<circus from="Memory">`. They stand at the end of the message, if they are ready before the agent gets it, such as for a message that waits behind the work. Else they follow with the result of [the next tool](#records-after-a-tool). [No window shows this block](./src/asides.rs). The chat gets an entry of the type `memory_recall` with `{records: [{number, name}]}`, or with `{failed}` and the reason. `steps` has the milliseconds of each step. An entry with `isLate` has records that the agent did not get, because its turn was over.

- **An agent gets records also without a decision model.** If the user chose none, or if it fails or is not ready after 20 seconds, the agent gets at most 5 records with the note that nobody checked them. They are near to the message by words and by meaning. The entry has `isUnchecked` then, and `reason` if a chosen model failed. With the set of 30 messages, 27 of the 93 records that came this way were right. The user decided on 2027-01-02 that these are better than none.
- **The message, the last answer and up to 100 summaries go to the service of the decision model**, also those of private projects that the chat can read. If the service fails, the host does not try another one, because the user did not choose it for this text. Without a decision model, nothing leaves the computer.
- The meaning comes from a [local model](./src/extensions/commands/built-in/memory/local-model.mjs), harrier-oss-v1-270m of Microsoft in the program llama-server. The host [downloads both](./src/extensions/commands/built-in/memory/local-files.ts) to `~/.circus/memory-model` when agents get records by themselves and there is at least one: 278 MB, checked by hash. A download that stops goes on where it stopped. Until it is there, the search uses only words. The same happens if it fails or needs more than 3 seconds, such as on a busy computer, and the entry tells why in `wordsOnly`. The model ends after 1 minute without a question and then takes no memory.
- **An extension can pick in place of a decision model**, with [`core.addRecordPicker`](../../docs/extensions.md#pick-the-records-of-the-memory), such as by topic. Its ID is `extension:` and its name. The host selects the 100 records also for an extension. An extension that searches itself would have to keep private projects closed, and one fault in it would open them to all chats. So it can only choose from records that the chat can read, and the host refuses each other ID. If it fails, the agent gets the nearest records, as without a model.
- **The user turns it off and on** with `memory_recall` in the settings, which keeps the model, and for one chat with the field `recall` of its row in the list, `on` or `off`. The helpers of that chat follow the settings. While it is off, nothing goes to a model: no message, no summary, and no record gets a vector.
- After a rest, both models need some seconds to start. So a window sends `POST /memory/wake` when the user begins to write or to speak, without the text.
- **Each decision model works with a key of its service, and no agent needs Pi for it.** There are [known services](./src/extensions/commands/decisions.mjs), such as TypeSafe, OpenRouter, OpenAI and Google, and the user can add each other model with its address, also one on the own computer without a key. [Three protocols](./src/extensions/commands/decision-protocols.mjs) are there: System One, which Jev and most servers speak, the Decisions API of OpenAI and the one of Google. The added models are in `~/.circus/decision-models.json` without their keys. The models of [the installed Pi](./src/extensions/commands/decisions-of-pi.mjs) with its login are only one more source.
- `memory_model` in the settings has the ID of the chosen model, `local` for this computer or `nobody`. Without it, this computer picks the records.
- **The user sets how the records are picked**, in `memory_rules` of the settings ([the code](./src/memory/rules.rs)):
  - `most`: at most so many records, 5 without a choice and up to 20. Records that nobody checked stay at most 5.
  - `strictness`: `sure` and `more` move the limit of the model by half of the way to 1 or to 0, so they work for each model. With the records of the shop and Jev 1.14, `sure` found 12 of 14 with no wrong one, `normal` 13 with none, and `more` all 14 with 9 wrong ones.
  - `wishes`: what the user prefers, in own words. The model gets it with its question, and then also the kind, the date and the catalog of each record. The known limits were measured without this, so the question stays the same for a user without wishes. It works best for what to leave out.
  - `catalogs_off` and `kinds_off`: what gives no records. The settings name these and not the allowed ones, so a new catalog gives records.
- **A project can have its own choice** of the model and of these rules, in `memory_projects` by its row in the list. It counts for the projects inside too, until one of them has its own. It begins as a copy of the choice for all projects, and later changes of that one do not reach it.
- `POST /memory/trial` does the same search for a message that nobody sent, as for the first message of a new chat in a project. No agent and no chat gets its records.
- `POST /memory/model/save` adds or changes a model of the user, and `POST /memory/model/remove` removes one. A model is saved only if it answers. No answer has a key: `own.hasKey` tells only if there is one.

##### Records after a tool

A hook of the agent asks the host after each tool with `POST /memory/later`. The agent reads the answer together with the result of the tool, so it starts no turn, and no agent shows it as a message.

| Agent | [The hook](./src/later/mod.rs) |
| --- | --- |
| Claude Code | `PostToolUse` in the settings of the session. It runs `circus agent-host later` |
| Codex | `PostToolUse` in `CODEX_CONFIG`, with the same command |
| Pi | `tool_result` in the [bridge](./src/extensions/bridge.js) |
| OpenCode | `execute.after` in [a plugin](./src/later/opencode.js) |

- The records belong to the turn of their message. The host drops them when the agent rests, when the user stops it, and when the process ends. Two messages in one turn keep their own records, and the text quotes the message.
- Only one of several tools that end together gets the records. A subagent and a fork get none.
- A hook waits 0.3 seconds for the host, and Claude Code and Codex end the command after 2 seconds. A hook without an answer leaves the result as it is.
- The hooks of the user and of a project run too, because the host only adds one.
- An agent has its hook from its start, and the start file of the session keeps this for the next host. A process from before that has none until it starts again. The host then searches only for a message that waits behind the work, because its records can still go with it. For the others nothing goes to a model, and the chat shows nothing. After the first question of a hook, such as after a reload of Pi, the host searches for each message.
- **Codex runs a hook only after somebody trusts it.** The host [gives this trust](./src/later/codex.rs) only for its own command, and only when a chat of Codex starts while something picks records for the agents, which is so until the user chooses nobody. A chat that ran before the choice gets no records until its process starts again. Codex writes the trust to its `config.toml` as one entry in `hooks.state`. The host removes the entry when no chat gets records any more, and changes no other line.
- Pi and OpenCode have the text in the result of the tool, so the host takes it out before a window sees it.

### List of projects and chats

All windows and apps on a computer show one list, so the host has it. It asks no other machine for a list: a chat there is a row of this one.

- A row has an `id`, a `kind`, a `parent`, a `position` and `fields`. The host understands only [the field `private` of a project](#private-projects). It keeps what it does not understand, so an older app does not remove what a newer one wrote.
- A project that the user closed keeps its row with `closed: true`. The windows do not show it, and for the host it is a project as before: its instructions, memory and tasks stay, and so do the rules of a private one.
- `identity` is a text that only one row can have, such as the session of a chat. If two windows add the same session, the second one gets the ID of the first row.
- A part is a value beside the fields, such as a draft or a comment. A window names the `rev` that it began `from`, and a change that came meanwhile stops it. The window then joins the two texts, because only it understands them.
- Each change is an operation with an ID of the window. The same ID has an effect only once, so a window can send it again after a lost connection.
- The table `changes` has the values from before each operation: at most 30 days, 5,000 operations and 5 MB. It has no parts, and only the size of a value above 4 KB. A removed row leaves its ID, so that a window that was away does not add it again. It also leaves its parent, its `identity` and `private`, so that the stored conversation of a private project stays closed.
- `rev` grows with each change. The note `_circus/list_changed` in the journal has only this number, because the journal is no place for texts of the user.

The first operation of a day, each import and each restore make a backup. The newest 7 stay, and an empty list makes none. The host renames a damaged file to `list.sqlite.damaged-<time>` and takes the newest good backup. The list then has the same ID and another `generation`, and each window sends its last copy to `/list/restore`. That adds what is missing and takes what is newer than the backup, but it removes nothing. So a chat that the user removed after the backup can come back.

### Private projects

A project with the field `private: true` closes itself and all that is in it to every agent outside of it. The memory, the search, the copies and each other thing that gives the data of one chat to another one ask [the same check](./src/list/access.rs). A window asks nothing: it shows everything to the user.

```rust
let caller = Caller::in_terminal(keepers, request.terminal.as_deref());
let view = list.view(keepers.helpers()?, store.closed_chats()?)?.with_homes(clowns.homes()?);
if view.chat(&caller, &chat) == Access::Open { /* it can read this chat */ }
if view.has_closed_to(&caller) { /* the answer has LEFT_OUT */ }
```

| Caller | What it reads |
| --- | --- |
| `User` | Everything. Only a request of a window is one, never a request that names no caller |
| `Agent` | Itself, all usual projects, and each private project that it is in, with the usual projects inside. A private project inside that one is closed again. An agent of the project around a private one is outside |
| `Unknown` | The usual projects. It is a caller without a terminal, or with a terminal without a chat. A copy that leaves the computer asks as this one |

- Make a new `View` for each request. A chat that moves then follows its new project at once.
- A helper without a row in the list is where its owner is. A removed chat or project stays where it was.
- `Access::Unknown` is a no: nothing tells the project of this chat, so it can be a private one. This is so for a chat of another computer and for a chat that was removed before the host kept its place.
- `has_closed_to` does not depend on what the caller looked for. An answer that says only sometimes that something was left out would tell that a private project has it.
- It is a rule for `circus` and no wall. An agent with a shell can still open the files of the project and of the host.

### Tasks

The agents keep their tasks and the steps of their work in [`work.sqlite`](./src/work/README.md), in the topic `tasks` ([tasks](./src/tasks), [the requests](./src/server/tasks.rs), [the commands](./src/extensions/commands/built-in/tasks/core.ts)).

- A task has one chat at most, and a chat has one task at most. Only the agent of a task ends it, and not without a Verification. A helper without a task reads the one of its owner. It can take another one, so a manager can give each helper its task.
- A task becomes free when its chat goes to the archive or is deleted, or when its agent crashed or cannot start again. Its texts and steps stay. If the chat comes back before another one takes the task, it gets the task again. A chat that sleeps keeps its task, also after a restart of the host or of Herdr Core.
- The host learns of a crash only while it is connected to the agent. After a crash without a host, the task is free when the chat is closed or when its agent cannot start.
- The steps belong to the task, or to the chat while it has none. They move into the task that the chat takes. A chat that gets a new session keeps its task and its steps, because its row in the list stays the same.
- The finished steps go with `circus todo clear`, and by themselves when all are done and the agent adds new ones. The log of the task gets one line with their texts. A chat without a task keeps nothing of them.
- The texts of a task have a `version`. An agent replaces a text only with the version that it read. Status 409 tells that another agent was faster.
- The number has a prefix from the name of the project, such as `SHO-12`. It is unique on one machine. The ID behind it is unique everywhere.
- An agent finds only the tasks of the projects that it [can read](#private-projects). A chat of a private project that works on a task outside of it has no name there. A window shows all and changes nothing. It reads them again after the note `_circus/work_changed` with the topic `tasks`.
- A milestone belongs to a project and to all projects inside it that share with it. It has a name, a description, an order and a date, and it is open or finished ([milestones.rs](./src/tasks/milestones.rs)). A task keeps the name of its milestone, so a host from before the milestones can use the same file. If such a host leaves a name without a milestone, the next host makes one.
- A task can have a parent. A part without a milestone counts for the one of the nearest task above it ([tree.rs](./src/tasks/tree.rs)), and `milestone_from` names that task. The count of a milestone leaves out canceled tasks and the tasks with parts, because their parts are the work. Each reader gets the count of what it can see. A task outside of the private projects cannot have a private parent.
- `circus tasks edit` changes several tasks in one step, or none of them if one cannot change. The log of each changed task gets one line.
- `circus tasks import` brings the tasks of a [Linear project](./src/tasks/linear) with their links and comments, each one once. They keep their numbers. If a task of Circus has the same number, it gets a new one, and its log tells the old one. A second import gives the tasks from before the parents their parent from Linear, once. The requests go through `circus linear`, so they use the account that the user selected for the folder of the chat.
- `circus tasks restore` gives tasks the texts and the log lines of [a JSON file](./src/tasks/restore.rs), such as an export of an earlier tool. It fills only empty texts, so it can run again. `circus tasks ls` tells with `kept_here` that the tasks of the project came from Linear, so an agent makes new ones here.
- After the import, Circus is the main place of these tasks. Only the new tasks of the GitHub receiver still come from Linear: every five minutes one request for each workspace asks for them. A change of a task in Linear does not come here.
- **A new task belongs to the project of the chat, and the list shows the tasks of the whole.** The whole is the outermost project around the chat. So the chats in two inner projects of `Circus` see the same list. A private project ends this: what is in it shares nothing with the projects around it, and its tasks leave their list as soon as the user makes it private. `--project` names a smaller part. In `GET /tasks`, `project_id` is the project of a task and `shared_in` is the whole.
- `circus tasks copy on` gives Linear a copy of the tasks of a project. It is off at first. The first call only [tells what would go to Linear](./src/tasks/linear/copy.rs), and the copy starts when a second call confirms the same number of tasks. An issue that Linear sends to another service, such as GitHub, gets no copy, because a public issue would show it. Once in a minute the host sends each changed task with one change. A task of an inner project goes to the Linear project of the nearest project that has one. The host first reads the issue and sends only the fields that are different. If somebody changed one of these in Linear since the last copy, it stays as it is there, and `linear.fault` tells it. The text of an issue that mentions a person stays too, because the API gives only the name and the mention would be lost. If Linear refuses a change, `linear.fault` of the task has the reason, and the host tries again later, at most six hours after the last try. The copy of a new task has a number of its own in Linear, and its title begins with the number of Circus. An imported task has its copy in the issue that it came from. The milestones go before the tasks, and one with the same name in Linear becomes the same milestone. A task goes before its parts.
- A private project has no copy. The copy goes off when the user makes the project private, and it stays off when the project is open again. What is in Linear stays there.
- The host adds a short text about the tasks to the system prompt of each agent ([words.rs](./src/tasks/words.rs)), so the agent knows where to look.
- After a completed compaction the host gives the agent its task again: the title, the description, the State and the open steps ([again.rs](./src/tasks/again.rs)). A chat without a task gets its steps. A long text is cut and names the command for the rest. The text comes after the next tool call, because until then nobody knows if the agent goes on. If the agent ends its turn first, the text waits for the next message of the user, so it never starts work ([compactions.rs](./src/connection/compactions.rs)).

### Agents that outlive the host

The host does not start the agent of a session itself. For each session it starts a keeper in a terminal of Herdr Core: `circus-host keep <folder> <session>`. `circus-host` is a link to `circus` in the folder of the sessions, and `circus` knows its task by this name. The keeper reads the command and the environment of the agent from `<session>.start`. It runs the agent, passes lines between the agent and the host, and writes them to a file. A terminal of the core outlives a restart of the core, so the agent outlives both the host and the core.

The next host that resumes the session connects to the keeper and reads what the agent said meanwhile. When the agent is idle, the host tells the keeper what it can forget. The files are in `sessions/` and go away with the session. `session/close` ends the agent of this session and its keeper.

A question that nobody answered, such as a permission, comes again after the replay. While it waits, the host opens a session of an ACP v2 agent itself, with the last setup and state that the agent told. The agent does not get the `session/resume`, because Codex would cancel its turn.

A keeper drops a host that does not read for 10 seconds, and the agent works on. The host then writes `Lost the connection to the keeper (session <id>)` to the journal. The session is no longer open in the host until the interface resumes it with a replay.

A slow disk alone does not stop the host from reading: up to 32 MB of lines from all agents wait in its memory for the journal and the history. When they are full, the host reads only about 256 KB in 5 seconds from each agent until the disk goes on. An agent that prints more waits.

### Clowns

A clown is a permanent agent of the user with one chat and a home, `~/.circus/clowns/<name>`. [This module](./src/clowns/mod.rs) keeps what Circus knows of it.

- **The home belongs to the clown.** The host writes `AGENTS.md` with the name and the task, and `CLAUDE.md` that includes it, only when the user makes the clown. The home is no sandbox. It stays after the clown is deleted, and the next clown of that name gets `<name>-2`.
- **A chat becomes a clown** with `POST /clowns` and its `session`: the clown works on in the folder of the chat, `works_in`, and the project of the chat, if it has one, is in `project`. The agent learns that it is a clown with the next message.
- **A clown is not a part of a project.** The list shows it apart from the projects. It can be bound to one: then it has the row of the project in `project` and its folder in `works_in`. Its sessions and the runs of its routines open in this folder, so it reads the `AGENTS.md` of the project, and the host writes nothing there. Its home stays its own, and the text of its own `AGENTS.md` comes with [its instructions](./src/clowns/in-project.md). An ACP agent that advertises `additionalDirectories` gets the home there, so it reads and writes it without a question. For the memory, the chats and the history it counts as an agent of the project: no other rule counts for it. `Clowns::homes` gives this project to its chats, wherever their rows stand. The clown stays when the project goes, and the interface removes the binding then.
- **An agent makes a clown** with `circus clowns new`. The host opens its chat, stores the clown with this session and gives it the first message. So the windows find it with its chat, and it works also while no window is open. The folder is [the one in which new work in the project begins](./src/list/folder.rs).
- **The same text for all clowns** is [prompt.md](./src/clowns/prompt.md). It goes to the instructions of the agent each time a session of a clown opens, so an update changes no file of a clown. Claude Code and Codex keep the text that a conversation began with, and OpenCode takes no instructions for one session. So [the host remembers](./src/clowns/told.rs) which text each conversation has. If it is not the current one, such as after a new name, the next message for the agent brings the text once, and no window shows it there. After a compaction it comes again if the agent itself has another one.
- **The session** comes with the first message, because the agents store no session without one. The interface puts the ID of the clown into `_meta["app.circus/clown"]` of `session/new`, and then writes the session into the clown. Later the host knows the clown by its session. A helper in the same folder is no clown.
- **A clown changes its agent** as [each chat](#another-agent-in-a-chat) does. The interface writes the former sessions into `former` of the clown. They count as its chats for [the access](#private-projects), and no history of them goes while nobody deletes the clown.
- **What it sees** is what each other agent of the project to which it is bound sees. The clowns that are bound to none are together in the project `clowns`. A run of a routine is where its clown is. See [the check of private projects](#private-projects).
- **A built-in clown** comes with Circus. The interface has its name, its look and its task, and the host keeps only its key in `built_in`. It is made once. After that the host gives it as the user left it, so it does not come back from the archive by itself. A deletion puts it into the archive without its chat.
- **The icon** can come from the clown while `chosen` is false. The interface sets `chosen` when the user chooses an icon, and takes it back when the user permits a new one.

### Another agent in a chat

The user can change the agent of each chat while it goes on, also of a [clown](#clowns). The chat keeps its name, its place, its task and its steps, because they belong to its row in the list and not to its session.

- **A new agent works in a new session, and an agent that was there before in its former one.** The interface puts `_meta["app.circus/follows"]`, the former sessions of the chat with the oldest first, into `session/new` or `session/resume`. Each is `{agent, session, until}`, and `until` is the time when the chat went on with another agent. A session to which the chat came back is there once for each time.
- **[The host owes the session its past](./src/clowns/follows.rs)**, also over a restart: the first message that is no command brings it, hidden from the windows, and again after an error. An agent that comes back gets only what came after its own last time. If its session is gone, the interface opens a new one, and that gets all of it.
- **The past is [what the last agent has in its context](./src/history/carried.rs)**, from our own history: the last session from its last compaction on, or else the ones before it too, without thoughts and pictures. It takes at most half of the context of the new model, as far as the host knows its size: what the agent tells now, or told before for this model, or else 128,000 tokens. It never has more than 900,000 characters, because Codex refuses a longer message. As long as all of it fits, each step is whole. Otherwise the oldest steps become short first, then their results go, and then the oldest messages. The text names the `circus history` command for what is missing.
- **The text says what is different now**: the tools in it were of another agent, files can have changed, and a permission of the user does not count again.
- **The next agent gets the helpers** and the programs in the background, with the news that the first one did not get, and its owner if the chat is a helper itself. The interface closes the former session with `_meta["app.circus/goesOnIn"]`, the ID of the next one, after that one took the message. So a new agent that does not start changes nothing. Helpers on other machines stay with the former agent.
- **The former sessions count as the chat** for [the access](#private-projects): its row has them in `former`, as `{harness, session, until}`.

### Routines

A routine is work that a [clown](#clowns) does at set times. [The routines and their runs](./src/routines/mod.rs) are in `work.sqlite`, in the topic `routines`. [The runner](./src/server/runs.rs) in the host starts them, so they also run while no window is open. The clown makes and changes them with `circus routines`, and the user can switch, start, undo and delete them in the window.

- **The time** is that of this computer: once, at an interval or at a time of some days. The next start is in the file, so a start whose time passed during a sleep or without a host comes once, as soon as possible. A routine never runs twice at the same time. A clown in the archive starts nothing by its schedule.
- **A run is a chat of its own**, a fork of the chat of the clown or, with `clean`, a new one. It has the options of the clown, except the `model` and the `level` of the routine. The next host follows a run that works on. It opens the helpers of the run that are awake, so that it knows which of them work. An agent that lost its work in the restart gets one message to go on, in the same chat. A run that did not get its task yet gets it from the next host.
- **The end** comes when the agent rests, no command of it runs in the background and no helper of it works. A request of the agent, or a `question` block in the last message, makes the run wait for the user. An error, a stop by the user, the end of the process and `circus routines failed` make it fail. Three failures in a row pause the routine.
- **The result** is the last message, or the reason of the failure. It goes into the chat of the clown as an entry of the type `routine-result`, which starts no work. `tell` limits this to important results and failures, or to failures. A host that ends before the entry is there or before the chat of the run closed leaves this to the next one, and the entry comes only once. The host adds the results of the kept runs to the next message for the agent, and hides them in what the agent tells of that message.
- **The chat of a finished run closes** and leaves the list, and its history stays. One that failed or waits stays open. The host keeps the last 20 runs of each routine. The user can open them from the routine, so the pictures in their steps stay. They go when the run leaves the list or the user deletes the routine or the clown.

### Chats in circus

The terminal of a chat behaves like the terminal of an ordinary agent, with each of the four agents.

| Command | What happens |
| --- | --- |
| `circus ls`, `circus get`, `circus wait` | The keeper tells the core the agent, the title of the chat and its status. It makes them from the output of the agent, so they are right without a host too |
| `circus send` | The message goes to the host, which sends it as a message from the window. During work it steers the agent |
| `circus work` | It is a command of the app. An agent gives its own chat a name, with `POST /titles`, and tells that it finished the task of its user, with `POST /chats/done`. A name that the user chose in the window stays. OpenCode refuses a name |
| `circus clowns new` | An agent makes a [clown](#clowns) that is bound to its project |
| `circus clowns icon` | A [clown](#clowns) gives itself an icon |
| `circus routines` | A clown keeps its [routines](#routines), and a run says that its result is important or that it failed |
| `circus history` | An agent finds and reads what happened in the chats, see [Search of the agents](#search-of-the-agents) |
| `circus memory` | An agent finds and stores what all chats of a project need, see [Memory](#memory) |
| `circus instructions` | An agent reads and changes what the user tells all agents or those of a project, see [Instructions of the user](#instructions-of-the-user) |
| `circus interrupt` | Stops the turn, as in the window. Without a host it does nothing |
| `circus read`, `circus attach` | The conversation as plain text. What you type in an attached terminal goes to the agent after Enter |
| `circus sleep`, `circus wake`, `circus restart` | The core runs the keeper again with the same session. Pi starts at once. Another agent starts when a host opens the session, because only a host can do that, so until then it takes no memory |

A new chat can sleep after its first message. Before that there is no session to open again, and `circus sleep` refuses.

A program that the agent starts with `circus run` is a child of its chat. The sandbox of Codex blocks this command, except in the mode **Full access**.

A message stays in `<session>.mail` until the agent takes it, also when the agent or the host ends before that. The next host sends it again with the same `idempotencyKey`, so Codex and Claude Code never get it twice. If no host has the session open, the keeper asks the host at `host.sock` to open it. If no host runs, the message waits for the next one.

The core types its notes about helpers into the terminal, and also what other agents and scripts send. Before such a message it types `ESC [ = 1 ~`, and only for a keeper. The host remembers the words in the history as a message of the core, so it does not count as an answer of the user, also after a restart. A message of the agent that owns the chat has no mark, because the owner answers its helper in the place of the user. With `notes = false` in the configuration of the core, no message of an agent has a mark.

The core puts a chat to sleep after 10 minutes of rest. It stays awake while the agent works or asks something, while a child of its terminal runs, such as a helper or a command of Pi, while Claude Code or Codex runs work in the background, and while a process that the agent left behind with `nohup` or `setsid` is alive. The next message wakes it, and so does the note about a helper that needs it. A [terminal of the user](#terminals-of-the-user) goes on without the agent and never sleeps.

### Limits of kept agents

- A prompt that waits in the host for OpenCode is lost with the host. ACP v1 has no queue.
- A host that ends during `session/new` can leave a process that no session leads to.
- A new keeper runs only for new processes. A running one keeps the program that it started with. One from before the mark of the core ignores it, so there a note still counts as a message of the user.
- The live output of a `!command` of the user is lost if the host ends during it.
- During a long run without a pause, the file can grow to tens of MB.

### Pi converter

| Part | What it does |
| --- | --- |
| [mod.rs](./src/pi/mod.rs) | Answers the ACP requests and opens, forks and closes sessions |
| [session.rs](./src/pi/session.rs) | Runs one session: its Pi process, prompts, options and events |
| [stored_entries.rs](./src/pi/session/stored_entries.rs) | Uses the stored entries: the replay, the cursors, the tree and the way back |
| [rpc.rs](./src/pi/rpc.rs) | Sends commands to Pi and finds their answers |
| [events.rs](./src/pi/events.rs) | Translates each event of Pi. It has no process, so tests can call it alone |
| [history.rs](./src/pi/history.rs) | Makes the replay and the session tree from the stored entries |
| [stored.rs](./src/pi/stored.rs) | Lists the sessions of one folder with the session manager of the installed Pi |
| [queue.rs](./src/pi/queue.rs) | Knows which prompt waits, and takes one back |
| [dialogs.rs](./src/pi/dialogs.rs) | Turns the questions of extensions into forms |
| [config.rs](./src/pi/config.rs), [content.rs](./src/pi/content.rs), [tools.rs](./src/pi/tools.rs) | Convert the options, message content and tool calls |

### ACP agents

Codex, Claude Code and OpenCode can hold many sessions in one process, but the host starts a process for each one. A crash, a restart or the end of a session leaves the others alone.

| Part | What it does |
| --- | --- |
| [mod.rs](./src/acp/mod.rs) | Sends each request to the process of its session, and starts one if there is none |
| [members.rs](./src/acp/members.rs) | Knows which process has which session |
| [member.rs](./src/acp/member.rs) | Runs one process and its requests that wait for an answer |
| [dialect.rs](./src/acp/dialect.rs) | Hides from the others if a process speaks ACP v1 or v2 |
| [facts.rs](./src/acp/facts.rs) | Knows the last setup, title and state of a session |

One more process has no session. It answers the requests that belong to no session, such as `session/list`, and ends with the host. Only `quota/status` goes to the newest process with an open session if there is one, because Claude Code knows its limits only there.

### ACP v1 converter

| Part | What it does |
| --- | --- |
| [converter.rs](./src/acp_v1/converter.rs) | Turns the requests of the interface into v1 |
| [answers.rs](./src/acp_v1/answers.rs) | Turns the messages of the agent into v2 |
| [updates.rs](./src/acp_v1/updates.rs) | Translates each update. It has no process, so tests can call it alone |
| [session.rs](./src/acp_v1/session.rs) | Holds the state of one session and its waiting prompts |
| [setup.rs](./src/acp_v1/setup.rs), [tools.rs](./src/acp_v1/tools.rs) | Convert the capabilities, options, commands and tool calls |
| [wire.rs](./src/acp_v1/wire.rs) | Sends messages to the agent and writes both directions to the journal |

[What ACP v1 needs](./protocol/README.md#what-acp-v1-needs) lists the differences between the versions.

Both converters translate every record of an agent or skip it with a reason. A record that they do not know becomes a problem in the journal, so a new version of an agent cannot lose data in silence.

### Journal

Each line is one JSON object with `seq`, `time`, `agent` and `direction`. The other fields depend on the line:

| Field | Meaning |
| --- | --- |
| `message` | An ACP message |
| `native`, `session` | A raw record of Pi or of an ACP v1 agent, and its session |
| `text` | A note of the host or a line of the error output |
| `cause` | The `seq` of the line that this one was made from or answers |
| `skipped` | Why a raw record has no ACP message |
| `problems` | What breaks the schema, or that the converter does not know the record |

A thread of its own writes the journal, so no agent and no interface waits for the disk. An interface gets the newest lines from memory and the older ones from the file, so the memory of the host does not grow with the journal. If a write fails, for example on a full disk, the file misses these lines. The numbers of the others stay, and `agents.log` names the missing ones. Each start of the host makes a new file, and so does each 64 MB. All files together have at most 1 GB, also those of former runs: before a new file, the host removes the oldest ones. So the records of a busy day are gone after some hours. A new file does not repeat what an agent did before this host. A line tells the number of these events, and the file of the former host has the ones that it heard. What happened while no host ran is in no file. For the stored entries of a session of Pi, the file has only their number if the host reads all of them or if the answer is longer than 1 MB.

An interface that connects after the first files are gone still gets the [lines that count](./src/journal/lasting.rs), with their old numbers: the requests without an answer, what the agent can do, its last limits and login (`quota/status_update` and `auth/status_update`), the end of a session, and its last title, options, commands, usage, queue, status and widgets. The conversation itself comes with a replay (`session/resume` with `replayFrom`). After a replay the host also tells the open questions of the agent again, with the same ID.

The host also uses [one heap for all threads](./src/program.rs). With the heaps of glibc for each thread, a replay of a recorded run took 1.3 GB instead of 0.3 GB.

### Requests

| Request | Result |
| --- | --- |
| `GET /agents` | The agents, their protocols, which of them run, and which of them can work with [codemode](#codemode) |
| `POST /agents/{id}/messages` | Sends one JSON-RPC message. Starts the agent if it does not run. The ID of a request must be unique, such as a UUID |
| `POST /agents/{id}/stop` | Ends all processes of the agent |
| `GET /agents/{id}/context?session=…` | [What fills the context](./protocol/README.md#what-fills-the-context) of an open session: the parts with their sizes and their text, and what was only in the last request. `null` if the agent tells only the total or does not run. The journal does not have the answer |
| `GET /agents/{id}/prompts?session=…` | `{versions: [{since, changed: [{kind, name}], missing}]}`: when [the system prompt](#system-prompts) of a chat changed, and which parts. The first version has no changes |
| `GET /agents/{id}/prompts/changes?session=…&since=…` | `[{kind, name, before, after}]`: the texts that changed in the version from this time. `before` or `after` is `null` for a part that is new or gone |
| `GET /registered` | The [agents of the user](#agents-of-the-user): `{agents: [{id, name, command, env, icon, version, extension}], problems: [{file, id, message}]}`. `version` is only there for an agent that Circus installed, and `extension` names the extension that brings it |
| `PUT /registered/{id}`, `DELETE /registered/{id}` | Saves `{name, command, env}` after the agent answered, and tells what it said: its protocol, name and version. Or stops the agent and removes it with its installed program |
| `GET /registry` | The agents that the user can add: `[{id, name, vendor, description, website, icon, version, program, way}]`. `program` is the one in `PATH`. `way` is how Circus installs it: `{kind}` with `npm`, `archive` or `uv`, and `null` if the user must do it |
| `POST /registry/{id}` | Adds this agent, and installs it or its new version if there is no program of the user. The answer comes after the agent answered |
| `GET /mcp` | The [MCP servers for the scripts](#mcp-servers-for-the-scripts): `{servers: [{id, name, note, on, address, is_web, secrets, state, reason, url, login, account, tools: [{name, description, changes, on}]}]}`. `state` is `off`, `connecting`, `login`, `waiting`, `failed` or `ready`. While it is `waiting`, `url` is the page for the browser. After each change the journal has the note `_circus/work_changed` with the topic `mcp` |
| `POST /mcp` | `{name, address, note, secrets}` adds a server. `address` can be a command, and `secrets` has `NAME=value` on each line: variables for a command, headers for an address. A name of a function that scripts have already, such as `bash`, is refused. The answer is `{id}` |
| `POST /mcp/{id}` | Changes `on`, `note`, `secrets` or one tool with `tool: {name, on}` |
| `POST /mcp/{id}/retry`, `/login`, `/cancel`, `/logout`, `/remove`, `/restore` | Connects again, starts or stops a login, deletes the login, removes the server and takes this back |
| `POST /mcp/check` | Asks again for the state of all servers that are on |
| `GET /mcp/found`, `POST /mcp/found` | The servers in the settings of the agents: `{servers: [{key, name, address, agents, is_there}]}`. `{keys}` copies some of them |
| `GET /memory` | The whole [memory](#memory) for the window of the user: `{catalogs: [{id, project, name, description}], records: [{id, number, version, project, catalog, name, summary, kind, date, text, from, added}]}`. `project` is the row in the list, or `global`, or `clowns` for the clowns in no project |
| `GET /memory/steps?number=…&limit=…` | The changes of one record or of all, the newest first: `[{number, version, time, what, by, now, before, place}]`. `place` is `{project, catalog}`, as in `GET /memory`. `what` is `added`, `corrected`, `moved`, `deleted` or `undone`, and `by` is `null` for the user |
| `GET /memory/models` | The decision models that can pick the [records with each message](#records-with-each-message), the chosen one and the state of the local model: `{chosen, rules, projects: {id: {chosen, rules}}, models: [{id, name, by, isReady, keyPage, extension: {name, about, uses}}], local: {state, received, total, reason}}`. `state` is `missing`, `loading`, `ready` or `failed` |
| `POST /memory/model` | Chooses `{model}`, or nobody with `null`. The host tries the model first, and refuses one that does not answer with status 400 |
| `POST /memory/rules` | Changes [how the records are picked](#records-with-each-message): `{rules: {most, strictness, wishes, catalogs_off, kinds_off}, project}`. Without `project` it is for all projects. `POST /memory/model` takes a `project` too |
| `POST /memory/own` | Gives a `{project}` its own choice or takes it away: `{project, isOwn}` |
| `POST /memory/trial` | What an agent in the `project` would get for a `message`: `{records: [{number, name, summary, score}], isUnchecked, reason, wordsOnly, steps}`. `score` is `null` without a decision model and for an extension that gives none, and `steps` has the milliseconds of each step |
| `POST /memory/wake` | Starts the models for the [records with each message](#records-with-each-message), because the user begins to write in the `{chat: {agent, session}}`. A new chat has no session, so without `chat` only the settings decide. The answer comes at once |
| `POST /memory/later` | The records for the message that this `{agent, session}` works on, for [its hook](#records-after-a-tool): `{text}`, once, or `null` |
| `POST /memory/key` | Saves the `{key}` of a `{service}` for all extensions. The host tries it first, and refuses one that does not work with status 400. Without a key it forgets the saved one |
| `POST /memory/list`, `/memory/search`, `/memory/show`, `/memory/add`, `/memory/correct`, `/memory/delete`, `/memory/undo`, `/memory/catalog` | What `circus memory` asks for the agent in the `terminal`. With `user: true` a window asks for the user, who can read, correct, delete and undo everything. New records and catalogs of a project come only from its agents |
| `POST /history/search`, `/history/show`, `/history/prompt` | What `circus history` asks for an agent, see [Search of the agents](#search-of-the-agents) |
| `GET /branch?path=~/dev/shop` | `{branch}`: the Git branch that is checked out in the folder, or the start of the commit without a branch. `null` outside of a repository |
| `POST /blocks` | The messages with a code block of one language in many chats, see [History](#history). Status 422 if the language has other characters than small letters, digits and `-` |
| `POST /calls` | A tool of ours that runs scripts for an agent tells a call that a script made: `{folder, script, call}`. `script` is `{call}` with the ID of the call of the agent, or `{session, code}` if the agent does not tell the tool this ID. `call` is `{id, name, input, status, result: {content, details, structuredContent}, startedAt, durationMs}`, with everything that is known until now. The part of `id` before the last slash is the same for all calls of a script. The names, inputs and details are those of the tools of Pi. The interface gets it as a call with `_meta["app.circus/parentToolCallId"]`. The answer is `{call}`: the ID of the call of the agent. Status 409 if no open chat has that call yet: send it again a short time later |
| `POST /notices` | The same tool tells the agent what happened after the end of a script, such as a new error in a file or the end of a background command: `{script, text}`, with `script` as in `POST /calls`. The agent gets the text as a message `<circus from="Codemode">…</circus>`: at once if it works, else it starts to work. Status 202 if the agent gets it. Status 409 if no open chat has that call. A chat that sleeps does not wake up |
| `GET /chats/done` | The chats whose agents finished the task of their user: `[{agent, session, time}]`. A chat leaves the list with the next `session/prompt` from an interface. After each change the journal has the note `_circus/done_changed` |
| `POST /chats/done` | The agent finished its task: `{terminal}`, with its own terminal. The answer has the chat: `{agent, session}`. Another call gives it a new `time` |
| `GET /instructions` | The [instructions](#instructions-of-the-user) that are not empty, and those for all projects: `{instructions: [{place, version, text}]}`. `place` is the row of the project or `global`, and `version` is 0 if there was never a text. After each change the journal has the note `_circus/work_changed` with the topic `instructions` |
| `POST /instructions/show`, `/instructions/steps` | One text, also an older `version`: `{instructions: [{place, version, text, project, is_own}]}`, or all its changes, the newest first: `{project, steps: [{version, time, what, by, text, before}]}`. `place` is `"global"`, `"own"` or `{row}`. An agent names its `terminal`, and a window sends `user: true`. Only a window can name a row. Without a `place`, an agent gets all that count for its chat |
| `POST /instructions/change`, `/instructions/undo` | Changes the text of a `place` from the `version` that the caller read, with the whole `text` or with `old` and `new` for a part that is there once. The undo takes back the change that made this `version`. The answer is the new text |
| `POST /projects/contents` | What belongs to the `{projects}`, a list of rows: `{tasks, records, instructions}`, each a number |
| `POST /projects/delete` | Removes the tasks, the memory and the instructions of the `{projects}` for good. The window removes the rows from the list after it. The same request again does no harm |
| `GET /clowns` | The [clowns](#clowns), the oldest first: `[{id, version, folder, works_in, built_in, name, agent, session, model, level, icon, color, chosen, archived, project, former}]`. After each change the journal has the note `_circus/work_changed` with the topic `clowns` |
| `POST /clowns` | Makes a clown with its home: `{name, task, agent, model, level, icon, color, project, works_in, session}`. Only `name` and `agent` are necessary. A clown that is bound to a project needs `project`, its row in the list, and `works_in`, its folder. `session` is the chat that becomes the clown; a chat can have one clown only. The answer is the clown |
| `PUT /clowns/built-in/{name}` | Gives the [built-in clown](#clowns) with this key, such as `guide`, and makes it from the same body as `POST /clowns` if it was never there. The answer is the clown |
| `PATCH /clowns/{id}` | Changes a clown: `{version, changes}`. `changes` has the new values of any fields after `built_in` in the list, and the others stay. The answer is the clown. Status 409 if somebody else changed it after this `version` |
| `DELETE /clowns/{id}?version=…` | Forgets a clown. Its home stays, its routines go, and the interface closes the session. A built-in clown goes into the archive with its routines and loses its session. Status 409 as above |
| `POST /clowns/new` | An agent makes a clown that is bound to a project: `{terminal, name, task, project, agent, model, level}`. `project` is a name or a row, and without it the project of the terminal counts. The clown begins with its task. The answer is the clown. Status 400 without a project or its folder |
| `POST /clowns/icon` | A clown gives itself an icon: `{terminal, icon}`, with its own terminal and a picture as a `data:` URL. Status 400 if the terminal has no clown or if the user chose the icon |
| `GET /routines?terminal=…` | The [routines](#routines) of the clown in this terminal, or of all clowns, with their last runs, the newest first: `[{id, version, clown, name, task, when, tell, clean, model, level, next, paused, failures, edit, runs}]`. A run is `{id, routine, agent, session, started, ended, state, important, text}`. After each change the journal has the note `_circus/work_changed` with the topic `routines` |
| `POST /routines` | A clown makes a routine: `{terminal, reason, routine}`. `routine` has the fields from `name` to `level`, and `name`, `task` and `when` are necessary. `when` is `{kind: "once", date, time}`, `{kind: "every", count, unit}` or `{kind: "days", days, time}` with 0 for Sunday |
| `PATCH /routines/{id}` | Changes a routine: `{version, changes, on, terminal, reason}`. With `terminal`, the change is one of the clown, and `edit` has what it was before. Status 409 if somebody else changed it after this `version` |
| `POST /routines/{id}/run` | Starts a routine now. The answer is the run. Status 400 if the last one is not over |
| `POST /routines/{id}/undo?version=…` | Takes back what the clown did last. The answer is the routine, or `null` if the clown made it then, because it is gone now |
| `DELETE /routines/{id}?version=…` | Deletes a routine with its runs, and closes their chats |
| `POST /routines/mark` | A run says that its result is important: `{terminal}`, or that it failed: `{terminal, failed}` with the reason |
| `GET /entries?agent=…&session=…&type=…` | The data of this type that [extensions](#extensions) stored in the chat, in its order: `[{type: "custom", customType, id, timestamp, data}]` |
| `POST /entries` | Stores data of an extension in a chat: `{agent, session, type, data}`. The answer is the new entry, and the journal has the note `_app.circus/entries` with `{sessionId, entries}`. Status 400 if the chat is closed |
| `GET /extensions` | The extensions with their [packages](#extensions): `[{name, packages: {studio: {folder, problem}}}]`. `folder` is `null` until the package is there, and `problem` says why the last download failed. Both are `null` while it is on its way or the extension is off |
| `PUT /extensions?version=2487` | Replaces the [extensions](#extensions) of the interface: `[{name, entries, instructions, packages, files}]`. `version` is a number that grows with each version of the interface, and 0 without it. Status 204 also if a newer interface is connected and its extensions stay. `files` has the text of each file for the commands of `circus`, by its path. Status 422 if a name has other characters than small letters, digits and `-`, or if a path leaves the folder |
| `GET /files?path=src&within=~/dev/shop` | What is at the path: `{kind: "folder", path, entries: [{name, folder}]}` or `{kind: "file", path, size, modified}`. `path` is absolute, starts with `~`, or starts in `within`. Status 404 if nothing is there |
| `GET /files/content?path=…&within=…` | The bytes of a file. The header `range` asks for a part |
| `GET /files/names?path=~/dev/shop` | `{names, cut}`: the files in a folder and in all its folders, for a search. What Git ignores is left out. `cut` tells that there are more than 100,000 |
| `GET /folders?within=dev` | `{home, folders}`: the home of the user, and the names of the folders in this folder of it |
| `GET /helpers` | The chats that agents started with `circus agents start`: `[{agent, session, folder, title, owner, with_user}]`. `owner` is `{agent, session}` or `null`. `with_user` tells that the user wrote to the helper, so its owner hears nothing from it. After each start and each change of the owner or of `with_user`, also by a command of an agent, the journal has the note `_circus/helpers_changed` |
| `POST /helpers` | Starts a helper: `{owner, agent, folder, title, fork, model, options}`. An agent that takes no title starts too, and `untitled_because` in the answer has the reason |
| `GET /commands` | The commands of the extensions that are on, and the extensions that do not work: `{commands: [{extension, words, usage, description, help}], problems: [{extension, message}]}` |
| `POST /commands` | Runs one: `{argv, folder, terminal, caller}`, with the words after `circus`. The answer is `{done: {text, json}}`, `{help}`, `{failed: {kind, message, hint}}` or `{unknown: {problems}}`. Status 200 in all cases, because the failure is for the caller of `circus` |
| `GET /helpers/closed` | The chats that the user deleted and the helpers that their owners closed in the last year: `[{agent, session}]`. A window takes these chats away, also one that was closed meanwhile. After each change the journal has the note `_circus/helpers_changed`. A `session/resume` takes the session out of the list |
| `GET /chats/closed` | All closed chats with a history, for the search and the settings of the user, the newest first: `[{agent, session, time, title, folder, owner}]`. `title`, `folder` and `owner` are `null` if the one who closed the chat did not tell them. The other requests about a conversation take such a session like any other, and none of them starts its agent |
| `POST /chats/closed` | The user deleted these chats, and their agents stopped: `[{agent, session, title, folder}]`. Their history stays. All windows take the chats away, and `session/resume` brings one back |
| `GET /chats/closed/sizes` | How many bytes of text each closed chat has: `[{agent, session, bytes}]`. It can take seconds, so it is a request of its own. A fork has only its own part |
| `GET /chats/forks?agent=…&session=…` | The chats that read a part of this one, also the forks of its forks: `[{agent, session, title, closed}]`. `title` is `null` if the fork is open |
| `GET /chats/deleted` | `{clearing}`: whether pieces of deleted histories can still be in the file |
| `POST /chats/deleted` | [Deletes the history](#history) of a closed chat and of its forks for good: `{agent, session, forks}`, with the sessions of all its forks. Status 409 if one of the chats is open or if it has other forks. Then nothing changed |
| `POST /helpers/closed` | Closes a helper with all helpers under it and takes their chats away from the windows: `{terminal, owner}`, with the terminals of the helper and of the agent that asks. Their history stays. The answer has the closed chats: `[{agent, session, terminal}]`. Status 400 if one of them works for another agent, talks with the user, or was not started by an agent. Then all of them stay |
| `POST /helpers/{session}/give-back` | The user is done with the helper: its owner hears of its stops again |
| `GET /journal` | All lines, the comment `caught up`, then each new line, as server-sent events. The header `last-event-id` continues after a line. The header `circus-journal-first` of the answer is the number from which no line is missing. An interface that comes back with an older `last-event-id` missed lines and has to ask for replays. `?native=false` leaves out the lines with only a raw record, which are most of the journal |
| `GET /list?after=17` | The [list](#list-of-projects-and-chats), or what changed after this `rev`: `{list, generation, rev, rows, parts, removed, imports}`. `removed` has IDs, and a removed part has the value `null`. With another `list` or `generation` the numbers of the window are not valid |
| `POST /list/changes` | One operation: `{id, window, name, changes}`. A change is `{op: "add", id, kind, parent, before, fields, identity}`, `{op: "set", id, fields, identity}`, `{op: "move", id, parent, before}`, `{op: "remove", id}` or `{op: "part", row, key, value, from, keep_days}`. `before` is the row that stands after it. The answer is `{list, generation, rev, results}`, with `{}`, `{id}`, `{removed}`, `{conflict: <rev of the other value>}` or `{skipped: <why>}` for each change. After it the journal has the note `_circus/list_changed` with `{rev}` |
| `POST /list/imports` | Adds the list of a window from before the host had one: `{id, rows, parts}`. The same import can come again and adds only its new rows. The answer has the new IDs as `ids`, and `conflicts` with the parts that a chat already had |
| `DELETE /list/imports/{id}` | Takes the import back. Status 409 if something changed after it |
| `POST /list/restore` | The last copy of a window after a damage, as `GET /list` gave it. The answer has `ids`: the rows that have another ID now |
| `POST /search` | The messages and steps with some words in many chats, see [History](#history) |
| `GET /sessions/{session}/terminal` | `{terminal}`: the address of the agent of this session, for `circus send` and the other commands. Status 404 if the session has no agent |
| `GET /settings` | `{settings, defaultPrompt}`: the settings of the machine, such as [`codemode_agents`](#codemode), and the prompt for the lines about finished work. `agent_options` has the options of each new session, such as `{"codex": {"fast-mode": "fast"}}`. The host sets them for a helper, and a window for its own chats. An agent that does not take a value keeps its own. Its `profiles` are the [kinds of helpers](./src/profiles.rs) of the user, for `circus agents start --profile` |
| `PUT /settings` | Replaces the settings, except `memory_model`, `memory_rules` and `memory_projects`: only the requests of the memory change them. It also leaves out an `instructions` that an [agent replaced](#instructions-of-the-user) meanwhile |
| `PUT /transcripts` | What the interface knows about the words of a voice message: `{agent, session, transcript}`. `transcript.recording` is the path of the recording. If it has a `text` and the recording is one of the host, the host also writes the text next to it. The rest belongs to the interface. The last page of the [history](#history) has all of them as `transcripts` |
| `POST /terminals/{id}/attach?cols=100&rows=30` | The terminal itself, for a window that shows it. The answer goes on with the output, and the body of the request goes on with the keys. Both are [frames of the core](../../schema/README.md#framed-mode) without the channel: DATA, CREDIT, CLOSE, RESIZE, FOCUS and AUTOMATIC_INPUT from the window, and SIZE_CONTROL, DATA and CLOSE to it. The core paints the screen and its history first, so a window that lost its connection clears its screen and asks again. An answer that ends without CLOSE is such a loss. Of a program that ended the core keeps only the text, so the window gets it without colors, and CLOSE. The window that types or changes its size decides on the size of the terminal |
| `GET /shells` | The [terminals that the user started](#terminals-of-the-user), in all chats: `[{id, chat, number, started_at, ended_at, exit_code}]`. The answer is `null` until Herdr Core told them, such as right after the start of the host. After that and after each change the journal has the note `_circus/shells_changed` |
| `POST /shells` | Starts the shell of the user in a chat: `{id, chat, folder}`. The window chooses the UUID `id`, so that it can show the terminal before the answer. A second request with the same ID starts nothing. The answer is the entry in the list |
| `DELETE /shells/{id}` | Ends such a terminal, or takes away one that failed. Status 404 if it is gone |
| `GET /tasks`, `GET /tasks/{number}` | [Tasks](#tasks) for a window: `{tasks: [{id, number, title, status, priority, project, project_id, chat, steps, shared_in, milestone, milestone_id, milestone_from, parent, parts, linear, …}], milestones: [{id, name, description, state, position, date, project, project_id, tasks, working, …}]}`, or one task with its texts, its parts in `children`, its steps in `todo`, its links and its log. `steps`, `parts` and the `tasks` of a milestone are `[done, all]` |
| `POST /tasks/import` | `{terminal, linear, project}`: brings the tasks of a Linear project. The answer is `{project, linear, added, known, milestones, parents, renumbered}` |
| `POST /tasks/copy` | `{terminal, wanted: {copies, project, to}}`: turns the copy in Linear on or off, or tells its state without `copies`. The answer is `{project, linear, copies}` |
| `POST /tasks/{own,read,find,new,edit,edit-all,note,take,leave,end}`, `POST /tasks/milestones`, `POST /tasks/milestones/{read,new,edit,remove}` | What `circus tasks` asks for an agent: `{terminal, …}`. Status 400 if the agent has to do something else, 404 for a task that it cannot see, 409 if another agent was faster |
| `GET /todo?agent=…&session=…` | `{task, todo}`: the task of a chat, and the steps of a chat without one |
| `POST /todo` | What `circus todo` asks for an agent: `{terminal, wanted}` |
| `GET /terminals/{id}/chat` | `{agent, session, title}`: the chat of the agent in this terminal. `title` can be `null`. Status 404 if no chat had the terminal |
| `GET /terminals/{id}/output` | The end of what a terminal printed, as plain text. The ID is that of its `terminal_update`, or that in `/shells`. Status 404 if the terminal is gone |
| `POST /titles` | Gives a chat the title that its own agent wants: `{terminal, title}`. The windows hear of it from the agent, as `session_info_update` |

The host does not use the ACP library for Rust. It passes messages as they are, so an unknown field of an agent is not lost.

## Terminals in the background

Each `state_update` has the list `background` of ACP with the terminals that the agent runs in the background. Codex and Claude Code tell it themselves. Pi starts its commands in terminals of the core with the label `pi.shell`, so the host makes the list from [the terminals of the core](./src/keeper/terminals.rs).

A terminal belongs to the session that its label names, so the list survives a restart of the host and a new terminal of the chat. `terminal/cancel` ends one of them. ACP has no field for its name, machine, program, tool call and times, so they are in `_meta["app.circus/background"]`. The output is not in the updates, because the journal keeps each of them: a window asks for it with `GET /terminals/{id}/output`, or shows the terminal itself with `POST /terminals/{id}/attach`.

## Terminals of the user

The user can start [terminals of their own](./src/keeper/shells.rs) in a chat. The core runs them with the label `circus.shell`, so they go on after a restart of the host, and the core brings them back after a crash or a reboot.

- **No agent hears of them.** They are in no `state_update`, because that is what the agent and its chat know.
- **The window names the chat.** A new chat has no session yet, and its agent can still change. So the host keeps the name as it is and does not end a terminal when a session ends.
- **A program opens the browser of Windows on WSL.** npm and others look there only at `BROWSER`, and without it a login stops with an error. So the shell gets [a script](./src/keeper/open-in-windows.sh) in this variable, unless your login environment has one of your own. A change in `.bashrc` also wins. The terminals of the agents do not get it, because an agent must not open windows on the desktop by accident.
- **An ended shell leaves the list**, except one that failed: a signal ended it, or it ended with an error in its first seconds. A later error code says nothing, because a shell passes on the code of its last command.

## Scenarios

[scenarios.mjs](./scenarios/scenarios.mjs) holds what we try with every agent, such as a permission, a stop and a restart of the host in the middle of an answer. A run talks to the real agent, so it costs tokens. It uses the cheap models from [agents.mjs](./scenarios/agents.mjs). Build `herdr-core` first, or name another `circus` with `HC=/path/to/circus`. The scenarios that start with `circus:` are in [terminal.mjs](./scenarios/terminal.mjs). They need a running Herdr Core. The scenarios of [helpers.mjs](./scenarios/helpers.mjs) start a core of their own, because the core of the user must not get its commands: `run.mjs codex helpers`. So do the ones of [memory.mjs](./scenarios/memory.mjs): `run.mjs codex memory`, the ones of [tasks.mjs](./scenarios/tasks.mjs): `run.mjs codex tasks`, and the ones of [clowns.mjs](./scenarios/clowns.mjs): `run.mjs codex clowns`. The ones of [codemode.mjs](./scenarios/codemode.mjs) install [codemode](#codemode) for a host of their own: `run.mjs codex codemode`.

`circus: question` fails for Pi: its question waits in the form of an [extension](#extensions), and the keeper does not see it, so `circus` shows `working`.

```bash
node crates/agent-host/scenarios/run.mjs codex                      # all scenarios, or name some after the agent
node crates/agent-host/scenarios/report.mjs "permission: allowed"   # the messages of one scenario, for all agents
node crates/agent-host/scenarios/report.mjs                         # how many messages of each kind came
```

The [MCP servers for the scripts](#mcp-servers-for-the-scripts) have scenarios of their own, with a test server. `CODEMODE` can name a build of codemode that is not released.

```sh
node crates/agent-host/scenarios/mcp.mjs          # the list, a login and a restart, without an agent
node crates/agent-host/scenarios/mcp-copies.mjs   # the tools that each agent gives to its model, without a real model
node crates/agent-host/scenarios/opencode-tools.mjs   # the own tools of OpenCode in a script, without a real model
node crates/agent-host/scenarios/codex-tools.mjs      # the scripts of Codex on the engine of codemode, without a real model
node crates/agent-host/scenarios/claude-tools.mjs     # the web tools of Claude Code in a script, without a real model
node crates/agent-host/scenarios/mcp-agents.mjs   # two real agents with one login, costs a few short turns
```

The results are in `.local/scenarios/`. A new run replaces the results of its agent. Keep them out of Git, because they contain your settings. A new agent is ready when it passes all scenarios and [each difference](./protocol/README.md#differences-between-the-agents) is fixed or written down.

## Test

`cargo test -p agent-host` runs the host against a [fake agent](./tests/fake-agent.mjs), a [fake Codex](./tests/fake-codex.mjs), a [fake Pi](./tests/fake-pi.mjs) and a [fake OpenCode](./tests/fake-opencode.mjs). It needs Node. The tests of the host as a part of the core are in [agents.rs](../herdr-core/tests/agents.rs).
