#!/usr/bin/env bash
# Resolve the EPH management address and persist it for kubeadm and later stages.
set -euo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/common.sh"

require_root
require_command ip
require_command hostname

interface=${EPH_MANAGEMENT_INTERFACE:-$(detect_primary_interface)}
[[ -n "$interface" ]] || fatal "no management interface with a global IPv4 address was found"

if [[ -n "${EPH_MANAGEMENT_INTERFACE:-}" ]]; then
  ip link show "$interface" >/dev/null 2>&1 || fatal "management interface does not exist: $interface"
fi

address=${EPH_ADVERTISE_ADDRESS:-$(detect_ipv4_address "$interface")}
[[ -n "$address" ]] || fatal "management interface has no global IPv4 address: $interface"
valid_ipv4 "$address" || fatal "EPH_ADVERTISE_ADDRESS is not an IPv4 address: $address"

node_name=${EPH_NODE_NAME:-$(hostname -s)}
[[ "$node_name" =~ ^[a-z0-9]([a-z0-9.-]{0,61}[a-z0-9])?$ ]] || fatal "invalid EPH node name: $node_name"

write_file /etc/ai-agent-stack/eph-network.env 0644 \
"EPH_MANAGEMENT_INTERFACE=$interface
EPH_ADVERTISE_ADDRESS=$address
EPH_NODE_NAME=$node_name"

write_file /etc/sysctl.d/99-ai-agent-stack-network.conf 0644 \
"net.ipv4.ip_forward = 1
net.ipv4.conf.all.forwarding = 1"
sysctl --system >/dev/null

# The EPH Live ISO receives its address from the NoCloud network-config. This
# stage verifies that a usable route exists rather than reimplementing DHCP.
if [[ -z "$(ip -4 route show default 2>/dev/null)" ]]; then
  log "no IPv4 default route on $interface; isolated provisioning networks are allowed"
fi

log "management address $address on $interface for node $node_name"
