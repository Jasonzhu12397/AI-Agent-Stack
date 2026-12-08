#!/usr/bin/env bash
# Shared helpers for the Ubuntu Target node-files bundle.
set -euo pipefail

log() {
  printf '[target-node-files] %s\n' "$*" >&2
}

fatal() {
  log "$*"
  exit 1
}

require_root() {
  if [[ "$(id -u)" -ne 0 ]]; then
    fatal "this stage must run as root"
  fi
}

require_command() {
  command -v "$1" >/dev/null 2>&1 || fatal "required command not found: $1"
}

require_ubuntu() {
  # shellcheck disable=SC1091
  source /etc/os-release
  if [[ "${ID:-}" != "ubuntu" || "${VERSION_ID:-}" != "24.04" ]]; then
    fatal "Target node-files require Ubuntu 24.04 LTS"
  fi
}

write_file() {
  local destination=$1
  local mode=$2
  local content=$3
  local directory temporary
  directory=$(dirname "$destination")
  mkdir -p "$directory"
  temporary=$(mktemp "${directory}/.target-node-files.XXXXXX")
  printf '%s\n' "$content" >"$temporary"
  chmod "$mode" "$temporary"
  mv -f "$temporary" "$destination"
}

wait_for_command() {
  local timeout=$1
  shift
  local deadline=$((SECONDS + timeout))
  while ((SECONDS < deadline)); do
    if "$@" >/dev/null 2>&1; then
      return 0
    fi
    sleep 2
  done
  return 1
}

detect_primary_interface() {
  local interface
  interface=$(ip -4 route show default 2>/dev/null | awk 'NR==1 {for (i=1; i<=NF; i++) if ($i=="dev") {print $(i+1); exit}}')
  if [[ -z "$interface" ]]; then
    interface=$(ip -4 -o addr show scope global 2>/dev/null | awk 'NR==1 {print $2; exit}')
  fi
  printf '%s' "$interface"
}

valid_interface_name() {
  [[ "$1" =~ ^[A-Za-z0-9_.-]{1,32}$ ]]
}

valid_ip() {
  python3 - "$1" <<'PY'
import ipaddress
import sys

try:
    ipaddress.ip_address(sys.argv[1])
except ValueError:
    raise SystemExit(1)
PY
}

node_ip_argument() {
  python3 - "$@" <<'PY'
import ipaddress
import sys

values = [item for item in sys.argv[1:] if item]
ipv4 = next((item for item in values if ipaddress.ip_address(item).version == 4), "")
ipv6 = next((item for item in values if ipaddress.ip_address(item).version == 6), "")
print(",".join(item for item in (ipv4, ipv6) if item))
PY
}
