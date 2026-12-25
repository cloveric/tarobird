# Kimi Bots write conversation titles

A Kimi Bot can now name a conversation after its first finished exchange and
when the owner chooses **Regenerate title**. Its side conversation cannot run
beside a turn, keeps read-only tools and is stored until it is deleted, so it
does not qualify.

## The call

`KimiAcpAdapter.openTitleSession` runs one non-interactive prompt,
`kimi --prompt --stdin`, with an agent whose tool list is empty
(`src/codex/kimi-title.ts`).

- Kimi always stores a session, so the process gets a Kimi home of its own in a
  private temporary folder. The home is deleted when the title is written,
  refused or cancelled. One left by a killed worker is deleted by a later title
  after an hour.
- The home holds links to the owner's `config.toml`, `credentials`, `oauth`,
  `device_id` and `region`. The sign-in is not read or copied by TaroBird, and
  Kimi's refresh lock (`oauth/`) stays the owner's own.
- There is no `mcp.json`, plugin, skill or `AGENTS.md` in that home, and the
  working directory is empty.
- The excerpts go over standard input, not on the command line.
- One attempt and one step: Kimi does not retry or continue.
- Kimi records the tools it offered the model. If that record is not empty the
  answer is dropped and the Bot reports `engine_unsupported`.
- The conversation's process and session are not used, so an idle one keeps
  running and a running turn is not disturbed.

**Model.** The one the conversation's process was started with, else the Bot's,
else Kimi's default.

**Refusals.** `engine_unsupported` when:

- Kimi is older than 2.11.0, the version this was verified on;
- the owner's `config.toml` has `[[hooks]]`. Kimi has no switch to leave them
  out of one run: their commands would run for the title and be handed its
  text;
- Windows does not let TaroBird create file links. The files are not copied
  instead.

A `config.toml` that cannot be read gives `failed`.

**Token use** is read from Kimi's own record in the temporary home and counted
in the Bot's usage, also when the title fails. The shared rules are unchanged:
no title under a USD budget or a host turn limit, 12 seconds, a new message
wins, one automatic attempt, and a title typed by the owner is kept.

There is no CLI change.

## Verification

- `tests/kimi-title.test.ts`: command line, environment and contents of the
  home; links and not copies; one question only; every refused answer; usage on
  failure; cancellation, adapter shutdown and stale homes; version gate; hooks
  and an unreadable configuration.
- Kimi 2.11.0 on macOS, isolated home, loopback model, through the real Bridge
  and title service, with a planted MCP server, skill and `AGENTS.md`. The title
  took one request with no tools and none of the planted text; no MCP server
  started; the excerpts were in no file afterwards; the next turn did not
  contain them; no temporary home and no process was left. With `[[hooks]]`
  the reason was `engine_unsupported` and the model got no request. With a model
  that did not answer, the request ended at 12 seconds with `failed`.

Not verified: a real Kimi account, its title quality and a sign-in refresh
through the links; Windows, Linux and other Kimi versions.
