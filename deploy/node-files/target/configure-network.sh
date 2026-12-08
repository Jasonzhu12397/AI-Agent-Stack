#!/usr/bin/env bash
# Record the Target node management interface and advertise addresses.
#
# The cloud-init NoCloud seed and netplan own the actual interface layout. This
# stage never rewrites netplan; it validates the live default route and stores
# the addresses that kubelet and later target stages must use.
set -euo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/common.sh"

require_root
require_ubuntu
require_command ip
require_command python3

interface=${TARGET_MANAGEMENT_INTERFACE:-}
if [[ -z "$interface" ]]; then
  interface=$(detect_primary_interface)
fi
valid_interface_name "$interface" || fatal "TARGET_MANAGEMENT_INTERFACE is invalid"
ip link show dev "$interface" >/dev/null 2>&1 || fatal "management interface does not exist: $interface"

ip -4 route show default | grep -q '^default' || fatal "the Target node has no IPv4 default route"

address4=${TARGET_ADVERTISE_ADDRESS_V4:-}
if [[ -z "$address4" ]]; then
  address4=$(ip -4 -o addr show dev "$interface" scope global | awk 'NR==1 {split($4, parts, "/"); print parts[1]}')
fi
if [[ -n "$address4" ]]; then
  valid_ip "$address4" || fatal "advertise IPv4 address is invalid"
  python3 - "$address4" <<'PY'
import ipaddress
import sys

if ipaddress.ip_address(sys.argv[1]).version != 4:
    raise SystemExit(1)
PY
else
  fatal "the management interface has no global IPv4 address"
fi

address6=${TARGET_ADVERTISE_ADDRESS_V6:-}
if [[ -z "$address6" ]]; then
  address6=$(ip -6 -o addr show dev "$interface" scope global | awk 'NR==1 {split($4, parts, "/"); print parts[1]}')
fi
if [[ -n "$address6" ]]; then
  valid_ip "$address6" || fatal "advertise IPv6 address is invalid"
  python3 - "$address6" <<'PY'
import ipaddress
import sys

if ipaddress.ip_address(sys.argv[1]).version != 6:
    raise SystemExit(1)
PY
fi

mkdir -p /etc/ai-agent-stack /var/lib/ai-agent-stack/node-files
python3 - "$interface" "$address4" "$address6" <<'PY'
import json
import sys
from pathlib import Path

payload = {
    "interface": sys.argv[1],
    "ipv4": sys.argv[2],
    "ipv6": sys.argv[3] or None,
}
for destination in (
    Path("/etc/ai-agent-stack/target-network.json"),
    Path("/var/lib/ai-agent-stack/node-files/target-network.json"),
):
    destination.write_text(json.dumps(payload, indent=2, sort_keys=True) + "\n", encoding="utf-8")
PY
write_file /run/ai-agent-stack-target-network.env 0644 "TARGET_MANAGEMENT_INTERFACE=${interface}
TARGET_ADVERTISE_ADDRESS_V4=${address4}
TARGET_ADVERTISE_ADDRESS_V6=${address6}"

log "management interface ${interface} advertises ${address4}${address6:+,${address6}}"
