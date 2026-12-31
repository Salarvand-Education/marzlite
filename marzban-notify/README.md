# marzlite-notify

Marzban 0.8.4's webhook and Discord notifications for the Rust panel.

## Apply

Put this crate next to `panel/`, then from that directory:

    patch -p1 < marzban-notify/integration/marzlite-notify.patch

All logic is in the crate and in `panel/src/events.rs` (new). The edits to
`main.rs`, `api.rs` and `engine.rs` are one-line calls, so if the panel has
moved on, apply what `patch` accepts and re-add any rejected call by hand:

| Where | Call |
| --- | --- |
| login (failed / succeeded) | `events::login(user, ip, ok)` |
| add_user | `events::created` |
| modify_user | `events::updated(.., old_status, ..)` |
| delete_user, delete_expired, auto_delete | `events::snapshot` before, `events::deleted` after |
| reset_user / revoke_sub / active_next | `events::usage_reset` / `sub_revoked` / `reset_by_next` |
| review job | `events::reset_by_next`, `status_by_job`, `reminders` |
| startup / shutdown | `events::init` / `events::flush` |

The Telegram module's `Notifier` has the same event points and can be called
from `events.rs`.

## Settings (Marzban's names and defaults)

`WEBHOOK_ADDRESS` (comma separated), `WEBHOOK_SECRET`, `DISCORD_WEBHOOK_URL`,
each admin's Discord webhook, `NUMBER_OF_RECURRENT_NOTIFICATIONS` (3),
`RECURRENT_NOTIFICATIONS_TIMEOUT` (180), `JOB_SEND_NOTIFICATIONS_INTERVAL` (30),
`NOTIFY_REACHED_USAGE_PERCENT` (80), `NOTIFY_DAYS_LEFT` (3),
`LOGIN_NOTIFY_WHITE_LIST`, `NOTIFY_STATUS_CHANGE`, `NOTIFY_USER_CREATED`,
`NOTIFY_USER_UPDATED`, `NOTIFY_USER_DELETED`, `NOTIFY_USER_DATA_USED_RESET`,
`NOTIFY_USER_SUB_REVOKED`, `NOTIFY_IF_DATA_USAGE_PERCENT_REACHED`,
`NOTIFY_IF_DAYS_LEFT_REACHED`, `NOTIFY_LOGIN`.

## Differences from Marzban

* Discord login messages never include the typed password.
* An admin's own webhook is used only if it is a `discord.com` /
  `discordapp.com` webhook URL. (The panel API's prefix check,
  `https://discord.com`, also accepts hosts like `discord.com.example`.)
* Redirects are not followed, so the secret cannot be forwarded elsewhere.
* A reminder is re-armed when its condition stops holding (more data, later
  expiry, usage reset). Each reminder type is also gated by its own flag.
* Queued webhooks are in memory, as in Marzban (capped at 10,000).

## Tests

`cargo test` runs against a local fake receiver.
