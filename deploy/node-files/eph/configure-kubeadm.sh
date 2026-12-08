#!/usr/bin/env bash
# Render a deterministic kubeadm InitConfiguration for the single-node EPH.
set -euo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/common.sh"

require_root
require_command kubeadm

if kubeadm_is_ready; then
  log "management cluster is already ready; kubeadm configuration is not regenerated"
  exit 0
fi

network_file=/etc/ai-agent-stack/eph-network.env
if [[ -z "${EPH_ADVERTISE_ADDRESS:-}" && -f "$network_file" ]]; then
  EPH_ADVERTISE_ADDRESS=$(sed -n 's/^EPH_ADVERTISE_ADDRESS=//p' "$network_file" | head -n 1)
fi
if [[ -z "${EPH_NODE_NAME:-}" && -f "$network_file" ]]; then
  EPH_NODE_NAME=$(sed -n 's/^EPH_NODE_NAME=//p' "$network_file" | head -n 1)
fi

address=${EPH_ADVERTISE_ADDRESS:-}
valid_ipv4 "$address" || fatal "EPH_ADVERTISE_ADDRESS is missing or invalid"
node_name=${EPH_NODE_NAME:-$(hostname -s)}
kubernetes_version=${EPH_KUBERNETES_VERSION:-$(kubeadm version -o short)}
[[ "$kubernetes_version" =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]] || fatal "invalid Kubernetes version: $kubernetes_version"
pod_subnet=${EPH_POD_SUBNET:-10.244.0.0/16}
service_subnet=${EPH_SERVICE_SUBNET:-10.96.0.0/12}
cri_socket=${EPH_CRI_SOCKET:-unix:///run/containerd/containerd.sock}

content=$(cat <<EOF
apiVersion: kubeadm.k8s.io/v1beta4
kind: InitConfiguration
localAPIEndpoint:
  advertiseAddress: "$address"
  bindPort: 6443
nodeRegistration:
  name: "$node_name"
  criSocket: "$cri_socket"
  imagePullPolicy: IfNotPresent
  kubeletExtraArgs:
    node-ip: "$address"
    fail-swap-on: "false"
---
apiVersion: kubeadm.k8s.io/v1beta4
kind: ClusterConfiguration
clusterName: ai-agent-eph
kubernetesVersion: "$kubernetes_version"
networking:
  podSubnet: "$pod_subnet"
  serviceSubnet: "$service_subnet"
apiServer:
  certSANs:
    - "$address"
    - "$node_name"
    - "localhost"
    - "127.0.0.1"
controllerManager: {}
scheduler: {}
etcd:
  local:
    dataDir: /var/lib/etcd
EOF
)

write_file /etc/kubernetes/kubeadm.yaml 0600 "$content"
if kubeadm config validate --help >/dev/null 2>&1; then
  kubeadm config validate --config /etc/kubernetes/kubeadm.yaml >/dev/null
fi

log "kubeadm configuration written for $node_name ($address) at $kubernetes_version"
