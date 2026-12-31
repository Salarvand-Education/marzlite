# subgen

Rust subscription and template renderer for Marzban 0.8.4-dev. Add it to the panel with a path dependency. The caller owns login, token verification and issuance, URL prefix construction, traffic accounting, headers, permissions, rate limits, and HTTP status codes. The crate takes pre-resolved inbound/host metadata and does not open a database, contact a server, call Xray, or accept a signing key.

- `links`: ordered V2Ray share links, with optional `external_config` and reversal.
- `render`: `v2ray`, `clash`, `clash-meta`, `sing-box`, `v2ray-json`, or `outline`, optionally Base64-encoded. `SubUser.inbounds` maps lowercase protocol names to allowed tag arrays. Configuration order comes from the supplied ordered inbound map; the caller must remove disabled hosts before calling.
- `render_page`, `render_home`: MiniJinja rendering. Configured template files take precedence over the bundled fallback. Template files are operator-controlled, trusted inputs, not uploads from subscription users. Supply a UTC environment for any external Python oracle comparisons.

## Verify locally

`cargo test --locked` compares the six formats in both directions, plus the supplied HTML templates, with checked-in golden responses produced by the supplied Python reference using synthetic, inert endpoints and credentials. It also exercises probe-free edge cases. To regenerate the goldens, install Jinja2 3.1.4, PyYAML 6.0.2 and jdatetime into a clean venv, then run `TZ=UTC python tests/oracle.py /path/to/ref` with the supplied reference tree containing `app/` and `templates/`. The oracle stubs database, signing, Xray initialization and discovery. The supplied custom templates are included as private test fixtures only.

## Limits before cutover

- This is offline body parity for the checked-in cases, not a test of production HTTP routes, arbitrary templates, or installed clients. Production settings and credentials were not used in this package. Test imported data on an isolated staging copy before changing any route.
- Responses with fresh timestamps, wildcard addresses, multi-valued hosts or ports, or randomly chosen user agents can differ between otherwise equivalent requests. Validate structure/allowed values or freeze those inputs rather than comparing independent random draws. REALITY short IDs are selected per resulting node without mutating the inbound snapshot; the reference mutates its shared inbound cache after copying it, so fresh/random short-id output need not be byte-identical.
- The YAML serializer covers the JSON-like values emitted by the supplied templates, not arbitrary PyYAML aliases/tags, scalar types, or custom YAML 1.1 semantics. Remark substitutions cover ordinary named placeholders, escaped braces, and simple widths, not the entire Python format mini-language. Server-rendered timestamps use UTC. The HTML compatibility layer escapes JS delimiters in subscription links/URLs and rejects invalid username/status/reset-strategy display fields; inputs requiring this safety behavior intentionally do not reproduce raw Python output. Before production, audit custom HTML for any third-party scripts that can see the subscription URL or credentials.

This port and the bundled upstream fallback templates are distributed under AGPL-3.0. Marzban project: https://github.com/Gozargah/Marzban .
