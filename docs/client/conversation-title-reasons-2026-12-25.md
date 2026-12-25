# Generated titles: say which Bots can, and why a request failed

Two actions change a conversation's name, and they are separate:

- **Rename** is typed by the owner. It works for every Bot and every engine,
  online or offline with the host, and never asks a model anything.
- **Regenerate title** asks the conversation's own Bot to summarize a finished
  question and answer. It depends on that Bot's engine.

Before this change the App offered **Regenerate title** for every Bot once the
host supported the feature, and every refusal produced the same sentence, "The
Host or Bot cannot generate a title right now". An owner whose Bot runs an
engine that can never write a title saw an offer that always failed and no
explanation.

## What a Bot reports

A Bot worker now tells the host at hello whether its engine can write a title:
`conversations.title-summary.v1` or `conversations.title-summary.none.v1`. The
test is the one the title request already applied and is unchanged: the engine
answers from its own session, beside a running turn, with no tools, no file
delivery and nothing left behind (`sideCanWriteTitle` in
`src/gateway/conversation-title.ts`). Reporting it asks nothing of the engine.

The host passes the answer to Apps as `titleGeneration` on the Bot, in the
ready snapshot and in `bot.status`, only while that worker is connected. It is
not stored. A worker or host that predates the report sends nothing, and the
App then behaves as before.

Engines as they report today, read from each adapter's declared side ability:

| Engine | Reports | Why |
| --- | --- | --- |
| Claude (stream) | can | Native side question: no tools, concurrent, nothing stored |
| OMP | can | The side can read files since OMP 19.8.2 and is kept in its history, so not through it: one question to a process of its own with nothing loaded: `omp-conversation-title-2026-12-25.md` |
| Codex (app-server) | can, CLI 0.179.0 or later | The fork keeps read-only tools, so not through the side: a thread of its own that the server confirms has no tools: `codex-conversation-title-2026-12-25.md` |
| Antigravity (ACP) | can | The side inherits tools, so not through it: one model call without tools to an `agy acp` process of its own: `antigravity-conversation-title-2026-12-25.md` |
| Kimi | can, CLI 2.11.0 or later without `[[hooks]]` | The side is not concurrent and keeps read-only tools, so not through it: one prompt to an agent without tools in a temporary home: `kimi-conversation-title-2026-12-25.md` |
| OpenCode | can | The side keeps read-only tools, so not through it: one stateless request to a server of its own: `opencode-conversation-title-2026-12-25.md` |
| Pi | can | Its own tool-free call in a separate process: `pi-conversation-title-2026-12-25.md` |
| DeepSeek (Harness) | can | One call of the Harness's own model service with no tools and no session: `deepseek-conversation-title-2026-12-25.md` |
| Engines without a side | cannot | No side conversation |

The reporting change itself made no further engine able to write titles, and
did not loosen the test, tools, permissions, the budget rule or session
handling. Pi, Codex, DeepSeek, OpenCode, Kimi and Antigravity were added
afterwards, each by a call of its own that meets the same conditions without a
side conversation. OMP moved to such a call when its side gained tools.

## What the App shows

When the connected Bot reports that it cannot, **Regenerate title** stays in the
menu but is disabled, with one line under it: "Not supported by this engine.
Rename instead." The line is part of the item, so it is readable without hover.
**Rename** is unaffected. An offline Bot stays askable and the host answers.

A request that saves nothing now carries a fixed reason code in the error
detail (`{ "error": "conversation_title_unavailable", "detail": { "reason" } }`).
Only the codes below cross the wire: never model text, a path or an engine
message. The App has one sentence for each, in Chinese, English and Japanese.

| Reason | Meaning |
| --- | --- |
| `engine_unsupported` | The Bot's engine has no tool-free way to write a title |
| `budget` | A USD budget is set and the title turn could go unmetered |
| `turn_limit` | The host limits concurrent engine turns; optional turns do not queue |
| `no_session` | The Bot has no settled native session for this conversation |
| `no_content` | No finished question and answer to summarize |
| `bot_offline` | The Bot's worker is not connected |
| `no_title` | The model answered without a usable title |
| `failed` | The engine did not finish the request |

An App that predates the detail reads only the error code and shows its
existing sentence. A request by hand that the worker declined before asking the
model, because a turn was starting or another conversation's title was being
written, now answers `conversation_title_busy` ("try again shortly") instead of
"unavailable". Automatic titles are unchanged: one attempt after the first
finished exchange, re-armed only when the worker declined before the model.

## CLI

The headless CLI has no title-regeneration command, before or after this
change; `tarobot conversations` renames by the same route as the App. The
reason codes are in the host's HTTP reply, so a later command can show them.

## Verification

- `tests/gateway-title-summary.test.ts`: each refusal returns its reason; the
  engine's own limit is named before a budget, a turn limit or a missing
  session; the reported ability follows the unchanged test across every side
  shape; the engine is not asked anything to report it.
- `tests/gateway-title-summary-report.test.ts`: a real worker attached to a real
  host sends the matching hello capability for five engine shapes.
- `tests/hub-title-generation-report.test.ts`: Apps receive `titleGeneration`
  in the ready snapshot and `bot.status` while the worker is connected, lose it
  when the worker disconnects, and receive nothing for a worker that does not
  report.
- `tests/hub-first-prompt-title.test.ts`: the HTTP reply carries each reason,
  drops anything that is not a fixed code, and answers busy for a declined
  request by hand.
- `client/tests/title-generation.test.ts`: one distinct sentence per reason in
  three languages; unknown detail falls back to the existing sentence.
- Browser `conversation-rename` (Chromium, real isolated host): the disabled
  item and its line, rename by hand on the same Bot, re-enabling when a worker
  that can write titles connects, each reason's sentence from the real host
  route, the offline answer, and a saved title.

Not verified here: WebKit and the native Apps (the menu item is the shared web
component); the phone action sheet, which has no **Regenerate title** entry
before or after this change.
