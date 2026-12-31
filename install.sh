#!/usr/bin/env bash
# Install marzlite on a fresh Ubuntu 22.04 / 24.04 server.
#   sudo ./install.sh [--binary /path/to/marzlite] [--domain panel.example.com]
# Without --binary the panel is built from this checkout (needs about 4 GB of RAM plus swap).
# With --domain a Let's Encrypt certificate is issued over port 80.
set -euo pipefail

XRAY_VERSION=25.6.8
SHA_X86_64=51bcd3304fdbd64b58048b056da005fbaa6c83577fc351cae34024760e111e4b
SHA_AARCH64=ca404752f27176cdaaddf929ec65a96cf18cceba403d6d97a66cdac48ef84dfe
# Used once, to create Marzban's database schema.
SCHEMA_IMAGE=gozargah/marzban:dev@sha256:4c7a449c9cc22f7b08ecc76f21638001987ce7f4a2e3687b84d15e59eed98db5
APP=/opt/marzban
DATA=/var/lib/marzban

die() { echo "error: $*" >&2; exit 1; }
say() { echo; echo "==> $*"; }

BINARY="" DOMAIN=""
while [ $# -gt 0 ]; do
  case "$1" in
    --binary) BINARY=${2:?--binary needs a path}; shift 2 ;;
    --domain) DOMAIN=${2:?--domain needs a name}; shift 2 ;;
    -h|--help) sed -n '2,6p' "$0"; exit 0 ;;
    *) die "unknown option $1" ;;
  esac
done

HERE=$(cd "$(dirname "$0")" && pwd)
[ "$(id -u)" = 0 ] || die "run as root (sudo ./install.sh)"
. /etc/os-release
[ "${ID:-}" = ubuntu ] || die "only Ubuntu is supported"
[ -z "$BINARY" ] || [ -x "$BINARY" ] || die "$BINARY is not an executable file"
[ -z "$DOMAIN" ] || [[ $DOMAIN =~ ^[A-Za-z0-9.-]+$ ]] || die "bad domain name"
case "$(uname -m)" in
  x86_64)  XRAY_ZIP=Xray-linux-64.zip; XRAY_SHA=$SHA_X86_64 ;;
  aarch64) XRAY_ZIP=Xray-linux-arm64-v8a.zip; XRAY_SHA=$SHA_AARCH64 ;;
  *) die "unsupported CPU $(uname -m)" ;;
esac

# Never touch an existing panel. A half-finished run of this script may be repeated.
if [ -e "$APP/docker-compose.yml" ] && ! cmp -s "$APP/docker-compose.yml" "$HERE/deploy/docker-compose.yml"; then
  die "$APP already holds another installation. To replace a running Marzban see UPGRADE.md."
fi
if [ -d "$DATA/mysql" ] && [ ! -e "$APP/.env" ]; then
  die "$DATA/mysql exists without $APP/.env; refusing to guess its password"
fi
if systemctl is-active --quiet marzlite 2>/dev/null; then
  die "marzlite is already running; see UPGRADE.md"
fi

say "Installing packages"
export DEBIAN_FRONTEND=noninteractive
apt-get update -q
apt-get install -y -q ca-certificates curl unzip openssl
# Keep an existing Docker (docker-ce conflicts with Ubuntu's docker.io).
command -v docker >/dev/null || apt-get install -y -q docker.io
docker compose version >/dev/null 2>&1 || apt-get install -y -q docker-compose-v2
[ -z "$DOMAIN" ] || apt-get install -y -q certbot
systemctl enable --now docker

if [ -z "$BINARY" ]; then
  say "Building marzlite from source"
  apt-get install -y -q build-essential
  if ! command -v cargo >/dev/null; then
    [ -x "$HOME/.cargo/bin/cargo" ] || curl -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal
    export PATH="$HOME/.cargo/bin:$PATH"
  fi
  (cd "$HERE/panel" && cargo build --release --locked)
  BINARY=$HERE/panel/target/release/marzlite
fi

say "Installing Xray $XRAY_VERSION"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
curl -sSfL -o "$tmp/xray.zip" "https://github.com/XTLS/Xray-core/releases/download/v$XRAY_VERSION/$XRAY_ZIP"
echo "$XRAY_SHA  $tmp/xray.zip" | sha256sum -c - >/dev/null || die "Xray checksum mismatch"
unzip -oq "$tmp/xray.zip" -d "$tmp/xray"
install -m 755 "$tmp/xray/xray" /usr/local/bin/xray
install -d /usr/local/share/xray
install -m 644 "$tmp/xray/geoip.dat" "$tmp/xray/geosite.dat" /usr/local/share/xray/

