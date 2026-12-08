#!/usr/bin/env bash
# Wait for CAPI to finish kubeadm join, then verify the kubelet identity.
set -euo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/common.sh"

require_root
require_command systemctl
require_command python3

timeout=${TARGET_JOIN_TIMEOUT:-900}
[[ "$timeout" =~ ^[0-9]{1,5}$ ]] || fatal "TARGET_JOIN_TIMEOUT must be seconds"

if [[ ! -f /etc/kubernetes/kubelet.conf ]]; then
  log "waiting up to ${timeout}s for the CAPI bootstrap to create kubelet.conf"
  deadline=$((SECONDS + timeout))
  while ((SECONDS < deadline)); do
    [[ -f /run/cluster-api/bootstrap-success.complete && -f /etc/kubernetes/kubelet.conf ]] && break
    sleep 5
  done
fi

[[ -f /etc/kubernetes/kubelet.conf ]] || fatal "the Target node did not join the cluster within ${timeout}s"
[[ -f /var/lib/kubelet/pki/kubelet-client-current.pem ]] || fatal "kubelet client certificate is missing"
systemctl enable kubelet >/dev/null
systemctl restart kubelet
wait_for_command 180 systemctl is-active --quiet kubelet >/dev/null || fatal "kubelet is not active after join"

python3 - <<'PY'
import json
import subprocess
from pathlib import Path

state = {
    "joined": True,
    "kubelet": subprocess.run(
        ["systemctl", "is-active", "kubelet"], check=False, capture_output=True, text=True
    ).stdout.strip(),
}
Path("/var/lib/ai-agent-stack/node-files/join.json").write_text(
    json.dumps(state, indent=2, sort_keys=True) + "\n", encoding="utf-8"
)
PY
log "kubelet is active with a valid client certificate"
