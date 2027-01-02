# Official Wasm distribution

These two `.irisplugin` archives and `index.json` are the frozen `0.0.9` official
Wasm distributions generated from `crates/iris-plugin-guides` (`v0.0.7`) and
`crates/iris-plugin-webdav` (`v0.0.13`) through the public SDK. They are embedded
into the host executable for offline integrity inspection (`Bundled::embedded`) only.

**Zero built-in trust roots**: embedding an archive or matching `index.json` does
**not** grant trust or installation approval. `apps/desktop/src/ui/plugins/offline.rs`
ships with `PLAYER_RELEASES = &[]`; installing or enabling any package requires an
independent Ed25519 release approval checked against local revocations and explicit
user confirmation. A user-writable manifest or index cannot claim a reserved `iris.*`
identity.

**Iris Next WebDAV source boundary**: the embedded `iris.webdav.irisplugin` (`v0.0.13`,
`entry: "plugin.wasm"`, `api_version: "0.0.9"`) is retained as the frozen `0.0.67`
Wasm artifact and is not enabled by Iris Next's “浏览来源” (`declares_provider`
requires `entry: "plugin.js"` with `api_version: "0.0.10"`). For Iris Next WebDAV
source browsing (including remote non-media files such as PDFs), assemble the script
candidate under `plugins/bundled/webdav` (`v0.0.14`) via `scripts/official_packages.py assemble`.

Rebuild or verify official packages after changes to official sources, API, SDK or Rust toolchain:

```text
rustup target add wasm32-unknown-unknown
python3 -B scripts/build-official-plugins.py --output Resources/Plugins
python3 -B scripts/build-official-plugins.py --check --output Resources/Plugins
python3 -B scripts/build-official-plugins.py --verify-embedded
cargo test --locked -p iris-plugin-host --test bundled_runtime
python3 -B scripts/official_packages.py verify <staged-dir>
```

`--check` validates archive/content hashes, manifests and the source stamp without
compilation. `--verify-embedded` rebuilds into `target/` and enforces byte-for-byte
equality with this directory on all platforms (Windows, macOS, and Linux). Do not edit
the generated archives or hashes by hand.

`scripts/build-official-plugins.py` uses `x86_64-unknown-linux-gnu` (`Rust 1.100.0`) as
the single canonical build host: on Linux `x86_64` it builds natively, on macOS and
Windows it automatically delegates to the SHA-256-pinned `linux/amd64` container
(`rust:1.100.0-slim-bookworm@sha256:5d3170f8660a07782d5ff42abc55601d2df51d49e5397a8f22247341a658e128`)
via Docker/Podman (or WSL2 `x86_64` on Windows), and normalizes workspace, Cargo
registry, and `rust-src` paths to POSIX prefixes (`/cargo/deps/...`, `/rustc/<commit>/...`).
CI rebuilds inside the pinned `linux/amd64` container and enforces byte-for-byte
`--verify-embedded` archive equality across Linux, macOS, and Windows.

`cargo test --locked -p iris-plugin-host --test bundled_runtime` compiles both embedded
guests to `pulley64` bytecode, instantiates them under the real host `Executor`/`Runner`,
verifies bounded handle/store accounting and revocation behavior, and validates all
21+ example manifests.

Wasmtime compiles plugin modules to `pulley64` interpreter bytecode stored in read-only
memory (`PROT_READ` / `PAGE_READONLY`), never allocating executable pages (`PROT_EXEC`
or `MAP_JIT`). `Resources/Iris.entitlements` is therefore an empty `<dict/>` with zero
JIT or unsigned-executable-memory exceptions. The release packager verifies that signed
entitlements match `<dict/>`.
