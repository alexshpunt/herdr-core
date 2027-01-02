---
name: circus-extensions
description: "Use when the user wants a command of their own in circus, or wants to change, fix or remove one: a script, a shortcut or a tool that all agents and terminals of the machine can run."
---

# Add your own command to circus

The command is a TypeScript file, `<name>/core.ts` in the folder `.circus/extensions` of your home folder. It works in the next call, without a build and without a restart of the core.

1. Run `circus --skill extensions interface`. It has the interface and an example for the installed version of circus.
2. Look at the list in `circus --skill` and at the folders beside yours. If an extension for the same subject exists, add the command to it.
3. Choose words that no command has. If `circus` itself has a command with these words, that one runs, and nothing tells you about it.
4. Write the file. In `description`, tell what the command does and when to use it.
5. Write `skill/SKILL.md` beside it: what the commands are good for, the usual steps, and the files. The list in `circus --skill` shows its description to all agents. Read it back with `circus --skill <name>`.
6. Run the command with real arguments, with a wrong argument and with `--help`. Add `--json` to see what an agent gets.
7. Tell the user the command and the path of the file.

To remove a command, delete the folder of its extension.

An extension can also bring an agent that speaks ACP. It needs only a `package.json`: see the part "Bring an agent" of `circus --skill extensions`.

An extension can also pick the records of the memory that an agent gets with a message, such as by topic: see the part "Pick the records of the memory" there.

## Where the code runs

All extensions run in one Node.js process in the background, not in the terminal of the caller:

- Use `folder` of the context for each path, and as `cwd` of each program that you start. The current folder and the environment variables of the process are not those of the caller.
- The command has no input and cannot ask a question. Take all that it needs as arguments and options.
- The caller sees the result only when `run` returns. What `console.log` prints goes to the log.
- For a program that runs long or that a person must see, open a terminal: `core.call("terminal.run", { argv: ["npm", "test"], cwd: folder, parent: terminal })`. Return its `address`, so that the caller can read it.
- Compare the names of the parameters of `core.call` with `circus schema`. The core ignores a parameter that it does not know.
- Wait with `await` and use the asynchronous functions, such as `execFile` and not `execFileSync`. Code that blocks Node.js for 5 seconds stops the commands of all extensions.
- Catch the errors in timers, events and promises that `run` does not wait for. Such an error ends Node.js for all extensions.

## TypeScript and packages

- Node.js only removes the types. Do not use `enum`, `namespace` with code or parameter properties: the extension does not load with them.
- For a package from npm, first write `{"type": "module"}` into `package.json` in the folder of the extension. Then run `npm install <package>` there. `npm init` writes `commonjs`, and then `import` fails.

## If it does not work

- The error of `circus` names the extension and the reason. If a command is missing, run it: the error lists the extensions that did not load.
- The full error is at the end of the log of the agents. `circus --skill places` tells where it is.
- An extension that ended or blocked Node.js stays off until one of its files changes. Correct the file and run the command again.
