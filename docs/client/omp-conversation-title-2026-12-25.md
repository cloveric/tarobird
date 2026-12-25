# OMP Bots write conversation titles without tools

OMP Bots could already generate titles, through OMP's native side question
(`/btw`), which TaroBird declared to have no tools and to store nothing. That
is no longer true. OMP 19.8.2 lets `/btw` run `read`, `grep` and `glob`.

Observed with OMP 19.8.14 and a loopback model, through the real Bridge and
title service, before this change:

- The title request offered 12 tools and carried the whole conversation,
  context files included (about 42 KB).
- When the model answered with a `read` call, OMP ran it and sent the file's
  content to the model. A `bash` call was refused.
- The title question and its excerpts stayed in the conversation's `/btw`
  history on disk.

## The call

`OmpRpcAdapter.openTitleSession` starts one OMP process for the request
(`src/codex/omp-title.ts`) with tools, extensions, skills, rules, context
files, LSP, OMP's own title writer and the session file switched off.
`--no-tools` also leaves out MCP servers.

- OMP exits when it does not know an option, so a version that lacks one of
  these cannot start the process; the title then fails.
- Any tool event, retry or switch to another model ends the process, and the
  title fails.
- The conversation's process, session and `/btw` history are not used.

**Model.** The one the conversation's process reports, else the Bot's, else
OMP's default, selected by its exact name, at low thinking. Off is not used: for
a model OMP does not know it first sends the provider test questions. A model
that only an extension provides gives `engine_unsupported`.

**Token use** is now reported and counted in the Bot's usage; through `/btw` it
was unmetered. The shared rules are unchanged, including no title under a USD
budget.

**The side conversation** now declares read-only tools instead of none, which is
what OMP enforces. It works as before. Its questions stay in OMP's `/btw`
history, as they did; that is not changed here.

**What stays.** OMP's own log without the text and its model usage counters. No
session.

There is no CLI change.

## Verification

- `tests/omp-title.test.ts`: options and commands, model choice, every refused
  answer, usage, cancellation, adapter shutdown, and that the side no longer
  qualifies for titles.
- OMP 19.8.14 and 19.4.1 on macOS, isolated home, loopback model, through the
  real Bridge and title service, with a planted extension, MCP server, skill,
  rule and `AGENTS.md`. The title took one request with no tools and none of the
  planted text; the title process started neither the extension nor the MCP
  server; the excerpts were in no file; no process of the title was left.
- With 19.8.14: a model that asked for `read` got "Tool read not found" and the
  title failed; a model that did not answer was ended at 12 seconds.
- A provider answering 503 was asked four times by OMP itself within about six
  seconds; the 12-second limit covers this.

Not verified: a real provider account, Windows, Linux and other OMP versions.
