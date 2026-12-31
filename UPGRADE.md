# Upgrading

## New binary

A restart stops Xray with the panel, so connected users drop for a few seconds. Admins have to sign in again.

```sh
cd marzlite && git pull
(cd panel && cargo build --release --locked)
sudo cp -a /usr/local/bin/marzlite /usr/local/bin/marzlite.prev
sudo install -m 755 panel/target/release/marzlite /usr/local/bin/marzlite
sudo systemctl restart marzlite
systemctl status marzlite --no-pager && journalctl -u marzlite -n 30 --no-pager
```

To go back:

```sh
sudo install -m 755 /usr/local/bin/marzlite.prev /usr/local/bin/marzlite
sudo systemctl restart marzlite
```

Back up the database before an upgrade whose notes mention a schema change:

```sh
cd /opt/marzban
sudo docker compose exec -T mysql sh -c 'MYSQL_PWD="$MYSQL_ROOT_PASSWORD" mysqldump -uroot --single-transaction --routines --triggers marzban' | (umask 077; cat > ~/marzban-$(date +%F-%H%M).sql)
```

## Replacing a running Marzban, and rolling back

`install.sh` is for fresh servers and refuses to run over an existing Marzban.

The switch and rollback scripts (`switch.py`) are maintained separately and are **not in this repository yet**. TODO: add them here with their runbook. Until then, do not switch a live server by hand, and read "Before switching" in `panel/README.md`.
