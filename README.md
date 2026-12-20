# Suyori AniList Library Sync Plugin

Official AniList library synchronization plugin for [Suyori](https://github.com/suyori-project), licensed under `AGPL-3.0-or-later`.

`suyori-plugin-library-anilist` bridges AniList's GraphQL API and OAuth 2.0 linking flow to Suyori's `LibraryPluginService` ConnectRPC contract for the `Anime` domain.

## Sync behavior

The plugin links an AniList account with OAuth 2.0 and checks the authenticated viewer before reading the Anime collection. It reads every chunk and includes titles that appear only in custom lists. Each entry keeps its status, progress, rewatch count, score, notes, privacy setting, lists and available dates.

AniList does not provide deletion records. `ListRemoteDelta` returns a complete snapshot so Core can compare it with the previous one. The plugin rejects incomplete pages, conflicting copies of an entry and collections that reach [AniList's 11,000-entry visibility limit](https://docs.anilist.co/guide/graphql/queries/media-list). A failed read must leave the last successful snapshot intact.

An explicit zero score, empty or null note, or empty list membership signals a removal. An omitted field carries no instruction to clear it. Updates and deletions accept only AniList Anime identifiers. The plugin reports live quota information through `GetRateLimitStatus`.

## Configuration

| Environment Variable | Required | Description |
| --- | --- | --- |
| `SUYORI_LISTEN_ADDR` | No | Listen address (default `0.0.0.0:8081`) |
| `ANILIST_GRAPHQL_URL` | No | AniList GraphQL endpoint (default `https://graphql.anilist.co`) |
| `ANILIST_OAUTH_AUTHORIZE_URL` | No | OAuth authorize endpoint (default `https://anilist.co/api/v2/oauth/authorize`) |
| `ANILIST_OAUTH_TOKEN_URL` | No | OAuth token endpoint (default `https://anilist.co/api/v2/oauth/token`) |
| `ANILIST_CLIENT_ID` | No | AniList OAuth application client ID (required for OAuth linking) |
| `ANILIST_CLIENT_SECRET_FILE` | No | `file://` path to AniList OAuth client secret |
| `ANILIST_TIMEOUT_MS` | No | Outbound HTTP request timeout in milliseconds (default `10000`) |

## Documentation & Contracts

- Operator setup and deployment guides: [`suyori-project/docs`](https://github.com/suyori-project/docs)
- Wire contracts (`suyori.plugin.v1.LibraryPluginService`): [`suyori-project/contracts`](https://github.com/suyori-project/contracts)

## Building and Testing

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --locked
cargo deny check
docker build -t local/ani-list:verify .
python3 tests/snapshot_container.py local/ani-list:verify
```

The container check uses Linux host networking with both listeners bound to loopback. It supplies generated test entries and an ephemeral test credential. See [the fixture notes](tests/fixtures/README.md) for the public schema and anonymous error captures.
