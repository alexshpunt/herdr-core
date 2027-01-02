---
name: memory
description: "Find and store decisions, facts and lessons of a project, or of all projects, that stay after your chat"
---

# The memory

The memory has what agents and your user stored for later: decisions, facts and lessons of each project. Each chat of the
project can read it. The search takes the outermost project around your chat with all projects in it, and the global memory,
which all agents read. A chat without a project has only the global memory.

```sh
circus memory search payment retry               # when you begin a task, look for its subject
circus memory show m12                           # the whole text of a record
circus memory ls                                 # the catalogs and their records
circus memory add "Retries" --catalog payments --kind decision --summary "Every retry of a payment uses the same order ID" \
  --text "A new ID on a retry charged a test customer two times. Source: src/pay.ts and the test of 2026-12-24."
circus memory edit m12 --version 1798650000000000 --summary "..."
```

- Store what another chat needs and cannot see in the code, such as why something was decided, or what failed. Do not store the
  state of your work, or what the code or the history of Git tells already.
- A summary must say the fact itself, because others decide by it if they read on.
- When a record is wrong, correct it, and do not add a second one. A change needs the `version` that you read: if another agent
  changed the record meanwhile, nothing is stored, and you read it again.
- Your user sees each change in your chat and can undo it. `circus memory undo <id>` takes the last change back.
- A record goes to the project of your chat. With `--global` it goes to the global memory: use it only for what is useful in
  every project. From a private project, use it only when your user asks for it.

## More commands

- `circus memory delete <id>` deletes a record. `circus memory catalog <name>` renames or describes a catalog.
- `circus memory export` prints all records of a place as JSON, and `circus memory import <file>` adds or corrects many records
  at once from the same form.
- `circus memory model [id]` shows the decision models and extensions that can pick the records for each message of your user, or
  chooses one. Use it only when your user asks, because the messages go to the service of the model.
- For a search of its own kind, such as by topic, write an extension: `circus --skill extensions interface`, part "Pick the
  records of the memory".

## Files

- `{settings}`, keys `memory_recall` and `memory_model`: whether an agent gets records with a message, and the model or
  extension that picks them, such as `extension:topics`. `circus memory model` changes the model.
- `{settings}`, keys `memory_rules` and `memory_projects`: how many records come, how strict the model is, what your user prefers,
  and the catalogs and kinds that give none. A project in `memory_projects` has its own choice, also of the model. Your user
  changes them in Settings → Memory and sees there with **Try it** what an agent would get.
- `{circus}/memory-model`: the model on this computer that picks records, if your user installed it.
