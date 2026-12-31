# marzlite-tg

Marzban 0.8.4's Telegram features for the Rust panel: admin bot, event reports,
hourly backup. Its own crate; the core plugs in through one trait.

## Merge into the master panel (V2 source, sha256 812cb831...)

1. Copy this crate to `marzban-tg/` beside `panel/`.
2. From the repo root: `patch -p1 < marzban-tg/integration/marzlite-tg.patch`
3. `integration/panel.Cargo.lock` is the lock file that built; copy it to `panel/Cargo.lock`
   if you build with `--locked` (it is valid only on this source snapshot). The new crates need downloading.
4. `cargo test` in `marzban-tg/` and `panel/`.

The patch adds `panel/src/tg.rs` (the `Panel` adapter, report hooks, startup)
and small hooks: `main.rs` (start), `events.rs` (REST reports), `api.rs`
(login and delete reports), `engine.rs` (reports from background jobs) and
`system.rs` (two functions made crate-visible). Delete the README line saying
the bot and backup are separate work.

## Switches (both off by default)

The Marzban `.env` already holds a live token, so its keys alone start nothing.

| Key | Effect |
| --- | --- |
| `MARZLITE_TELEGRAM_ENABLED=1` | admin bot and event reports |
| `MARZLITE_BACKUP_ENABLED=1` | scheduled backup (also needs `BACKUP_SERVICE_ENABLED=true`) |
| `MARZLITE_BACKUP_APP_DIR`, `MARZLITE_BACKUP_DATA_DIR` | default `/opt/marzban`, `/var/lib/marzban` |
| `MARZLITE_TELEGRAM_API_BASE=http://127.0.0.1:PORT` | local fake Telegram; loopback only |

With `--no-xray`, Telegram stays off unless the loopback fake is set, so a test
run on a restored copy cannot poll or message with the real token.

## Behaviour in the panel

* Bot actions use the same `users::*` calls as REST, including the delete
  billing hook and the Xray queue. If Xray refuses a change, the bot still
  reports success: the change is saved, the panel retries, and a warning is logged.
* Bot-created users have no owning admin, as in Marzban.
* Bot actions send Telegram log lines only, not webhooks or Discord.
* Background limit/expiry, activation, next plan and auto-delete now send
  Telegram reports. They still send no webhooks (they did not before this patch).
* Changes made with the CLI are not reported.

## Settings (same `.env` keys as Marzban)

`TELEGRAM_API_TOKEN`, `TELEGRAM_ADMIN_ID` (comma separated),
`TELEGRAM_LOGGER_CHANNEL_ID`, `TELEGRAM_PROXY_URL`,
`TELEGRAM_DEFAULT_VLESS_FLOW`, `NOTIFY_STATUS_CHANGE`, `NOTIFY_USER_CREATED`,
`NOTIFY_USER_UPDATED`, `NOTIFY_USER_DELETED`, `NOTIFY_USER_DATA_USED_RESET`,
`NOTIFY_USER_SUB_REVOKED`, `NOTIFY_LOGIN`.

Backup: `BACKUP_SERVICE_ENABLED`, `BACKUP_TELEGRAM_BOT_KEY` (else the bot
token), `BACKUP_TELEGRAM_CHAT_ID` (else the first admin),
`BACKUP_CRON_SCHEDULE` (5 fields, server local time, default `0 * * * *`).

## Backup

The AC-Lover layout: `/opt/marzban` and `/var/lib/marzban` (without
`xray-core`, raw `mysql` files and `backup`), plus the database from
`SQLALCHEMY_DATABASE_URL`, dumped to
`var/lib/marzban/mysql/db-backup/<name>.sql`. Over 49 MB it is sent in parts:
`cat backup_X.zip.* > backup_X.zip`. A failed or cut-off dump sends an error to
the chat instead. **The zip holds `.env` and certificate keys** (as the current
backup does): keep that chat private.

MySQL runs through `docker exec` in `BACKUP_MYSQL_CONTAINER` (default
`marzban-mysql-1` when the compose file runs MySQL; `none` = the host's
`mysqldump`). The password is passed in `MYSQL_PWD`, not on the command line.
The panel needs permission to run `docker` in that mode.

Restore: unzip to a scratch directory, copy the files back, then
`docker exec -i marzban-mysql-1 mysql -uroot -p < marzban.sql`.

```
marzlite-backup --once           # send now (also for system cron)
marzlite-backup --out test.zip   # dry run, sends nothing
```

## Switching over

* Only one bot can poll a token. Stop the Python panel before starting this
  one, or Telegram answers `409 Conflict`.
* Turn off the old backup cron (`crontab -l`), or you get two backups.

## Differences from Marzban

* Login reports never include the typed password.
* "Yes" / "Done" buttons work once and expire on restart or a newer question.
  A charge that only resets the user now asks first.
* Updates sent while the bot was down are dropped at start.
* Admin actions need both the sender and the chat in `TELEGRAM_ADMIN_ID`
  (so a private chat; a group id as admin does not work).
* Bulk create is capped at 200; bulk data change never turns a limit into 0
  (unlimited); inbound removal never leaves a user with none.
* Edit sends only the fields you changed.
* `/usage <username>` stays public, as in Marzban.

## Tests

`cargo test` uses a fake Telegram API (`tests/common`) and an in-memory panel.
Nothing is sent to Telegram.
