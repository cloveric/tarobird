# OpenCode Bots write conversation titles

An OpenCode Bot can now name a conversation after its first finished exchange
and when the owner chooses **Regenerate title**. Its side conversation keeps
read-only tools and is stored until it is deleted, so it does not qualify.

## The call

`OpenCodeAcpAdapter.openTitleSession` starts `opencode serve` for the one
request (`src/codex/opencode-title.ts`) and uses OpenCode's text route,
`POST /api/experimental/generate/text`. OpenCode describes it as one stateless
generation: it takes a prompt and a model, has no session, and has no field for
tools.

- The server listens on 127.0.0.1, on a port the system picks, with a random
  password made for it. It ends as soon as the title is written or refused.
- An empty request is sent first. Only a server that answers that the prompt is
  missing gets the excerpts; any other answer is `engine_unsupported`.
- The route loads its configuration on first use and until then answers that it
  does not know the model. That answer comes before any model is called, so the
  request is repeated for up to six seconds. No other answer is repeated.
- The conversation's process and session are not used.

**Model.** The one the conversation's process reports, else the Bot's, else
OpenCode's default. The route reads the owner's global configuration only: a
model defined in the workspace's `opencode.json` is not found and the title
fails.

**What starts.** OpenCode loads the owner's global plugins and starts the
owner's global MCP servers, as on each OpenCode start. A plugin can supply a
model's sign-in, so they are not switched off. Nothing of them reaches the
request, and they end with the server.

**What stays.** Lines in OpenCode's own log, without the text. The first time
an OpenCode home runs a server, OpenCode also registers its configuration
folder as a project and caches the MCP tool list. No session or message.

**Token use** is not in the route's reply. The title counts as an unmetered
request in the Bot's usage, as for Claude and OMP. The shared rules are
unchanged: no title under a USD budget or a host turn limit, 12 seconds, a new
message wins, one automatic attempt, and a title typed by the owner is kept.

There is no CLI change.

## Verification

- `tests/opencode-title.test.ts`: over a real loopback socket: route check
  before the excerpts, request fields, password, catalog wait, no repeat after
  a provider error, cancellation, lost server, adapter shutdown.
- OpenCode 2.6.7 on macOS, isolated home and state directory, loopback model,
  through the real Bridge and title service, with a planted global plugin, MCP
  server, `AGENTS.md` and skill. The title took one request with no tools, no
  system prompt and none of the planted text. Row counts in all 34 database
  tables were unchanged, the excerpts were in no file, the next turn did not
  contain them, and no process was left. With a model that did not answer, the
  request ended at 12 seconds with `failed`.
- A workspace `opencode.json` with its own MCP server: that server did not start.

Not verified: a real provider account and its title quality, Windows, Linux,
and other OpenCode versions. The route is marked experimental by OpenCode; if
it goes away the Bot reports `engine_unsupported`.
