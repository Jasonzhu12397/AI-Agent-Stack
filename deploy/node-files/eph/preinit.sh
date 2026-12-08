#!/usr/bin/env bash
# Prepare an Ubuntu 24.04 EPH host: kernel modules, sysctls, swap and time sync.
set -euo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/common.sh"

require_root
require_ubuntu
require_command modprobe
require_command sysctl

swapoff -a
if grep -qE '^[^#].*\bswap\b' /etc/fstab; then
  cp -a /etc/fstab "/etc/fstab.ai-agent.$(date -u +%Y%m%dT%H%M%SZ)"
  sed -i -E '/^[^#].*\bswap\b/s/^/# disabled by ai-agent-stack: /' /etc/fstab
fi

write_file /etc/modules-load.d/99-ai-agent-stack.conf 0644 \
"overlay
br_netfilter
nf_conntrack"

for module in overlay br_netfilter nf_conntrack; do
  modprobe "$module"
done

write_file /etc/sysctl.d/99-ai-agent-stack.conf 0644 \
"net.ipv4.ip_forward = 1
net.bridge.bridge-nf-call-iptables = 1
net.bridge.bridge-nf-call-ip6tables = 1
fs.inotify.max_user_instances = 8192
fs.inotify.max_user_watches = 524288"
sysctl --system >/dev/null

if ! command -v chronyc >/dev/null 2>&1; then
  fatal "chrony is not installed in the EPH image"
fi

# ShellCheck disable=SC2016
if [[ -n "${EPH_NTP_SERVERS:-}" ]]; then
  IFS=',' read -r -a servers <<<"$EPH_NTP_SERVERS"
  {
    printf 'driftfile /var/lib/chrony/chrony.drift\n'
    printf 'makestep 1.0 3\n'
    printf 'rtcsync\n'
    for server in "${servers[@]}"; do
      server=${server//[[:space:]]/}
      [[ -n "$server" ]] || continue
      printf 'server %s iburst\n' "$server"
    done
  } > /etc/chrony/chrony.conf.generated
  mv -f /etc/chrony/chrony.conf.generated /etc/chrony/chrony.conf
fi

if ! grep -qE '^(server|pool|peer) ' /etc/chrony/chrony.conf; then
  printf '\npool ntp.ubuntu.com iburst maxsources 4\n' >> /etc/chrony/chrony.conf
fi

systemctl enable chrony >/dev/null
systemctl restart chrony
chronyc waitsync 30 0.1 >/dev/null 2>&1 || log "chrony has not reached a source yet; continuing"

log "preinit complete"
