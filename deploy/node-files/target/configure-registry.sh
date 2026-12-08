#!/usr/bin/env bash
# Trust the project's Pod-local registry in containerd when one is configured.
set -euo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/common.sh"

require_root
require_ubuntu
require_command python3

registry=/etc/ai-agent-stack/registry.json
if [[ ! -f "$registry" ]]; then
  log "no registry.json is present; the Target node uses its baked images only"
  exit 0
fi

read -r registry_host registry_port ca_file < <(python3 - "$registry" <<'PY'
import json
import sys
from pathlib import Path

document = json.loads(Path(sys.argv[1]).read_text(encoding="utf-8"))
host = str(document.get("address") or "").strip()
port = str(document.get("port") or "").strip()
ca_file = str(document.get("ca_file") or "").strip()
if not host or not port.isdigit():
    raise SystemExit("registry.json must define address and port")
if not ca_file:
    ca_file = str(document.get("ca") or "").strip()
print(host, port, ca_file)
PY
) || fatal "registry.json is invalid"

if [[ ! "$registry_port" =~ ^[0-9]{1,5}$ ]] || ((registry_port < 1 || registry_port > 65535)); then
  fatal "registry port is invalid"
fi
if [[ -n "$ca_file" && ! -f "$ca_file" ]]; then
  fatal "registry CA file does not exist: $ca_file"
fi

host_dir="/etc/containerd/certs.d/${registry_host}:${registry_port}"
mkdir -p "$host_dir"
if [[ -n "$ca_file" ]]; then
  write_file "${host_dir}/hosts.toml" 0644 "server = \"http://${registry_host}:${registry_port}\"
[host.\"http://${registry_host}:${registry_port}\"]
  ca = \"${ca_file}\""
else
  write_file "${host_dir}/hosts.toml" 0644 "server = \"http://${registry_host}:${registry_port}\"
[host.\"http://${registry_host}:${registry_port}\"]
  capabilities = [\"pull\", \"resolve\"]"
  log "registry CA is not configured; only pull and resolve are enabled"
fi

systemctl restart containerd
wait_for_command 60 ctr version >/dev/null || fatal "containerd did not restart"
log "containerd trusts registry ${registry_host}:${registry_port}"
