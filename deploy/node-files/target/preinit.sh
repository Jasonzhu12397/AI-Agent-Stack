#!/usr/bin/env bash
# Prepare the Target node kernel, sysctls, swap policy and time source.
set -euo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/common.sh"

require_root
require_ubuntu
require_command systemctl
require_command modprobe

swapoff -a || true
if [[ -f /etc/fstab ]]; then
  sed -i.bak -E 's/^([^#].*[[:space:]]swap[[:space:]].*)$/# \1/' /etc/fstab
fi

for module in overlay br_netfilter nf_conntrack vfio_pci vfio_iommu_type1; do
  modprobe "$module"
done
write_file /etc/modules-load.d/ai-agent-stack.conf 0644 "overlay
br_netfilter
nf_conntrack
vfio_pci
vfio_iommu_type1"

write_file /etc/sysctl.d/90-ai-agent-stack.conf 0644 "net.bridge.bridge-nf-call-iptables = 1
net.bridge.bridge-nf-call-ip6tables = 1
net.ipv4.ip_forward = 1
net.ipv6.conf.all.forwarding = 1
fs.inotify.max_user_instances = 8192"
sysctl --system >/dev/null

if [[ -n "${TARGET_NTP_SERVERS:-}" ]]; then
  servers=""
  IFS=',' read -ra entries <<<"${TARGET_NTP_SERVERS}"
  for entry in "${entries[@]}"; do
    entry=${entry//[[:space:]]/}
    [[ -z "$entry" ]] && continue
    if [[ ! "$entry" =~ ^[A-Za-z0-9_.:-]+$ ]]; then
      fatal "TARGET_NTP_SERVERS contains an invalid host: $entry"
    fi
    servers+="server ${entry} iburst"$'\n'
  done
  [[ -n "$servers" ]] || fatal "TARGET_NTP_SERVERS is empty after parsing"
  write_file /etc/chrony/sources.d/ai-agent-stack.sources 0644 "$servers"
fi

systemctl enable chrony >/dev/null
systemctl restart chrony
wait_for_command 120 chronyc waitsync 1 0 >/dev/null || fatal "chrony did not synchronise"
log "kernel, sysctl and time source are ready"
