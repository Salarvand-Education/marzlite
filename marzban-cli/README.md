# marzlite-cli

`marzban-cli` for the Rust panel. Same commands as Marzban 0.8.4
(`admin list|create|update|delete|import-from-env`, `user list|set-owner`,
`subscription get-link|get-config`) plus `admin reset-password`.

`integration/marzlite-cli.patch` adds the commands to the panel binary
(`panel/src/cli.rs` implements `Core` on the panel's own code). Keep this crate
next to `panel/`, apply with `patch -p1` from the directory above it, then:

```
marzlite cli [--env /opt/marzban/.env] admin list
ln -s marzlite marzban-cli && ./marzban-cli admin reset-password -u NAME
```

Passwords are typed without echo or read from `MARZBAN_ADMIN_PASSWORD`; there
is no password flag, so they stay out of shell history and `ps`.

Differences from Marzban: `admin list` shows whether a Discord webhook is set,
not its URL; long configs print directly instead of opening a pager;
`--output` files are readable by the owner only; shell completion is not ported.
