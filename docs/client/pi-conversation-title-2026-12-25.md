# Generated titles for Pi Bots

A Pi Bot can now write a conversation title. Rename by hand worked before and
is unchanged.

## Why Pi needed a call of its own

A title is written through an engine's side conversation only when that side
answers with no tools, beside a running turn, and leaves nothing behind
(`sideCanWriteTitle`). Pi's side conversation is a fork with the session's
tools, so it does not qualify, and that rule is not loosened here.

Pi can instead start a process that has nothing loaded. The title is one
question to the model in such a process, outside every session.

## What the process is

`src/codex/pi-title.ts` starts `pi --mode rpc` with:

```
--no-session --no-tools --no-extensions --no-mcp --no-skills
--no-prompt-templates --no-context-files --no-approve --system-prompt <fixed text>
```

- No tools, built in or from an extension. No extension, MCP server, skill,
  prompt template or context file is loaded, so the Bot's instructions, App
  tools and the workspace's own files are not part of the request.
- No session is opened or written. The conversation's own Pi process is not
  asked anything and is not restarted, and its session file is not read.
- Pi rejects an option it does not know and exits, so a Pi that lacks one of
  these options cannot start the process: the request fails and nothing is
  sent to a model.
- Before any excerpt is written to the process it must list no command
  (`get_commands`). A process that loaded anything lists one, and is refused
  as unsupported.
- The model is the conversation's while its process is up, otherwise the Bot's
  configured default, otherwise the one a new Pi process starts with. It is
  selected for this process only; thinking is switched off. A model that only
  an extension provides is absent from a process that loads none: that request
  answers `engine_unsupported`.
- One question, one answer. A tool event, a retry, a second model reply, a
  reply that did not stop normally or a process that exits ends the attempt as
  `failed`, and the process is terminated. A withdrawn request terminates it.
- The process ends as soon as it has answered, and with the adapter.

Only the two excerpts of the finished exchange and the fixed instruction are
sent, as for the other engines.

## Rules that stay as they are

- No title under a USD budget, although Pi reports the cost of the call. One
  rule for every engine.
- No title when the host limits concurrent engine turns.
- A message in the chat comes first: a title that has not asked the model yet
  is deferred, one that has is given up. The automatic title is still one
  attempt after the first finished exchange.
- Tokens and cost of the call, also of a refused answer, are added to the
  Bot's usage record.

An owner of a Pi Bot on a provider billed by use pays for one short request
per new conversation, as an owner of a Claude Bot already does.

## Interfaces

- `CodexAdapter.titleCapability()` / `openTitleSession()` (optional): an
  engine's own tool-free title call. Only Pi implements them.
- `Bridge.titleSessionSupported()` / `openTitleSession()`: access check and an
  existing session binding for the conversation, no reader fence, no Bot
  instructions, never beside an engine that is being replaced.
- `src/gateway/conversation-title.ts`: a qualifying native side comes first;
  otherwise the engine's own title call. `bridgeCanWriteTitle` reports either
  at hello, so the App offers **Regenerate title** for a Pi Bot.

## CLI

No CLI change: the headless CLI has no title command. A Pi Bot started by the
CLI reports and writes titles the same way, because the worker is the same.

## Verification

Run against the real Pi CLI 1.5.2 and 1.11.0 with a loopback model, a
synthetic home, and owner settings that widen the tool set (`defaultTools`, a
global extension that registers and activates a tool, an MCP server, a skill,
context files, project settings, a default model and thinking level other than
the ones selected):

- The production call sent one request: the selected model, no `tools` key,
  this system prompt followed only by what Pi appends (the working directory,
  and on 1.11.0 the model's name), none of the planted text.
- The extension did not run and the MCP server did not start.
- `settings.json` was byte-identical afterwards; no session file was written.
  A new agent directory gained Pi's two empty store files and nothing else.
- Without these options the same settings offered three tools, ran the
  extension and started the MCP server.
- A model the process does not have was refused before anything was sent.
- Opening the process took about 0.2 s and the whole call about 0.25 s on the
  test machine. This is with a synthetic home; it was not measured against an
  owner's real Pi configuration.

Tests:

- `tests/pi-title.test.ts`: the process arguments, the proofs before the
  question, one question only, every way the attempt ends, usage on success
  and on refusal.
- `tests/pi-title-session.test.ts`: the real Gateway title service, Bridge and
  adapter over the fake Pi. The conversation's process receives no command
  and keeps running; budget and missing session stop before a process starts;
  model precedence; adapter shutdown; a withdrawn request.
- `tests/gateway-title-summary.test.ts`, `tests/gateway-title-summary-report.test.ts`:
  the own call is used only when the side does not qualify, every other rule
  applies to it, and a worker reports it at hello.

Not verified: a Windows host (the launch path is the one the session process
uses; the system prompt is plain words so a `cmd.exe` launcher has nothing to
interpret), a provider that needs an OAuth refresh during the call, and a
real provider's latency against the Gateway's 12 s limit.
