# Generated titles for Codex Bots

A Codex Bot (app-server) can now write a conversation title when its Codex CLI
is 0.179.0 or later. Rename by hand worked before and is unchanged.

## Why Codex needed a call of its own

A title is written through an engine's side conversation only when that side
answers with no tools (`sideCanWriteTitle`). Codex's side conversation is a
fork that keeps the shell in a read-only sandbox: tools restricted, not
absent. That rule is not loosened, and the side reports what it did before.

Codex 0.179.0 added a way to start a thread that has no tools at all
(`thread/start` with `isolatedDynamicTools`, part of the experimental
protocol the adapter already uses). The server's own description: a fresh
ephemeral thread without inherited instructions, MCP or built-in tools. Its
reply says whether it applied that.

## What the call is

`CodexAppServerAdapter.openTitleSession`:

- Uses only the app-server that is already running. A title never starts,
  restarts or reconfigures the process the conversations share. With no server
  running the request fails and nothing else happens.
- Sends `thread/start` with `ephemeral`, `isolatedDynamicTools`, an empty
  `dynamicTools` list, an empty `environments` list, two fixed instruction
  texts, a read-only sandbox and no approvals.
- Requires the reply to confirm both `isolatedDynamicTools` and an ephemeral
  thread **before anything is written to the thread**. A server that does not
  know the request ignores it and starts an ordinary thread with tools
  (observed on 0.165.0 through 0.178.0). That thread is dropped unused, the
  request answers `engine_unsupported`, and this server is not asked again
  until it is replaced (for example by a CLI update).
- For that older server the request also carries the side conversation's
  tool policy (every configured MCP server disabled by name, apps, plugins,
  browser, sub-agents and web search off), so its ordinary thread starts none
  of the owner's MCP servers in the moment before it is dropped. If that
  policy cannot be built safely, no thread is started.
- Sends one `turn/start` with only the title text: no Bot instructions, App
  context, App tools, attachments, model or effort override. A second
  question on the same handle is refused.
- Declines any approval, question or tool call on that thread and passes tool
  events to the Gateway, which ends a title at the first one.
- Unsubscribes the thread when done. The conversation's own thread is not
  forked, resumed, read or written.

The model is the app-server's default, which is the Bot's configured model. A
model chosen for one conversation only is not used for its title.

## Rules that stay as they are

- No title under a USD budget (Codex reports tokens, not cost).
- No title when the host limits concurrent engine turns.
- A message in the chat comes first; one automatic attempt after the first
  finished exchange.
- The call's tokens are added to the Bot's usage record. On a subscription the
  call counts against the same limits as the Bot's turns.

## Known limit

A worker reports at hello that a Codex Bot can write titles. The adapter does
not know the CLI version then, so the App also offers **Regenerate title** for
a Bot on a Codex older than 0.179.0. Such a request answers
`engine_unsupported`, for which the App shows its sentence that the Bot's
engine cannot generate titles and points to Rename. Nothing is sent to a
model. Updating Codex makes it work; the sentence does not say so.

After a Bot restart and before its first turn, no app-server is running, so a
request by hand answers `failed`. It works after any turn.

## CLI

No CLI change: the headless CLI has no title command, and a Codex Bot started
by the CLI uses the same worker.

## Verification

The production adapter against the real Codex CLI with a loopback model, a
synthetic home, and owner settings that add an MCP server, a global and a
project `AGENTS.md` and a skill:

| | 0.180.0 | 0.179.0 | 0.165.0 |
| --- | --- | --- | --- |
| Before any turn | fails, no server started | same | same |
| Title request to the model | one, `tools: []`, the two fixed texts and the excerpts (about 0.7 KB) | same | none |
| Planted text in it | none | none | n/a |
| Result | title and token usage | same | `engine_unsupported`, not asked again |
| MCP server started for the title | no | no | no |
| Thread stored | no | no | no |
| Conversation afterwards | same server process, same tools | same | same |

For comparison the conversation's own request on the same server carried 11
or 12 tools, the planted text and about 23 KB of instructions.

Raw protocol checks: 0.172.0, 0.176.0 and 0.178.0 ignore the request and start
a thread with tools; 0.179.0 and 0.180.0 apply it, also together with the
tool-policy overrides.

Tests: `tests/app-server-title-session.test.ts` (12): the exact
`thread/start` and `turn/start`, refusal before anything is written when the
reply does not confirm, deleting exactly a stored thread, never touching the
conversation's thread, never starting the server, one question only, declined
requests, interruption, and expiry with the server.

Not verified: a real model's latency against the Gateway's 12 s limit (the
Bot's configured reasoning effort applies), a Windows host, and the same call
on a subscription account.
