from __future__ import annotations

import ipaddress
import re
import socket
import time
from collections.abc import Iterable


class NtpPolicyError(ValueError):
    pass


def validate_ironic_internal_ntp_ip(value: str) -> str:
    try:
        address = ipaddress.ip_address(value)
    except ValueError as exc:
        raise NtpPolicyError("IRONIC_INTERNAL_NTP_IP_INVALID") from exc
    if (
        address.is_unspecified
        or address.is_loopback
        or address.is_link_local
        or address.is_multicast
    ):
        raise NtpPolicyError("IRONIC_INTERNAL_NTP_IP_NOT_ROUTABLE")
    return str(address)


def normalize_ironic_ntp_sources(value: str | Iterable[str]) -> tuple[str, ...]:
    if isinstance(value, str):
        candidates = [item.strip() for item in value.split(",") if item.strip()]
    else:
        candidates = list(value)
    if not candidates:
        raise NtpPolicyError("IRONIC_INTERNAL_NTP_IPS_REQUIRED")
    try:
        normalized = tuple(
            validate_ironic_internal_ntp_ip(str(source)) for source in candidates
        )
    except NtpPolicyError as exc:
        raise NtpPolicyError("IRONIC_INTERNAL_NTP_IP_INVALID") from exc
    if len(normalized) != len(set(normalized)):
        raise NtpPolicyError("IRONIC_INTERNAL_NTP_IP_DUPLICATE")
    return normalized


def validate_worker_ntp_sources(
    ironic_internal_ips: str | Iterable[str],
    configured_sources: Iterable[str],
) -> tuple[str, ...]:
    expected = normalize_ironic_ntp_sources(ironic_internal_ips)
    try:
        normalized = normalize_ironic_ntp_sources(configured_sources)
    except NtpPolicyError as exc:
        raise NtpPolicyError("WORKER_NTP_SOURCE_INVALID") from exc
    if normalized != expected:
        raise NtpPolicyError("WORKER_NTP_SOURCE_MUST_BE_IRONIC_INTERNAL_IPS")
    return normalized


def render_worker_chrony_config(
    ironic_internal_ips: str | Iterable[str],
) -> str:
    endpoints = normalize_ironic_ntp_sources(ironic_internal_ips)
    lines = [
        f"server {endpoint} iburst" + (" prefer" if len(endpoints) == 1 else "")
        for endpoint in endpoints
    ]
    lines.extend((
        "makestep 1.0 3",
        "rtcsync",
        "driftfile /var/lib/chrony/drift",
        "logdir /var/log/chrony",
        "",
    ))
    return "\n".join(lines)


def render_worker_chrony_pre_kubeadm_command(
    ironic_internal_ips: str | Iterable[str],
) -> str:
    endpoints = normalize_ironic_ntp_sources(ironic_internal_ips)
    comma_list = ",".join(endpoints)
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
{render_worker_chrony_config(endpoints).rstrip()}
CHRONY_EOF

systemctl enable "$CHRONY_SERVICE"
systemctl restart "$CHRONY_SERVICE"

for attempt in $(seq 1 30); do
    if chronyc -n sources | awk -v server_list='{comma_list}' '
        $1 == "^*" {{
            split(server_list, required, ",")
            for (i in required) if ($2 == required[i]) selected = 1
        }}
        END {{ exit !selected }}
    ' && chronyc tracking | grep -Eiq '^Leap status[[:space:]]*:[[:space:]]*Normal'; then
        exit 0
    fi
    sleep 2
done

echo 'Chrony did not synchronize with the required Ironic internal NTP endpoint' >&2
exit 1
"""


def _validate_ntp_source(value: str) -> str:
    if not isinstance(value, str) or not value or any(char.isspace() for char in value):
        raise NtpPolicyError("CONTROL_PLANE_EXTERNAL_NTP_SOURCE_INVALID")
    try:
        return str(ipaddress.ip_address(value))
    except ValueError:
        hostname_pattern = (
            r"(?=.{1,253}$)"
            r"(?:[A-Za-z0-9](?:[A-Za-z0-9-]{0,61}[A-Za-z0-9])?)"
            r"(?:\.(?:[A-Za-z0-9](?:[A-Za-z0-9-]{0,61}[A-Za-z0-9])?))*"
        )
        if not re.fullmatch(hostname_pattern, value):
            raise NtpPolicyError("CONTROL_PLANE_EXTERNAL_NTP_SOURCE_INVALID") from None
        return value.lower()


def validate_control_plane_ntp_profile(
    configured_external_sources: Iterable[str],
    approved_external_sources: Iterable[str],
    worker_networks: Iterable[str],
) -> tuple[tuple[str, ...], tuple[str, ...]]:
    configured = tuple(_validate_ntp_source(source) for source in configured_external_sources)
    approved = tuple(_validate_ntp_source(source) for source in approved_external_sources)
    if not configured or not approved:
        raise NtpPolicyError("CONTROL_PLANE_APPROVED_EXTERNAL_NTP_REQUIRED")
    if len(configured) != len(set(configured)) or len(approved) != len(set(approved)):
        raise NtpPolicyError("CONTROL_PLANE_EXTERNAL_NTP_DUPLICATE")
    if set(configured) != set(approved):
        raise NtpPolicyError("CONTROL_PLANE_EXTERNAL_NTP_NOT_APPROVED")
    networks = []
    for value in worker_networks:
        try:
            network = ipaddress.ip_network(value, strict=False)
        except (TypeError, ValueError) as exc:
            raise NtpPolicyError("CONTROL_PLANE_WORKER_NETWORK_INVALID") from exc
        if (
            network.is_loopback
            or network.is_link_local
            or network.is_multicast
            or network.is_unspecified
        ):
            raise NtpPolicyError("CONTROL_PLANE_WORKER_NETWORK_NOT_ROUTABLE")
        networks.append(str(network))
    if not networks or len(networks) != len(set(networks)):
        raise NtpPolicyError("CONTROL_PLANE_WORKER_NETWORK_REQUIRED_OR_DUPLICATE")
    return tuple(sorted(approved)), tuple(sorted(networks))


def render_control_plane_chrony_config(
    approved_external_sources: Iterable[str],
    worker_networks: Iterable[str],
) -> str:
    sources, networks = validate_control_plane_ntp_profile(
        approved_external_sources,
        approved_external_sources,
        worker_networks,
    )
    lines = [f"server {source} iburst" for source in sources]
    lines.extend((
        "makestep 1.0 3",
        "rtcsync",
        "driftfile /var/lib/chrony/drift",
        "port 123",
        "cmdport 0",
    ))
    lines.extend(f"allow {network}" for network in networks)
    return "\n".join(lines) + "\n"


def render_control_plane_chrony_pre_kubeadm_command(
    approved_external_sources: Iterable[str],
    worker_networks: Iterable[str],
) -> str:
    config = render_control_plane_chrony_config(
        approved_external_sources,
        worker_networks,
    )
    return f"""#!/usr/bin/env bash
