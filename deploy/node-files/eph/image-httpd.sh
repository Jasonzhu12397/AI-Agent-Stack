#!/usr/bin/env bash
# Serve published EPH boot images over HTTP from the node.
set -euo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/common.sh"

require_root
require_command python3

root=${EPH_IMAGE_HTTPD_ROOT:-}
if [[ -z "$root" ]]; then
  log "EPH_IMAGE_HTTPD_ROOT is not set; image HTTP server is not configured"
  exit 0
fi

[[ "$root" = /* && -d "$root" ]] || fatal "EPH_IMAGE_HTTPD_ROOT must be an existing absolute directory"
port=${EPH_IMAGE_HTTPD_PORT:-8080}
[[ "$port" =~ ^[0-9]{1,5}$ ]] || fatal "EPH_IMAGE_HTTPD_PORT is invalid"
((port >= 1024 && port <= 65535)) || fatal "EPH_IMAGE_HTTPD_PORT must be 1024-65535"
bind=${EPH_IMAGE_HTTPD_BIND:-0.0.0.0}
valid_ipv4 "$bind" || fatal "EPH_IMAGE_HTTPD_BIND must be an IPv4 address"
probe_host=$bind
[[ "$probe_host" == "0.0.0.0" ]] && probe_host=127.0.0.1

content=$(cat <<EOF
[Unit]
Description=AI Agent Stack EPH boot image HTTP server
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
DynamicUser=yes
ExecStart=/usr/bin/python3 -m http.server --bind $bind --directory $root $port
Restart=on-failure
RestartSec=2
NoNewPrivileges=yes
ProtectSystem=strict
ProtectHome=yes
PrivateTmp=yes
ReadOnlyPaths=$root

[Install]
WantedBy=multi-user.target
EOF
)

write_file /etc/systemd/system/ai-agent-image-httpd.service 0644 "$content"
systemctl daemon-reload
systemctl enable ai-agent-image-httpd.service >/dev/null
systemctl restart ai-agent-image-httpd.service
wait_for_command 30 python3 -c "
import sys
import urllib.request
try:
    urllib.request.urlopen('http://$probe_host:$port/', timeout=3).close()
except Exception:
    sys.exit(1)
" >/dev/null || fatal "image HTTP server did not become ready"

log "boot images are served from $root on $bind:$port"
