set -e
cp ~/src/planetdesk/rust/target/release/planetdesk-relay ~/bin/planetdesk-relay.new
mv -f ~/bin/planetdesk-relay.new ~/bin/planetdesk-relay
printf 'PD_FIREBASE_PROJECT=planetdesk-f4c2d\nPD_RELAY_STATE=%s/relay-state.json\n' "$HOME" > ~/relay.env
# Browsers need TLS on the relay port. `tools/tls-from-caddy.sh` puts the
# certificate here once (it needs root); without it the relay serves plain TCP
# only and says so in the log.
if [ -f "$HOME/certs/relay.crt" ] && [ -f "$HOME/certs/relay.key" ]; then
  printf 'PD_RELAY_TLS_CERT=%s/certs/relay.crt\nPD_RELAY_TLS_KEY=%s/certs/relay.key\n' "$HOME" "$HOME" >> ~/relay.env
fi
mkdir -p ~/.config/systemd/user
cat > ~/.config/systemd/user/planetdesk-relay.service <<EOF
[Unit]
Description=PlanetDesk relay
[Service]
EnvironmentFile=$HOME/relay.env
ExecStart=$HOME/bin/planetdesk-relay
Restart=always
RestartSec=2
[Install]
WantedBy=default.target
EOF
export XDG_RUNTIME_DIR=/run/user/$(id -u)
systemctl --user daemon-reload
systemctl --user enable planetdesk-relay >/dev/null 2>&1
systemctl --user restart planetdesk-relay
sleep 2
systemctl --user is-active planetdesk-relay
journalctl --user -u planetdesk-relay -n 8 --no-pager 2>/dev/null || true
ss -ltnu | grep 47821 || true
