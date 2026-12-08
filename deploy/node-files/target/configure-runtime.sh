#!/usr/bin/env bash
# Configure containerd and kubelet for a CAPI-joined Target node.
set -euo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/common.sh"

require_root
require_ubuntu
require_command systemctl
require_command python3
require_command crictl

[[ -f /etc/ai-agent-stack/target-network.json ]] || fatal "configure-network.sh must run first"
read -r interface address4 address6 < <(python3 - /etc/ai-agent-stack/target-network.json <<'PY'
import json
import sys
from pathlib import Path

document = json.loads(Path(sys.argv[1]).read_text(encoding="utf-8"))
print(document["interface"], document["ipv4"], document.get("ipv6") or "-")
PY
) || fatal "target-network.json is invalid"

[[ -d /etc/containerd ]] || fatal "containerd configuration directory is missing"
write_file /etc/crictl.yaml 0644 "runtime-endpoint: unix:///run/containerd/containerd.sock
image-endpoint: unix:///run/containerd/containerd.sock
timeout: 30"

if [[ "${TARGET_CONFIGURE_KUBELET_NODE_IP:-true}" == "true" && ! -f /etc/kubernetes/kubelet.conf ]]; then
  node_ip=$(node_ip_argument "$address4" "$([[ "$address6" == "-" ]] && echo "" || echo "$address6")")
  write_file /etc/systemd/system/kubelet.service.d/10-ai-agent-stack-node-ip.conf 0644 "[Service]
Environment=\"KUBELET_EXTRA_ARGS=--node-ip=${node_ip}\""
fi

systemctl daemon-reload
systemctl enable containerd >/dev/null
systemctl restart containerd
wait_for_command 60 crictl version >/dev/null || fatal "crictl cannot reach containerd"

if [[ -f /etc/kubernetes/kubelet.conf ]]; then
  systemctl enable kubelet >/dev/null
  systemctl restart kubelet
  log "kubelet restarted with node IP ${address4}"
else
  log "the node has not joined yet; kubelet stays stopped until CAPI bootstraps it"
fi
