# marzdash

Marzban's web dashboard, embedded in the panel binary. No files to deploy, no Node at runtime.

## Use
```toml
marzdash = { path = "../marzdash" }
```
```rust
let app = api_router().merge(marzdash::router(&dashboard_path));
```
`dashboard_path` is the `DASHBOARD_PATH` setting (default `/dashboard/`). The router owns that path and `/statics/*`, nothing else.

## Config
| What | When | How |
|---|---|---|
| `DASHBOARD_PATH` | runtime | argument to `router()`. The panel reads it from `.env`. |
| API base | frontend build | `/api/`, baked into the JS. Changing it needs `update-assets.sh --from-source` with `VITE_BASE_API` set. |

The frontend uses hash routing, so no server-side fallback to index.html is needed.

## Caching
* Hashed names (`index.a1cce931.js`): `public, max-age=31536000, immutable`.
* index.html, locales, favicons: `no-cache` plus ETag, answered with 304 when unchanged.
* Text files over 1 KB are gzipped ahead of time and sent when the client accepts gzip.

## Build one binary
```sh
scripts/build-release.sh ../panel            # -> ../panel/dist/marzlite
```
Checks asset hashes, builds with a static C runtime, and fails if the result is dynamic or lacks the dashboard.

## Assets
`assets/` is the build the live panel served on 2026-12-31 (copied from its container, Marzban 0.8.4 dev).
It is not the build committed in upstream v0.8.4, whose JS hashes differ.
Replace it with `scripts/update-assets.sh --from-source <Marzban checkout>` or `--from-build <dir>`.

## Test
`cargo test`, and `cargo run --example serve` to look at it in a browser.

Marzban and its dashboard are AGPL-3.0, so this crate is too.
