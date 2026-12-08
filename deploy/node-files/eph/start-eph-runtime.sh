#!/usr/bin/env bash
# Publish the pinned images to the EPH registry and apply the EPH Agent.
set -euo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/common.sh"

require_root
require_command python3

registry_helper=/usr/local/lib/ai-agent-stack/local_registry.py
bootstrap_helper=/usr/local/sbin/eph-bootstrap
registry_config=${EPH_LOCAL_REGISTRY_CONFIG:-/etc/ai-agent-studio/local-registry.json}
media_root=${EPH_BOOTSTRAP_MEDIA_ROOT:-/etc/ai-agent-studio/eph-bootstrap}

[[ -f "$registry_helper" ]] || fatal "local registry helper is missing: $registry_helper"
[[ -x "$bootstrap_helper" ]] || fatal "EPH bootstrap helper is missing: $bootstrap_helper"
[[ -f "$registry_config" ]] || fatal "local registry config is missing: $registry_config"
[[ -d "$media_root" ]] || fatal "EPH bootstrap media root is missing: $media_root"

python3 "$registry_helper" --config "$registry_config"
"$bootstrap_helper" --media-root "$media_root"

log "EPH runtime and Agent are ready"
