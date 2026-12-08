#!/usr/bin/env bash
# Shared helpers for the Ubuntu EPH node-files bundle.
set -euo pipefail

log() {
  printf '[eph-node-files] %s\n' "$*" >&2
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
    fatal "EPH node-files require Ubuntu 24.04 LTS"
  fi
}

write_file() {
  local destination=$1
  local mode=$2
  local content=$3
  local directory temporary
  directory=$(dirname "$destination")
  mkdir -p "$directory"
  temporary=$(mktemp "${directory}/.eph-node-files.XXXXXX")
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

detect_ipv4_address() {
  local interface=$1
  local address
  address=$(ip -4 -o addr show dev "$interface" scope global 2>/dev/null | awk 'NR==1 {print $4; exit}')
  address=${address%%/*}
  printf '%s' "$address"
}

valid_ipv4() {
  [[ "$1" =~ ^([0-9]{1,3}\.){3}[0-9]{1,3}$ ]]
}

kubeadm_is_ready() {
  [[ -f /etc/kubernetes/admin.conf ]] || return 1
  KUBECONFIG=/etc/kubernetes/admin.conf kubectl get --raw=/readyz >/dev/null 2>&1
}
