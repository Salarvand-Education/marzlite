# marzlite

A lightweight Rust replacement for the [Marzban](https://github.com/Gozargah/Marzban) panel. It keeps Marzban's API paths, dashboard and subscription links, and works on the existing Marzban MySQL database.

> Status: in development. The source is not in this repository yet.

## Layout

| Folder | What it is |
|---|---|
| `panel/` | the `marzlite` binary: API, database, jobs |
| `xray-ctl/` | Xray process supervisor and gRPC client |
| `subgen/` | subscription links and templates |
| `marzdash/` | Marzban's prebuilt dashboard, embedded in the binary |

The four crates sit side by side and `panel` depends on the other three by relative path. There is no workspace file at the root.

## Build

Needs a current stable Rust toolchain.

```sh
cd panel
cargo build --release      # binary: panel/target/release/marzlite
cargo test
```

## Run

Needs Xray (tested with 25.6.8) and a Marzban MySQL or MariaDB database.

```sh
marzlite serve --env /opt/marzban/.env            # --no-xray runs the panel without starting a core
```

Do not run marzlite and Marzban against the same database at the same time. To try it, load a dump of the Marzban database into a scratch server and point `SQLALCHEMY_DATABASE_URL` at that. Never commit dumps or `.env` files.

Without a TLS certificate the panel listens on `127.0.0.1` only.

## Environment variables

Read from the `--env` file; variables set in the process environment override it. Names match Marzban's.

| Variable | Default | Meaning |
|---|---|---|
| `SQLALCHEMY_DATABASE_URL` | (required) | `mysql://` or `mysql+pymysql://` URL of the Marzban database |
| `UVICORN_HOST` | `0.0.0.0` | listen address (with TLS) |
| `UVICORN_PORT` | `8000` | listen port |
| `UVICORN_SSL_CERTFILE`, `UVICORN_SSL_KEYFILE` | empty | TLS certificate and key, reloaded hourly |
| `DASHBOARD_PATH` | `/dashboard/` | where the dashboard is served |
| `SUDO_USERNAME`, `SUDO_PASSWORD` | empty | extra sudo admin that is not in the database |
| `JWT_ACCESS_TOKEN_EXPIRE_MINUTES` | `1440` | admin session length |
| `XRAY_JSON` | `./xray_config.json` | Xray config file |
| `XRAY_EXECUTABLE_PATH` | `/usr/local/bin/xray` | Xray binary |
| `XRAY_ASSETS_PATH` | `/usr/local/share/xray` | geoip and geosite files |
| `XRAY_EXCLUDE_INBOUND_TAGS` | empty | space separated inbound tags to leave unmanaged |
| `XRAY_FALLBACKS_INBOUND_TAG` | empty | fallbacks inbound (`XRAY_FALLBACK_INBOUND_TAG` also read) |
| `XRAY_SUBSCRIPTION_URL_PREFIX` | empty | public base URL of subscription links |
| `XRAY_SUBSCRIPTION_PATH` | `sub` | subscription path |
| `CUSTOM_TEMPLATES_DIRECTORY` | `/var/lib/marzban/templates/` | template overrides |
| `SUBSCRIPTION_PAGE_TEMPLATE` | `subscription/index.html` | |
| `HOME_PAGE_TEMPLATE` | `home/index.html` | |
| `CLASH_SUBSCRIPTION_TEMPLATE` | `clash/default.yml` | |
| `SINGBOX_SUBSCRIPTION_TEMPLATE` | `singbox/default.json` | |
| `V2RAY_SUBSCRIPTION_TEMPLATE` | `v2ray/default.json` | |
| `SUB_PROFILE_TITLE` | `Subscription` | title shown by client apps |
| `SUB_SUPPORT_URL` | `https://t.me/` | support link |
| `SUB_UPDATE_INTERVAL` | `12` | client refresh interval, hours |
| `USE_CUSTOM_JSON_DEFAULT` | `false` | serve JSON subscriptions by default |
| `USE_CUSTOM_JSON_FOR_{V2RAYN,V2RAYNG,STREISAND,HAPP,NPVTUNNEL}` | `false` | the same, per client |
| `ACTIVE_STATUS_TEXT`, `EXPIRED_STATUS_TEXT`, `LIMITED_STATUS_TEXT`, `DISABLED_STATUS_TEXT`, `ONHOLD_STATUS_TEXT` | English names | status words in remarks |
| `EXTERNAL_CONFIG` | empty | extra link added to subscriptions |
| `SERVER_IP`, `SERVER_IPV6` | empty | value of the `{SERVER_IP}` placeholders |
| `USERS_AUTODELETE_DAYS` | `-1` (off) | delete expired users after this many days |
| `USER_AUTODELETE_INCLUDE_LIMITED_ACCOUNTS` | `false` | |
| `JOB_RECORD_USER_USAGES_INTERVAL` | `10` | seconds between traffic reads |
| `JOB_REVIEW_USERS_INTERVAL` | `10` | seconds between quota and expiry checks |

## License

AGPL-3.0, as it ports Marzban behaviour and ships its dashboard.
