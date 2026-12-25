# Porting guide

`bot-worker/` is the Rust replacement for `gateway run`, the background process
of one Bot. The TypeScript under `src/` stays the reference: same start
arguments, same WebSocket frames, same files on disk, same text on screen. The
Hub, the App and the CLI must not be able to tell the two apart, and a Bot must
be able to go back to the TypeScript worker at any time with its data intact.

## Rules

1. **Port behaviour, not structure.** Read the whole TypeScript file first,
   including its comments; they record real incidents. Keep every branch,
   timeout, limit, order of writes and message text. Do not "improve" rules.
   If the original looks wrong, port it as it is and say so in the pull request.
2. **No stubs.** No `todo!`, `unimplemented!`, "later" comments or silently
   dropped branches. If something cannot be ported, stop and say so.
3. **Text comes from the original.** Copy user-visible strings exactly. Text
   that goes through `src/locales` uses the locale crate, not a new literal.
4. **Never panic on data.** Input from engines, files and the network can have
   any shape. `unwrap`/`expect`/indexing only where the program itself
   guarantees it.
5. **Never log secrets**, message text or file contents. Log lines use
   `tb_js::warn!` (stderr). `println!` is forbidden: stdout is the control
   channel to the Hub.
6. One copy of everything. A helper, and above all a queue, cache or lock that
   the original has once per process, lives in the lowest crate that needs it.

## Runtime model

Everything runs on **one thread** in a tokio `LocalSet`, like Node. Use
`Rc`, `RefCell`, `Cell`; no `Arc`, `Mutex` or `Send` bounds.

- A TypeScript class with internal async work becomes a cheap handle around
  `Rc<Inner>`; background work clones the `Rc`.
- **Never hold a `RefCell` borrow across `.await`, a callback or an event
  sink.** Copy what you need out first. This is the most likely source of
  runtime failures, so check every borrow for it.
- Calling an async function in JavaScript runs its synchronous part at once.
  A Rust future does nothing until polled. Use `tb_js::spawn(fut)` for
  `void f()` and `Promise::start(fut)` when the promise is stored: both run the
  synchronous part immediately.
- `this.tail = this.tail.then(...)` becomes `tb_js::promise::Chain`.
- `new Promise((resolve, reject) => …)` becomes `Deferred`.
- `AsyncLocalStorage` becomes a `static … : AsyncLocal<T>`; `run` is `scope`
  for async work. Its values reach everything started with `spawn` and
  `Promise::start`, as in Node. They do not reach a bare
  `tokio::task::spawn_local`, so do not use that.
- State after an `.await` may have changed; keep the original's re-checks.
- `finally` must also run on early return and on error. Prefer a small guard
  with `Drop`, or run the body in an inner `async` block and clean up after it.
  A future that is dropped (lost `select!`) skips code after its await: use a
  guard wherever the original relies on `finally`.
- Timers: `tokio::time`. Keep the exact durations. Tests may use
  `tokio::time::pause()`.
- Do not block the thread. Short synchronous reads that the original also does
  synchronously are fine; hashing or parsing megabytes belongs in
  `tokio::task::spawn_blocking`.

## `tb-js`

| TypeScript | Rust |
|---|---|
| `Error`, classes, `instanceof`, `.code`, `.cause` | `JsError`, `JsError::class(&["Child", "Parent"], …)`, `.is("Parent")`, `.has_code("ENOENT")` |
| `throw new Error(…)` | `bail!("…")` |
| `Promise<T>` result | `Res<T>` |
| `unknown` / JSON | `tb_js::Value`, helpers in `json::ValueExt` (`str_prop`, `i64_prop`, `truthy`, …) |
| `JSON.stringify` / `JSON.parse` | `json::stringify`, `stringify_pretty`, `json::parse` (accepts lone surrogates) |
| object literal with optional keys | `obj!{ "a": x, "b" ?: option, ..map }` |
| `.length`, `.slice`, `.trim()` on text | `string::len16`, `slice16`/`head16`/`tail16`, `string::trim` |
| `/…/iu.test(s)`, `.replace(/…/g, "$1")` | `re!(r"…", "iu").test(s)`, `.replace_all(s, "$1")`, `.replace_all_with` |
| `z.object({...}).strict()` | `z::strict([...])`, static schemas with `schema! { pub fn name() = …; }` |
| `AbortController`, `signal.throwIfAborted()` | `AbortController`, `signal.throw_if_aborted()?`, `signal.race(fut)`, `on_abort` (keep the guard!) |
| `node:fs/promises`, `node:path`, `node:crypto` | `tb_js::fs`, `path`, `hash` |
| `Date.now()`, `toISOString()` | `time::now_ms()`, `time::iso(ms)` |
| `Number(text)`, `parseFloat`, `Math.round`, `String(value)` | `number::from_text`, `parse_float`, `round`, `json::to_text` |
| `list.sort()`, `localeCompare`, `Object.entries` | `string::compare_code_units`, `locale_compare`, `object_order::entries` |
| `const NAMES = ["a", "b"] as const` | `names! { … }`: an enum with its texts and its schema |

