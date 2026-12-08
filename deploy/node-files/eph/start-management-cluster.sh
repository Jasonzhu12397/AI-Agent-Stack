#!/usr/bin/env bash
# Initialize the single-node EPH management cluster exactly once.
set -euo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/common.sh"

require_root
require_command kubeadm
require_command kubectl

if kubeadm_is_ready; then
  log "management cluster is already ready"
  exit 0
fi

if [[ -f /etc/kubernetes/admin.conf ]]; then
  fatal "an existing kubeconfig is present but the API is not ready; refusing to reinitialize"
fi

kubeadm init --config /etc/kubernetes/kubeadm.yaml --skip-phases=addon/kube-proxy

install -d -m 0755 /root/.kube
install -m 0600 /etc/kubernetes/admin.conf /root/.kube/config

export KUBECONFIG=/etc/kubernetes/admin.conf
kubectl taint nodes --all node-role.kubernetes.io/control-plane- >/dev/null 2>&1 || true

count=0
deadline=$((SECONDS + 300))
while ((SECONDS < deadline)); do
  count=$(kubectl get nodes --no-headers 2>/dev/null | wc -l)
  if ((count >= 1)); then
    break
  fi
  sleep 2
done
((count >= 1)) || fatal "no node registered with the EPH API"
kubectl wait --for=condition=Ready nodes --all --timeout=300s >/dev/null
kubectl get --raw=/readyz >/dev/null

write_file /var/lib/ai-agent-stack/eph-management-cluster.json 0644 \
"{\"status\":\"ready\",\"node\":\"${EPH_NODE_NAME:-$(hostname -s)}\"}"

log "single-node management cluster is ready"
