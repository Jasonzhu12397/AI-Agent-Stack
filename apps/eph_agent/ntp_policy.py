from __future__ import annotations

import ipaddress
import re
from collections.abc import Iterable


class EPHNtpPolicyError(ValueError):
    pass


def _normalize_source(value: str) -> str:
    if not isinstance(value, str) or not value or any(char.isspace() for char in value):
        raise EPHNtpPolicyError("EPH_NTP_SOURCE_INVALID")
    try:
        address = ipaddress.ip_address(value)
    except ValueError:
        hostname = (
            r"(?=.{1,253}$)"
            r"(?:[A-Za-z0-9](?:[A-Za-z0-9-]{0,61}[A-Za-z0-9])?)"
            r"(?:\.(?:[A-Za-z0-9](?:[A-Za-z0-9-]{0,61}[A-Za-z0-9])?))*"
        )
        if not re.fullmatch(hostname, value):
            raise EPHNtpPolicyError("EPH_NTP_SOURCE_INVALID") from None
        return value.lower()
    if (
        address.is_unspecified
        or address.is_loopback
        or address.is_link_local
        or address.is_multicast
    ):
        raise EPHNtpPolicyError("EPH_NTP_SOURCE_NOT_ROUTABLE")
    return str(address)


def validate_eph_bootstrap_ntp_sources(
    configured_sources: Iterable[str],
    approved_sources: Iterable[str],
) -> tuple[str, ...]:
    configured = tuple(_normalize_source(item) for item in configured_sources)
    approved = tuple(_normalize_source(item) for item in approved_sources)
    if not configured or not approved:
        raise EPHNtpPolicyError("EPH_APPROVED_BOOTSTRAP_NTP_REQUIRED")
    if len(configured) != len(set(configured)) or len(approved) != len(set(approved)):
        raise EPHNtpPolicyError("EPH_NTP_SOURCE_DUPLICATE")
    if set(configured) != set(approved):
        raise EPHNtpPolicyError("EPH_NTP_SOURCE_NOT_APPROVED")
    return tuple(sorted(approved))


def render_eph_chrony_config(approved_sources: Iterable[str]) -> str:
    sources = validate_eph_bootstrap_ntp_sources(approved_sources, approved_sources)
    lines = [f"server {source} iburst" for source in sources]
    lines.extend((
        "makestep 1.0 3",
        "rtcsync",
        "driftfile /var/lib/chrony/drift",
        "logdir /var/log/chrony",
    ))
    return "\n".join(lines) + "\n"


def render_eph_chrony_pre_kubeadm_command(approved_sources: Iterable[str]) -> str:
    sources = validate_eph_bootstrap_ntp_sources(approved_sources, approved_sources)
    config = render_eph_chrony_config(sources)
    config_lines = "\n".join(config.rstrip("\n").splitlines())
    return f"""#!/usr/bin/env bash
set -euo pipefail

if command -v apt-get >/dev/null 2>&1; then
    export DEBIAN_FRONTEND=noninteractive
    apt-get update
    apt-get install -y chrony
    CHRONY_CONF=/etc/chrony/chrony.conf
    CHRONY_SERVICE=chrony
elif command -v zypper >/dev/null 2>&1; then
    zypper --non-interactive install chrony
    CHRONY_CONF=/etc/chrony.conf
    CHRONY_SERVICE=chronyd
elif command -v dnf >/dev/null 2>&1; then
    dnf install -y chrony
    CHRONY_CONF=/etc/chrony.conf
    CHRONY_SERVICE=chronyd
elif command -v yum >/dev/null 2>&1; then
    yum install -y chrony
    CHRONY_CONF=/etc/chrony.conf
    CHRONY_SERVICE=chronyd
else
    echo 'Unsupported package manager for chrony' >&2
    exit 1
fi

install -d -m 0755 "$(dirname "$CHRONY_CONF")"
cat > "$CHRONY_CONF" <<'EOF'
{config_lines}
EOF
systemctl enable "$CHRONY_SERVICE"
systemctl restart "$CHRONY_SERVICE"

for attempt in $(seq 1 30); do
    if chronyc tracking | grep -Eiq '^Leap status[[:space:]]*:[[:space:]]*Normal'; then
        exit 0
    fi
    sleep 2
done

echo 'EPH bootstrap chrony did not synchronize with an approved source' >&2
exit 1
"""


