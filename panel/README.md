# MarzLite

A Rust replacement for the Marzban master panel. It uses Marzban's existing MySQL schema and IDs; there is no import step. The API and bundled dashboard cover admin login, users, quotas, expiry, subscriptions, user templates, CLI, master Xray control and logs, basic billing, and opt-in notifications.

```sh
cargo build --release --locked
marzlite serve --env /opt/marzban/.env
marzlite cli --env /opt/marzban/.env --help
```

Keep sibling crates beside `panel/`: `xray-ctl`, `marzdash`, `subgen`, `marzban-cli`, `marzban-billing`, `marzban-notify`, and `marzban-tg-next`.

## Before switching

- Test on a disposable MySQL restore first, with Xray and the panel bound to loopback. `--no-xray` is a fixture-only option, never a production mode; it does not acknowledge queued Xray work.
- Do not run both panels or their scheduled jobs against the same live database. Keep the original instance and a verified private backup until rollback is no longer needed. Preserve the same subscription prefix and path, TLS files, Xray settings, and client-facing ports.
- MarzLite creates two InnoDB sidecar tables: `marzlite_xray_queue` for durable user enforcement and `marzlite_sub_bound_accounts` for accounts created or rotated by MarzLite. Provision both tables and the queue sentinel row using `src/db.rs` if the database account cannot create tables. Keep the existing Marzban schema and triggers. An API response saying a change was saved but Xray is pending means the database change committed and reconciliation will retry. Successful removal stops new logins; established Xray connections are not disconnected.
- Use an HTTPS subscription prefix in `XRAY_SUBSCRIPTION_URL_PREFIX` for absolute URLs behind ingress. For hosts using `{SERVER_IP}` or `{SERVER_IPV6}`, set these values explicitly behind NAT or whenever the local route source is not the address clients should use. Without a usable address the affected host is omitted instead of producing a blank endpoint.
- Keep session and subscription credentials out of ingress logs. Disable access logs for `/api/core/logs` and the configured subscription paths, or scrub query values **and** path tokens. Login limits use the trusted TCP peer, not arbitrary client forwarding headers. If ingress shares one peer across users, test its login behavior with ordinary concurrent use and plan a trusted client-IP mapping before switching.
- Admin sessions do not survive panel process restart. New subscription JWTs bind both immutable user ID and revocation generation. Old Marzban can read the JWT envelope after rollback, but ignores the added binding and uses timestamp checks. Do not assume identical revocation across rollback. Existing links issued by stock Marzban, including links issued at the creation or revoke timestamp, continue working on untouched accounts. After rollback, subscribers whose accounts were created or rotated by MarzLite should keep using their bound links and may need a new link if stock Marzban rotated their account before a later switch back. `/info` returns the existing bearer, not a newly issued one.

## Options and differences

- Bulk resets are DB-sudo-only and restricted to the caller's users. They do not activate on-hold users. Individual resets retain their separate Marzban behavior.
- Duplicate proxy credentials are rejected. Next-plan carry-over follows the option literally and supports users whose previous plan is unlimited.
- `MARZLITE_AUDITED_SUB_HTML` can point to the separately supplied reviewed subscription template. The exact file digest is pinned. Without it, or if validation fails, the built-in script-free page serves. The optional reviewed template uses third-party images, styles, and fonts, but no third-party scripts. The support button stays hidden until a specific HTTPS `SUB_SUPPORT_URL` is configured. Arbitrary HTML templates are not run on the panel origin.
- `MARZLITE_NOTIFICATIONS_ENABLED=1` enables configured HTTPS webhooks and validated Discord targets. `MARZLITE_OWNER_DISCORD_ENABLED=1` additionally allows stored owner Discord targets. Notification JSON omits credentials, private notes, links and webhook secrets of other endpoints. Delivery is in-memory. Confirm targets and consent before enabling any effect.
- `BILL_CURRENT_USAGE_ON_DELETE` defaults off, preserving existing trigger/accounting behavior. Billing uses current counters; no historical date filtering.
- `MARZLITE_TELEGRAM_ENABLED=1` enables the optional Telegram bot. Bot actions require a configured admin. As in stock Marzban, `/usage <username>` answers anyone who messages the bot. `MARZLITE_BACKUP_ENABLED=1` enables backup only if the underlying backup settings and an explicit `BACKUP_TELEGRAM_CHAT_ID` are also set. Both are off by default. The archive contains `.env` and private keys; verify and approve the destination and retention separately. Never run two pollers with the same token or two backup schedules. A backup-enabled deployment also needs a tested DB dump/restore route.
- Remote node runtime integration and background reminder delivery are separate work.

## Verify

`cargo test --release --locked`. The two ignored MySQL regression tests require dedicated local fixture schemas (`marzlite_reset_regression` and `marzlite_sub_regression`), created on loopback and supplied via `MARZLITE_RESET_TEST_DB` and `MARZLITE_SUB_TEST_DB`. They recreate their fixture tables, so never point them at a restored or live schema. Test HTTPS, subscription URL continuity, and rollback on a restored disposable instance before switching.

License: AGPL-3.0 (ports Marzban behavior and ships its dashboard).

## Subscription links for accounts MarzLite created or rotated

Every old-format link (the kind derived from the secret and a timestamp) returns 404 for these accounts, whatever its timestamp. External scripts that build links from the secret directly will break for them. Use the subscription URL the panel issues. Untouched imported accounts keep accepting old-format links.

## Proxy clients and local services

The generated Xray config blocks proxy inbounds from loopback and unspecified addresses and `localhost`, and the Xray management API listens on a unix socket in a private directory, not on a TCP port. Your Xray config file is not edited. A public DNS name that resolves to loopback is not matched by the block rule, so do not rely on it to protect other unauthenticated local TCP services.
