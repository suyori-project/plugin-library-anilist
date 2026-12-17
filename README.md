# Suyori AniList Library Sync Plugin

Official AniList library synchronization plugin for [Suyori](https://github.com/suyori-project), licensed under `AGPL-3.0-or-later`.

`suyori-plugin-library-anilist` bridges AniList's GraphQL API and OAuth 2.0 linking flow to Suyori's `LibraryPluginService` ConnectRPC contract for the `Anime` domain.

## Capabilities

- **Full Native Status Mapping**: Maps all six canonical watch statuses (`Watching`, `Rewatching` ↔ `REPEATING`, `Paused`, `Completed`, `Plan to Watch` ↔ `PLANNING`, `Dropped`).
- **Pull, Delta, Push, and Delete**: Fetches `MediaListCollection` entries (`POINT_100` normalized scores, rewatch counts, notes, private flag, custom lists, fuzzy start/completion dates), queries activity watermarks, filters timestamp deltas, and runs `SaveMediaListEntry` / `DeleteMediaListEntry` mutations.
- **OAuth 2.0 Account Linking**: Builds AniList authorization URLs and exchanges authorization codes using a `file://`-mounted client secret.
- **Live Rate-Limit Reporting**: Exposes AniList's `X-RateLimit-Limit` and `X-RateLimit-Remaining` headers through `GetRateLimitStatus`.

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
```
