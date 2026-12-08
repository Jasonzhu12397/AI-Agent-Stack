#!/usr/bin/env bash
# Configure containerd for the EPH Pod-local HTTP registry.
set -euo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/common.sh"

require_root
require_command python3
require_command systemctl

endpoint=${EPH_REGISTRY_ENDPOINT:-}
for candidate in /etc/ai-agent-stack/registry.json /etc/ai-agent-studio/local-registry.json; do
  if [[ -n "$endpoint" || ! -f "$candidate" ]]; then
    continue
  fi
  endpoint=$(python3 - "$candidate" <<'PY'
import json
import sys
from pathlib import Path
value = json.loads(Path(sys.argv[1]).read_text())
print(value.get("endpoint", ""))
PY
)
done

if [[ -z "$endpoint" ]]; then
  if [[ "${EPH_REGISTRY_OPTIONAL:-0}" == "1" ]]; then
    log "no local registry endpoint; registry configuration skipped"
    exit 0
  fi
  fatal "EPH_REGISTRY_ENDPOINT is not set and no local registry config exists"
fi

[[ "$endpoint" =~ ^[0-9]{1,3}(\.[0-9]{1,3}){3}:[0-9]{1,5}$ ]] || fatal "invalid registry endpoint: $endpoint"

config=/etc/containerd/config.toml
[[ -f "$config" ]] || fatal "containerd config not found: $config"
grep -q 'config_path = "/etc/containerd/certs.d"' "$config" ||
  fatal "containerd config does not enable /etc/containerd/certs.d"

registry_dir="/etc/containerd/certs.d/$endpoint"
mkdir -p "$registry_dir"
write_file "$registry_dir/hosts.toml" 0644 \
"server = \"http://$endpoint\"

[host.\"http://$endpoint\"]
  capabilities = [\"pull\", \"resolve\"]
  skip_verify = true"

systemctl restart containerd
wait_for_command 60 ctr --namespace k8s.io version >/dev/null || fatal "containerd did not become ready"

log "containerd accepts the EPH registry at $endpoint"
