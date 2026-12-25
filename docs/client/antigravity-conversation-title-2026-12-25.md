# Antigravity Bots write conversation titles

An Antigravity Bot on the ACP runtime can now name a conversation after its
first finished exchange and when the owner chooses **Regenerate title**. Its
side conversation inherits tools and is stored until it is deleted, so it does
not qualify.

## The call

`AntigravityAcpAdapter.openTitleSession` starts one `agy acp` process for the
request (`src/codex/antigravity-title.ts`) and uses agy's own model call,
`LanguageServerService/GetModelResponse`: a system prompt, one message and a
model. It has no conversation, and the request to the model has no tools.

- agy serves this on 127.0.0.1 once it is asked to list its sessions, on a port
  the system picks. TaroBird looks only at ports held by the process it started.
- agy refuses every request without a token. The token is random, made for this
  process and passed in its environment (`ANTIGRAVITY_SERVER_CSRF_TOKEN`). The
  conversation's own process does not get one: commands an agent runs inherit
  its environment.
- The model list is read first and may be repeated while agy signs in. That
  calls no model. The question is sent once and never repeated; agy does not
  repeat it after a provider error either.
- The process ends when the title is written, refused or cancelled. The
  conversation's process and session are not used.

**Model.** The one the conversation's process reports, else the Bot's, else
agy's default, at its low thinking level when agy lists one: `gemini-4-neon-high`
becomes `gemini-4-neon-low`, the same model. A model agy does not list gives
`failed`; no other model is used instead.

**What starts.** agy starts the owner's MCP servers with the process, as on each
of its starts, including the history reads TaroBird already makes. No setting
was found that leaves them out. Nothing of them reaches the request, and they
end with the process.

**What stays.** agy's own log file without the text, its cache of session
names, and an empty crash placeholder that the next agy start removes. No
conversation. agy also keeps a small file for each new workspace it is started
in, so the title uses the conversation's workspace and adds none.

**Refusals.** `engine_unsupported` when agy has no such call or does not accept
the token. The older one-process-per-turn Antigravity runtime has no title
call and still reports that it cannot.

**Token use** is in the reply and counted in the Bot's usage, also when the
answer is unusable. The shared rules are unchanged: no title under a USD budget
or a host turn limit, 12 seconds, a new message wins, one automatic attempt,
and a title typed by the owner is kept.

agy also names conversations in its own list. That request sees only the user's
message, together with TaroBird's private turn instructions, so it is not used.

There is no CLI change.

## Verification

- `tests/antigravity-title.test.ts`: over a real loopback socket: request
  fields and token, model choice, the repeated list and the single question,
  every refused answer, usage, cancellation, a crash, a process that never
  listens, adapter shutdown.
- agy 1.6.4 on macOS, isolated home, API-key sign-in, loopback model, through
  the real Bridge and title service, with a planted MCP server, hooks,
  `GEMINI.md` and `AGENTS.md`. The title took one request with no tools and none
  of the planted text, while the conversation's own request had both. The
  excerpts were in no file, the next turn did not contain them, and no process
  was left. With a model that did not answer, the request ended at 12 seconds
  with `failed`.
- Provider errors 400, 429 and 503: one request each.

Not verified: a signed-in Google account, how long its model list takes and its
title quality; Windows, Linux and other agy versions.
