# Rust replay window experiment

Development measurement only. Neither the desktop nor the standalone package loads this extension. The comparison replaces one database method on a throwaway store. Membership, floor checks, interpretation of old events, deletion projections and the final byte limit stay in the shared Hub. The extension borrows the existing SQLite connection for one synchronous statement and returns bounded records. The first byte indicates more rows. Each record has little-endian seq and timestamp (i64), kind and body lengths (u32), then UTF-8 kind and body. A body length of u32::MAX requests the normal one-row read.

Build the current checkout and the optional unchanged baseline in separate directories using the repository build instructions. Keep the Cargo output and temporary state in an isolated build workspace. Only load the extension you built locally.

```sh
cargo build --locked --release --manifest-path experiments/hub-replay/Cargo.toml
node experiments/hub-replay/compare.mjs "$CARGO_TARGET_DIR/release/libreplay_window.dylib" "$BASE_CHECKOUT"
```

The script alternates implementations over identical events, checks exact response bytes and exercises personal hides and membership denial. Values are P50 and P95 in milliseconds, including serialization. This does not establish a portable native loading, signing or update policy. Measure against bounded SQL before considering those changes.
