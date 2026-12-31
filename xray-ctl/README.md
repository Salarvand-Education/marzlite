# xray-ctl

Runtime user and traffic control for Xray-core 25.6.8, plus the process supervisor.
Matches the lead's versions (tonic 0.12, prost 0.13). Generated gRPC code is checked in
(`src/gen`), so building needs no protoc.

```rust
let core = Core::new("/usr/local/bin/xray", "/usr/local/share/xray"); // Arc<Core>
core.start(config_json).await?;              // returns once Xray reports ready
let api = XrayApi::new(api_port);            // or XrayApi::with_channel(channel) for a node

api.add_user("Vless Real", &Account {
    email: "12.ali".into(),                  // "{id}.{username}"
    protocol: "vless".into(),                // vless | vmess | trojan | shadowsocks
    settings: json!({"id": uuid, "flow": ""}),
}).await?;
api.remove_user("Vless Real", "12.ali").await?;

let users: Vec<(String, u64)> = api.user_stats(true).await?;  // up+down, then zeroed
let (up, down) = api.outbound_stats(true).await?;
```

| Item | Notes |
| --- | --- |
| `Error` | `EmailExists`, `EmailNotFound`, `TagNotFound`, `Unreachable`, `InvalidAccount`, `Api` |
| Also on `XrayApi` | `list_users(tag)`, `uptime()` |
| `Core` | `start`, `restart`, `stop`, `started()`, `version()`, `subscribe_logs()`, `recent_logs()` (last 100) |

## Rules for the caller

* **Never `restart` for a user change.** It drops every connection. Use `add_user` and
  `remove_user`. Put all current users into the config given to `start`.
* **Update = `remove_user` then `add_user`** (UUID revoke, flow change).
* **Remove does not cut open connections.** New ones are refused; open ones keep passing
  data until they close. This applies to delete, disable, expiry and quota. It is Xray's
  behaviour, and Marzban uses the same call.
* **Flow is sent as given.** Blank it unless the inbound is tcp/raw/kcp with tls/reality and
  no HTTP header.
* Emails (case-insensitive) and UUIDs must be unique. Xray indexes users by both.
* `user_stats(true)` zeroes the counters. Persist at once; a lost reply loses those bytes.
* The API has no authentication. Keep it on 127.0.0.1; other local processes can reach it.
* `Core` does not restart a crashed Xray. Poll `started()`.
* `start` waits for the "started" log line, so `loglevel` must be `warning` or lower severity.
* The node channel needs tonic's TLS feature in the node crate. Not tested here against a node.

## Tests

```sh
XRAY_BIN=/path/to/xray cargo test -- --nocapture   # also needs openssl
```

Without `XRAY_BIN` the real-Xray tests return early and count as passed. They run a server
and a client on loopback using `tests/fixtures/inbounds.json`, a scrubbed copy of the eight
live inbound types (ports, keys, certificates and names replaced; `mark` and
`tcpCongestion` removed because they need privileges or kernel modules):
traffic per inbound, add/remove while streams stay open, 3600 calls of churn, stats, typed
errors, and core start/restart/stop. vmess, trojan and shadowsocks are tested for API
add/duplicate/remove only, not for traffic. `xtls-rprx-vision` traffic is not tested.
