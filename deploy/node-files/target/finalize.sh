#!/usr/bin/env bash
# Emit the durable Target node readiness record.
set -euo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/common.sh"

require_root
require_command python3
require_command systemctl

network=/etc/ai-agent-stack/target-network.json
[[ -f "$network" ]] || fatal "target-network.json is missing"
[[ -f /etc/kubernetes/kubelet.conf ]] || fatal "the Target node is not joined"

python3 - "$network" <<'PY'
import datetime
import json
import subprocess
import sys
from pathlib import Path

network = json.loads(Path(sys.argv[1]).read_text(encoding="utf-8"))
kubelet = subprocess.run(
    ["systemctl", "is-active", "kubelet"], check=False, capture_output=True, text=True
).stdout.strip()
containerd = subprocess.run(
    ["systemctl", "is-active", "containerd"], check=False, capture_output=True, text=True
).stdout.strip()
if kubelet != "active" or containerd != "active":
    raise SystemExit("kubelet and containerd must both be active")
document = {
    "bundle": "target-ubuntu-24.04",
    "interface": network["interface"],
    "ipv4": network["ipv4"],
    "ipv6": network.get("ipv6"),
    "kubelet": kubelet,
    "containerd": containerd,
    "joined": True,
    "finished_at": datetime.datetime.now(datetime.timezone.utc).isoformat(),
}
destination = Path("/var/lib/ai-agent-stack/node-files/target-ready.json")
destination.parent.mkdir(parents=True, exist_ok=True)
destination.write_text(json.dumps(document, indent=2, sort_keys=True) + "\n", encoding="utf-8")
destination.chmod(0o644)
PY
log "Target node readiness record written"