Details that matter:

- `len16`, `slice16` count UTF-16 units, like `.length` and `.slice`. Never use
  `str::len()` or byte slicing for a limit or cut that the original does.
  Limits in a schema (`.min`, `.max`, `.length`) count code points, as Zod does.
- `serde_json::to_string` is not `JSON.stringify` (numbers differ). Anything
  that is hashed, compared, stored or sent goes through `tb_js::json`.
- Object keys keep insertion order. Build objects in the original's order.
- `undefined` means the key is absent; `null` is `Value::Null`. Keep the
  difference in everything that is written or sent.
- `a || b` treats `""` and `0` as missing, `a ?? b` does not.
- `Array.sort` with a comparator is stable, like `sort_by`.
- `localeCompare` is `string::locale_compare`.

Use typed structs for internal state. Keep protocol payloads that are only
validated and passed on as `Value`.

## Crates

| Crate | From |
|---|---|
| `tb-js` | JavaScript runtime parts, `zod` |
| `tb-engine-api` | `src/codex/adapter.ts` |
| `tb-locale` | `src/locales`, `src/runtime/locale.ts`, `src/core/locale.ts` |
| `tb-protocol` | `src/client-protocol` (what the worker uses) |
| `tb-engine-kit` | what all engine adapters share: starting programs, streams, ACP, quota |
| `tb-state` | `src/state` |
| `tb-config` | settings, model lists and their discovery |
| `tb-media` | documents, voice, images, cron expressions |
| `tb-board` | board, Mini Bus and crew stores |
| `tb-core-api` | the seams between the core and its channel |
| `tb-runtime` | `src/runtime`: bridge, sessions, schedules, capabilities |
| `tb-cards` | run, approval, settings and notice cards |
| `tb-delivery` | files and replies of an answer |
| `tb-bus` | `src/bus` and the team commands |
| `tb-engine-*` | one per engine |
| `tb-core` | message handling, turns, commands, card actions |
| `tb-gateway` | `src/gateway` |
| `tb-worker` | the program itself |

Each crate only uses crates above it.

Module names follow file names: `src/state/cron-store.ts` is
`tb_state::cron_store`. Functions and types keep their names in Rust spelling,
so that both versions can be searched side by side.

## Proof

Each module needs evidence that it behaves like the original:

1. **Recorded results.** For parsing, formatting, validation, ordering and
   state files, write a generator `bot-worker/vectors/<area>.mjs` (or `.ts`,
   run with `npx tsx`) that imports the TypeScript module, runs it on synthetic
   inputs including odd ones, and writes `<area>.json`. The Rust test replays
   it. Aim at every branch, not at a number of cases.
2. **Ported tests.** `tests/` has tests for almost every module. Port the ones
   that check behaviour of the code you port; they contain the hard cases.
3. Files written by one version must be readable by the other, byte for byte
   where the original compares or hashes them.

Synthetic data only: no real names, paths, tokens or conversations. Tests use
temporary directories and never touch the real Host, `~/.codex`, `~/.claude`
or any running process they did not start.

## Dependencies

No new one without need; prefer what the workspace already lists. Licenses must
be compatible with AGPL-3.0 (MIT, Apache-2.0, BSD, ISC, MPL-2.0, Unicode-3.0).
