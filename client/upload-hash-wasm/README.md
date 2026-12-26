# Optional incremental upload hashing

Provision the Rust target `wasm32-unknown-unknown` and the packages from Cargo.lock on the build machine. From client, run `TAROBIRD_UPLOAD_WASM=1 npm run build` to embed the module only in the upload worker. The build runs Cargo offline with the locked dependencies. Without this flag the worker runs the incremental JS implementation. WebAssembly startup failure also selects JS. No extra URL, file path or user data reaches the module.

The SHA-256 implementation is provided by RustCrypto sha2. Keep the package notices and distribution review in sync before enabling it for a release. Test both builds with client/tests/upload-digest.test.ts and the client and Hub upload suites.