say "Installing marzlite"
install -m 755 "$BINARY" /usr/local/bin/marzlite

say "Writing configuration"
install -d -m 755 "$APP" "$DATA" "$DATA/certs" "$DATA/templates"
if [ ! -e "$APP/.env" ]; then
  prefix=""
  [ -z "$DOMAIN" ] || prefix="https://$DOMAIN:8000"
  (umask 077
   sed -e "s/__DB_PASSWORD__/$(openssl rand -hex 24)/g" \
       -e "s/__DB_ROOT_PASSWORD__/$(openssl rand -hex 24)/g" \
       -e "s#__SUB_PREFIX__#$prefix#" "$HERE/deploy/env.template" > "$APP/.env")
fi
chmod 600 "$APP/.env"
install -m 644 "$HERE/deploy/docker-compose.yml" "$APP/docker-compose.yml"
install -m 644 "$HERE/deploy/mysql-tune.cnf" "$APP/mysql-tune.cnf"
[ -e "$DATA/xray_config.json" ] || install -m 600 "$HERE/deploy/xray_config.json" "$DATA/xray_config.json"

say "Starting MySQL"
(cd "$APP" && docker compose up -d mysql)
ready=""
for _ in $(seq 90); do
  # TCP only: the image's temporary bootstrap server does not listen on it.
  if (cd "$APP" && docker compose exec -T mysql sh -c \
      'MYSQL_PWD="$MYSQL_PASSWORD" mysql -h127.0.0.1 --protocol=tcp -u"$MYSQL_USER" -e "select 1" "$MYSQL_DATABASE"') >/dev/null 2>&1; then
    ready=1; break
  fi
  sleep 2
done
[ -n "$ready" ] || die "MySQL did not become ready; check: docker compose -f $APP/docker-compose.yml logs mysql"

say "Creating the database schema"
SQLALCHEMY_DATABASE_URL=$(sed -n 's/^SQLALCHEMY_DATABASE_URL=//p' "$APP/.env")
export SQLALCHEMY_DATABASE_URL
docker run --rm --network host -e SQLALCHEMY_DATABASE_URL "$SCHEMA_IMAGE" alembic upgrade head

if [ -n "$DOMAIN" ]; then
  say "Issuing a certificate for $DOMAIN"
  certbot certonly --standalone -d "$DOMAIN" --non-interactive --agree-tos \
    --register-unsafely-without-email --keep-until-expiring
  hook=/etc/letsencrypt/renewal-hooks/deploy/marzlite.sh
  install -d "$(dirname $hook)"
  cat > $hook <<HOOK
#!/bin/sh
# marzlite re-reads its certificate every hour, so no restart is needed.
set -eu
[ "\${RENEWED_LINEAGE:-}" = /etc/letsencrypt/live/$DOMAIN ] || exit 0
install -d $DATA/certs/$DOMAIN
install -m 644 "\$RENEWED_LINEAGE/fullchain.pem" $DATA/certs/$DOMAIN/fullchain.pem
install -m 600 "\$RENEWED_LINEAGE/privkey.pem" $DATA/certs/$DOMAIN/privkey.pem
HOOK
  chmod 755 $hook
  RENEWED_LINEAGE=/etc/letsencrypt/live/$DOMAIN $hook
  sed -i -e "s#^\#\?UVICORN_SSL_CERTFILE=.*#UVICORN_SSL_CERTFILE=$DATA/certs/$DOMAIN/fullchain.pem#" \
         -e "s#^\#\?UVICORN_SSL_KEYFILE=.*#UVICORN_SSL_KEYFILE=$DATA/certs/$DOMAIN/privkey.pem#" "$APP/.env"
fi

say "Starting marzlite"
install -m 644 "$HERE/deploy/marzlite.service" /etc/systemd/system/marzlite.service
systemctl daemon-reload
systemctl enable --now marzlite
sleep 3
systemctl is-active --quiet marzlite || die "marzlite did not start; check: journalctl -u marzlite -n 50"

say "Done. Create your first admin:"
echo "  sudo marzlite cli --env $APP/.env admin create -u admin --sudo"
if [ -n "$DOMAIN" ]; then
  echo "Then open https://$DOMAIN:8000/dashboard/"
else
  echo "No certificate yet, so the panel is only on 127.0.0.1:8000. From your computer:"
  echo "  ssh -L 8000:127.0.0.1:8000 user@server   then open http://127.0.0.1:8000/dashboard/"
fi
