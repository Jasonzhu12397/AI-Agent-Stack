#!/usr/bin/env bash
# Configure keepalived for an optional EPH management VIP.
# A single-node EPH has no VIP; the stage is a no-op unless EPH_KEEPALIVED_VIP
# and EPH_KEEPALIVED_PEERS are supplied by the deployment.
set -euo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/common.sh"

require_root

vip=${EPH_KEEPALIVED_VIP:-}
if [[ -z "$vip" ]]; then
  log "EPH_KEEPALIVED_VIP is not set; keepalived is not configured"
  exit 0
fi

valid_ipv4 "$vip" || fatal "EPH_KEEPALIVED_VIP is not an IPv4 address: $vip"
interface=${EPH_KEEPALIVED_INTERFACE:-$(detect_primary_interface)}
[[ -n "$interface" ]] || fatal "no interface available for keepalived"
peers=${EPH_KEEPALIVED_PEERS:-}
[[ -n "$peers" ]] || fatal "EPH_KEEPALIVED_PEERS is required when a VIP is configured"
command -v keepalived >/dev/null 2>&1 || fatal "keepalived is not installed in the EPH image"

state=${EPH_KEEPALIVED_STATE:-BACKUP}
case "$state" in
  MASTER|BACKUP) ;;
  *) fatal "EPH_KEEPALIVED_STATE must be MASTER or BACKUP" ;;
esac
priority=${EPH_KEEPALIVED_PRIORITY:-100}
[[ "$priority" =~ ^[0-9]{1,3}$ ]] || fatal "EPH_KEEPALIVED_PRIORITY must be 1-255"
router_id=${EPH_KEEPALIVED_ROUTER_ID:-51}
[[ "$router_id" =~ ^[0-9]{1,3}$ ]] || fatal "EPH_KEEPALIVED_ROUTER_ID must be 1-255"
password=${EPH_KEEPALIVED_PASSWORD:-}
[[ -n "$password" ]] || fatal "EPH_KEEPALIVED_PASSWORD is required when a VIP is configured"

peer_lines=""
IFS=',' read -r -a peer_list <<<"$peers"
for peer in "${peer_list[@]}"; do
  peer=${peer//[[:space:]]/}
  [[ -n "$peer" ]] || continue
  valid_ipv4 "$peer" || fatal "invalid keepalived peer: $peer"
  peer_lines+="  unicast_peer {
    $peer
  }
"
done

content=$(cat <<EOF
vrrp_instance EPH_MGMT {
  state $state
  interface $interface
  virtual_router_id $router_id
  priority $priority
  advert_int 1
  authentication {
    auth_type AH
    auth_pass $password
  }
$peer_lines
  virtual_ipaddress {
    $vip
  }
}
EOF
)

write_file /etc/keepalived/keepalived.conf 0600 "$content"
systemctl enable keepalived >/dev/null
systemctl restart keepalived
log "keepalived configured with VIP $vip on $interface"
