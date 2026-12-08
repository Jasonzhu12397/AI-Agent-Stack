#!/usr/bin/env bash
# Verify the completed EPH node and write a machine-readable completion record.
set -euo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/common.sh"

require_root
require_command kubectl
require_command python3
require_ubuntu

kubeadm_is_ready || fatal "EPH management API is not ready"
kubectl wait --for=condition=Ready nodes --all --timeout=120s >/dev/null

node_files_manifest=/node_files/manifest.yaml
[[ -f "$node_files_manifest" ]] || fatal "node-files manifest is missing"

python3 - <<'PY'
import hashlib
import json
import os
import subprocess
from pathlib import Path

root = Path("/node_files")
manifest = root / "manifest.yaml"


def output(arguments: list[str]) -> str:
    return subprocess.run(
        arguments, check=True, capture_output=True, text=True
    ).stdout.strip()


state = {
    "status": "ready",
    "bundle": str(root),
    "manifest_sha256": hashlib.sha256(manifest.read_bytes()).hexdigest(),
    "kubernetes": {
        "kubeadm": output(["kubeadm", "version", "-o", "short"]),
        "node": output(
            ["kubectl", "get", "nodes", "-o", "jsonpath={.items[0].metadata.name}"]
        ),
    },
}
target = Path("/var/lib/ai-agent-stack/node-files/eph-ready.json")
target.parent.mkdir(parents=True, exist_ok=True)
temporary = target.with_suffix(".tmp")
temporary.write_text(json.dumps(state, sort_keys=True) + "\n", encoding="utf-8")
os.chmod(temporary, 0o644)
os.replace(temporary, target)
print(json.dumps(state, sort_keys=True))
PY

log "EPH node-files finalize complete"
