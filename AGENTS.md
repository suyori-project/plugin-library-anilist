# Repository Instructions (`plugin-library-anilist`)

## Scope
Official Suyori library synchronization plugin (`AGPL-3.0-or-later`) implementing `suyori.plugin.v1.PluginService` and `suyori.plugin.v1.LibraryPluginService` over ConnectRPC for AniList Anime lists and OAuth2 linking.

## Architectural Rules
- Keep this plugin a thin protocol mediator translating AniList GraphQL and OAuth2 APIs into Suyori v1 contracts; 3-way conflict resolution and sync scheduling remain in `suyori-core`.
- Enforce `#![forbid(unsafe_code)]`, `#![warn(missing_docs)]`, and zero `.unwrap()` / `.expect()` in production library and binary code.
- Load OAuth client secrets strictly via `file://` secret files (`suyori_plugin_sdk::read_secret_file`) wrapped in `SecretString`; never log tokens or secrets.
- Track live `X-RateLimit-Limit` / `X-RateLimit-Remaining` headers from AniList responses and surface them via `PluginLifecycle::rate_limits()`.
- Use `rustls` and `time`; avoid OpenSSL and banned crates (`serde_yml`, `chrono`).
- Expose both `pub fn build_router(config: AniListLibraryConfig) -> Router` in `src/lib.rs` and a standalone binary in `src/main.rs`.

## Validation
Run `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace --locked`, and `cargo-deny check`, and sign commits (`git commit -S`).
