set -e
id planetdesk >/dev/null 2>&1 || useradd -m -s /bin/bash planetdesk
mkdir -p /home/planetdesk/.ssh /home/planetdesk/bin
echo 'ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIINJuSVuPhqrsRj4+XMNB6ZxQ40oA6Rb2g6HXTZZOrFn planetdesk-deploy' > /home/planetdesk/.ssh/authorized_keys
chmod 700 /home/planetdesk/.ssh; chmod 600 /home/planetdesk/.ssh/authorized_keys
printf 'PD_FIREBASE_PROJECT=planetdesk-f4c2d\nPD_RELAY_STATE=/home/planetdesk/relay-state.json\n' > /home/planetdesk/relay.env
chown -R planetdesk:planetdesk /home/planetdesk
apt-get update -qq && apt-get install -y -qq build-essential pkg-config curl
cat > /etc/systemd/system/planetdesk-relay.service <<'EOF'
[Unit]
Description=PlanetDesk relay
After=network-online.target
[Service]
User=planetdesk
EnvironmentFile=/home/planetdesk/relay.env
ExecStart=/home/planetdesk/bin/planetdesk-relay
Restart=always
RestartSec=2
[Install]
WantedBy=multi-user.target
EOF
echo 'planetdesk ALL=(root) NOPASSWD: /usr/bin/systemctl restart planetdesk-relay, /usr/bin/systemctl status planetdesk-relay, /usr/bin/journalctl -u planetdesk-relay *' > /etc/sudoers.d/planetdesk
chmod 440 /etc/sudoers.d/planetdesk
systemctl daemon-reload && systemctl enable planetdesk-relay
command -v ufw >/dev/null && ufw allow 47821/tcp && ufw allow 47821/udp || true
echo PLANETDESK_SETUP_OK
