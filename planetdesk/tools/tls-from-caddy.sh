#!/bin/bash
# Give the PlanetDesk relay a browser-trusted certificate, once, as root.
#
# The website needs wss:// on the relay port (47821) because that is the only
# TCP port the internet can reach on this VPS. The relay gets TLS when
# ~/certs/relay.crt and ~/certs/relay.key exist (see tools/vps-deploy.sh), so
# this script copies Caddy's already-issued Let's Encrypt certificate for
# 51.75.128.71.sslip.io out of Caddy's storage and keeps the copy fresh.
#
# Run it once with root:
#     ssh planetdesk@ns3131722.ip-51-75-128.eu
#     sudo bash ~/tls-from-caddy.sh
#
# It installs a daily systemd timer that re-copies the certificate after Caddy
# renews it (Let's Encrypt renews about 30 days before expiry).

set -euo pipefail

HOSTNAME_NAME="51.75.128.71.sslip.io"
CADDY_STORE="/var/lib/caddy/.local/share/caddy/certificates"
RELAY_USER="planetdesk"
RELAY_HOME="/home/$RELAY_USER"
DEST="$RELAY_HOME/certs"
RELAY_UID="$(id -u "$RELAY_USER")"

source_dir="$(find "$CADDY_STORE" -type d -name "$HOSTNAME_NAME" | head -n 1 || true)"
if [ -z "$source_dir" ]; then
  echo "error: Caddy has no certificate for $HOSTNAME_NAME in $CADDY_STORE" >&2
  echo "hint: curl -sk --resolve $HOSTNAME_NAME:443:127.0.0.1 https://$HOSTNAME_NAME/ should" >&2
  echo "      answer 401 first, which proves Caddy issued it" >&2
  exit 1
fi
echo "certificate source: $source_dir"

install -d -o "$RELAY_USER" -g "$RELAY_USER" -m 750 "$DEST"

cat > /usr/local/bin/planetdesk-tls-copy <<EOF
#!/bin/bash
# Copies Caddy's certificate for $HOSTNAME_NAME next to the relay and restarts
# the relay only when the files actually changed.
set -u
src="$source_dir"
dest="$DEST"
changed=0
for pair in "crt:$HOSTNAME_NAME.crt" "key:$HOSTNAME_NAME.key"; do
  kind="\${pair%%:*}"
  name="\${pair#*:}"
  target="\$dest/relay.\$kind"
  if ! cmp -s "\$src/\$name" "\$target" 2>/dev/null; then
    install -o $RELAY_USER -g $RELAY_USER -m 600 "\$src/\$name" "\$target"
    changed=1
  fi
done
if ! grep -q PD_RELAY_TLS_CERT "\$dest/../relay.env" 2>/dev/null; then
  printf 'PD_RELAY_TLS_CERT=%s/relay.crt\nPD_RELAY_TLS_KEY=%s/relay.key\n' "\$dest" "\$dest" >> "\$dest/../relay.env"
  chown $RELAY_USER:$RELAY_USER "\$dest/../relay.env"
  changed=1
fi
if [ "\$changed" = "1" ]; then
  echo "certificate copied, restarting planetdesk-relay"
  systemctl restart "user@$RELAY_UID.service" >/dev/null 2>&1 || true
  runuser -u $RELAY_USER -- env XDG_RUNTIME_DIR=/run/user/$RELAY_UID systemctl --user restart planetdesk-relay
else
  echo "certificate unchanged"
fi
EOF
chmod 755 /usr/local/bin/planetdesk-tls-copy

cat > /etc/systemd/system/planetdesk-tls.service <<'EOF'
[Unit]
Description=Copy the relay TLS certificate from Caddy

[Service]
Type=oneshot
ExecStart=/usr/local/bin/planetdesk-tls-copy
EOF

cat > /etc/systemd/system/planetdesk-tls.timer <<'EOF'
[Unit]
Description=Daily check for a renewed relay TLS certificate

[Timer]
OnBootSec=2min
OnUnitActiveSec=1d
Persistent=true

[Install]
WantedBy=timers.target
EOF

systemctl daemon-reload
systemctl enable --now planetdesk-tls.timer
/usr/local/bin/planetdesk-tls-copy
systemctl restart "user@$RELAY_UID.service" >/dev/null 2>&1 || true
runuser -u "$RELAY_USER" -- env XDG_RUNTIME_DIR="/run/user/$RELAY_UID" systemctl --user restart planetdesk-relay || true

echo
echo "done. The relay should now log 'main port accepts both plain relay clients and TLS websockets'"
runuser -u "$RELAY_USER" -- env XDG_RUNTIME_DIR="/run/user/$RELAY_UID" journalctl --user -u planetdesk-relay -n 12 --no-pager || true