set -euo pipefail

if ! command -v chronyd >/dev/null 2>&1; then
    echo 'chronyd is not present in the node image' >&2
    exit 1
fi
if ! command -v ss >/dev/null 2>&1; then
    echo 'ss is not present in the node image' >&2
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
{config}CHRONY_EOF

systemctl enable "$CHRONY_SERVICE"
systemctl restart "$CHRONY_SERVICE"

for attempt in $(seq 1 30); do
    if chronyc -n sources | awk '$1 == "^*" {{ selected = 1 }} END {{ exit !selected }}' \
        && chronyc tracking | grep -Eiq '^Leap status[[:space:]]*:[[:space:]]*Normal' \
        && ss -lun | grep -Eq '[:.]123[[:space:]]'; then
        exit 0
    fi
    sleep 2
done

echo 'Target Control Plane chronyd is not synchronized or not listening on UDP/123' >&2
exit 1
"""


def probe_ironic_internal_ntp_endpoint(
    ironic_internal_ip: str,
    timeout_seconds: float = 3.0,
) -> dict[str, object]:
    endpoint = validate_ironic_internal_ntp_ip(ironic_internal_ip)
    if not 0.1 <= timeout_seconds <= 10:
        raise NtpPolicyError("IRONIC_INTERNAL_NTP_PROBE_TIMEOUT_INVALID")
    address = ipaddress.ip_address(endpoint)
    family = socket.AF_INET6 if address.version == 6 else socket.AF_INET
    destination = (endpoint, 123, 0, 0) if address.version == 6 else (endpoint, 123)
    request = bytearray(48)
    request[0] = (0 << 6) | (4 << 3) | 3
    started = time.monotonic()
    try:
        with socket.socket(family, socket.SOCK_DGRAM) as client:
            client.settimeout(timeout_seconds)
            client.sendto(request, destination)
            response, peer = client.recvfrom(512)
    except OSError as exc:
        raise NtpPolicyError("IRONIC_INTERNAL_NTP_UNREACHABLE") from exc
    if (
        not isinstance(peer, tuple)
        or len(peer) < 2
        or not isinstance(peer[0], str)
        or not isinstance(peer[1], int)
    ):
        raise NtpPolicyError("IRONIC_INTERNAL_NTP_PEER_INVALID")
    try:
        peer_address = ipaddress.ip_address(peer[0])
    except ValueError as exc:
        raise NtpPolicyError("IRONIC_INTERNAL_NTP_PEER_INVALID") from exc
    if peer_address != address or peer[1] != 123:
        raise NtpPolicyError("IRONIC_INTERNAL_NTP_PEER_MISMATCH")
    elapsed_ms = (time.monotonic() - started) * 1000
    if len(response) < 48:
        raise NtpPolicyError("IRONIC_INTERNAL_NTP_RESPONSE_INVALID")
    leap = (response[0] >> 6) & 0b11
    version = (response[0] >> 3) & 0b111
    mode = response[0] & 0b111
    stratum = response[1]
    if mode != 4 or version not in (3, 4):
        raise NtpPolicyError("IRONIC_INTERNAL_NTP_RESPONSE_MODE_INVALID")
    if leap == 3 or not 1 <= stratum <= 15:
        raise NtpPolicyError("IRONIC_INTERNAL_NTP_SERVER_UNSYNCHRONIZED")
    return {
        "reachable": True,
        "endpoint": endpoint,
        "port": 123,
        "version": version,
        "stratum": stratum,
        "leap_indicator": leap,
        "round_trip_ms": round(elapsed_ms, 3),
    }
