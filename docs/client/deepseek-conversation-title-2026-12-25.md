# DeepSeek Bots write conversation titles

A DeepSeek (Harness) Bot can now name a conversation after its first finished
exchange and when the owner chooses **Regenerate title**. Before this change it
reported that its engine could not, because the Harness has no side
conversation.

## The call

`DeepSeekHarnessAdapter.openTitleSession` sends the title request over the
private pipe TaroBird already has into its own Harness process. The plugin
there (`src/codex/deepseek-app-plugin.ts`, method `write-title`) makes one call
of the Harness's `llm` service (`src/codex/deepseek-title.ts`). This is the
service the Harness uses for its own session titles. Differences from that:

- The request does not name a session, and nothing is appended to one. The
  Harness's own title code logs each request to the session.
- No `tools` are listed, so the model is offered none: no built-in tool, App
  tool, MCP server or skill.
- It carries one system prompt and one message with the two excerpts. The Bot's
  instructions, `AGENTS.md` and the conversation are not part of it.
- The least reasoning effort the model lists is used, with the Harness's own
  4096-token ceiling for a title.

No process, session or turn is started for a title. A Harness that is not
running is started the way any other request starts it.

**Model.** The one the conversation's last request used, read from the loaded
session's log. A conversation that is not loaded is not activated for this: the
Bot's configured model is used, or the Harness default. A Bot configured with a
bare model id and no provider cannot name an unloaded conversation until its
next turn.

**Refusals.** A tool call, a cut-off answer, a provider error or a missing model
is a failure and the current title stays. A Harness without `llm.prepareCall`,
or a host that has no pipe to it, is reported as `engine_unsupported`.

The shared rules are unchanged: direct chats only, one automatic attempt, never
under a USD budget or a host turn limit, 12 seconds, a new message wins, and a
title typed by the owner is kept. Token use is recorded with the Bot's usage.
A call that is cancelled reports no usage, because its answer is not awaited.

There is no CLI change.

## Verification

- `tests/deepseek-title.test.ts`: request fields, refusals, model choice,
  cancellation inside the Harness, one question per call, adapter shutdown.
- Harness 0.3.0-rc.5 on macOS, isolated home and state directory, loopback
  model, through the real Bridge and title service. After a normal turn the
  title took one request with no tools and reasoning disabled. The workspace's
  planted `AGENTS.md` text was not in it. Only the Bot's usage files changed.
  The next turn's request did not contain the title exchange, and a second
  title succeeded. With a model that did not answer, the request ended at 12
  seconds with `failed` and no process was left.

Not verified: a real DeepSeek account and its title quality, Windows, Linux,
the Desktop source, and Harness versions other than 0.3.0-rc.5.
