# Native Bot worker

`tarobot-worker` is the background process of one Bot, written in Rust. It
replaces `gateway run` of the Node.js program in the desktop packages: same
start arguments, same messages to the Hub, same files on disk, same texts. It
needs a fraction of the memory, because it does not carry a JavaScript runtime.

The TypeScript under `src/` stays the reference, and stays in every package as
the fallback. The standalone CLI package has only the Node.js worker.

## Which worker runs

The Hub decides at every start of a Bot (`src/hub/worker-process.ts`):

1. `TAROBOT_BOT_WORKER=native` or `node` in the environment of the Hub;
2. `worker-runtime.json` in the Hub's folder, for the host or a single Bot:

   ```json
   { "default": "native", "bots": { "<bot id>": "node" } }
   ```

3. the native worker, if the package carries one for this computer.

A damaged file means the Node.js worker. The Hub also goes back to it, until it
is restarted itself, when the native worker cannot be started, says that it
cannot serve a Bot (exit code 78) or ends three times within ten minutes without
a clean stop. Exit code 73 is no failure: an earlier worker of the Bot is still
alive, and the Hub tries again. The two never run for the same Bot at the same
time, and each continues with the files the other left.

`TAROBOT_WORKER_BINARY` points a development Hub at a local build.

## Build

```sh
node scripts/build-bot-worker.mjs                    # this computer
cargo build --manifest-path bot-worker/Cargo.toml    # while developing
```

Desktop builds do this by themselves (`scripts/prepare-desktop-host.mjs`).

## Test

```sh
npm run bot-worker:record                                    # what the TypeScript answers
npm run bot-worker:test                                      # the same questions, in Rust
```

The records in `bot-worker/vectors` are made from the sources of the checkout
and are not committed. After a change to `src/locales`, the recording also
renews the message table in `crates/locale/data`, which is.

`bot-worker/tests/live` runs a real Hub twice, once with each worker, with
scripted engines and a temporary home, plays the same conversation and compares
every message, card and file:

```sh
WORKER=<path of tarobot-worker> npx tsx bot-worker/tests/live/compare.ts codex
```

After a change to `Cargo.lock`: `node scripts/bot-worker-licenses.mjs generate`
and `npm run acknowledgements:generate`.

## Changing behaviour

Make the change in TypeScript and in Rust, in one pull request. Files keep their
names (`src/state/cron-store.ts` is `crates/state/src/cron_store.rs`), so both
versions can be read side by side. [PORTING.md](PORTING.md) has the rules and the
vocabulary for moving code from one to the other.