def _validate_allow_networks(networks: Iterable[str]) -> tuple[str, ...]:
    normalized = []
    for value in networks:
        try:
            network = ipaddress.ip_network(value, strict=False)
        except (TypeError, ValueError) as exc:
            raise EPHNtpPolicyError("EPH_NTP_ALLOW_NETWORK_INVALID") from exc
        if (
            network.is_loopback
            or network.is_link_local
            or network.is_multicast
            or network.is_unspecified
        ):
            raise EPHNtpPolicyError("EPH_NTP_ALLOW_NETWORK_NOT_ROUTABLE")
        normalized.append(str(network))
    if not normalized or len(normalized) != len(set(normalized)):
        raise EPHNtpPolicyError("EPH_NTP_ALLOW_NETWORK_REQUIRED_OR_DUPLICATE")
    return tuple(sorted(normalized))


def render_chrony_config(
    approved_sources: Iterable[str],
    allow_networks: Iterable[str] = (),
) -> str:
    """Render a chrony configuration with explicit upstream sources.

    ``allow_networks`` turns the node into a server for those worker networks;
    it is used only on the control plane, never on a worker.
    """

    sources = validate_eph_bootstrap_ntp_sources(approved_sources, approved_sources)
    networks = _validate_allow_networks(allow_networks) if allow_networks else ()
    lines = [
        f"server {source} iburst" + (" prefer" if len(sources) == 1 else "")
        for source in sources
    ]
    lines.extend((
        "makestep 1.0 3",
        "rtcsync",
        "driftfile /var/lib/chrony/drift",
        "logdir /var/log/chrony",
        "port 123",
        "cmdport 0",
    ))
    lines.extend(f"allow {network}" for network in networks)
    return "\n".join(lines) + "\n"


def render_chrony_script(
    approved_sources: Iterable[str],
    allow_networks: Iterable[str] = (),
    require_listener: bool = False,
) -> str:
    """Render a node-local chrony installer/verifier script.

    The OS image is expected to ship ``chronyd``; the script fails closed if it
    is missing instead of reaching a distro mirror during bootstrap.
    """

    sources = validate_eph_bootstrap_ntp_sources(approved_sources, approved_sources)
    config = render_chrony_config(sources, allow_networks)
    selected_conditions = " || ".join(f'$2 == "{source}"' for source in sources)
    listener_check = (
        "    if ! ss -lun | grep -Eq '[:.]123[[:space:]]'; then\n"
        "        echo 'chronyd is not listening on UDP/123' >&2\n"
        "        exit 1\n"
        "    fi\n"
        if require_listener
        else ""
    )
    return f"""#!/usr/bin/env bash
set -euo pipefail

if ! command -v chronyd >/dev/null 2>&1; then
    echo 'chronyd is not present in the node image' >&2
    exit 1
fi
if [ -f /etc/chrony/chrony.conf ]; then
    CHRONY_CONF=/etc/chrony/chrony.conf
    CHRONY_SERVICE=chrony
else
    CHRONY_CONF=/etc/chrony.conf
    CHRONY_SERVICE=chronyd
fi

install -d -m 0755 "$(dirname "$CHRONY_CONF")"
cat > "$CHRONY_CONF" <<'CHRONY_EOF'
{config.rstrip()}
CHRONY_EOF
systemctl enable "$CHRONY_SERVICE"
systemctl restart "$CHRONY_SERVICE"

for attempt in $(seq 1 30); do
    if chronyc -n sources | awk -v server_list='{",".join(sources)}' '
        $1 == "^*" {{ split(server_list, required, ","); for (i in required) if ($2 == required[i]) selected = 1 }}
        END {{ exit !selected }}
    ' && chronyc tracking | grep -Eiq '^Leap status[[:space:]]*:[[:space:]]*Normal'; then
{listener_check}        exit 0
    fi
    sleep 2
done

echo 'chronyd did not synchronize with an approved source' >&2
exit 1
"""
