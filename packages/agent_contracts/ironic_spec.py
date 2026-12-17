"""Single source of truth for the Ironic workload contract.

The platform validates a deployment spec before dispatch, the orchestration
contract forwards it, and the EPH renders the ``Ironic`` custom resource from
it. Those three callers must agree on what a valid configuration is, so the
rules live here rather than in any one application.

The normaliser never fills in a missing value: every absent required key is a
distinct error code so the caller can fail closed and report the exact gap.
"""

from __future__ import annotations

import ipaddress
from typing import Any

CR_NAMESPACE = "baremetal-operator-system"
CR_NAME = "ironic"
API_VERSION = "ironic.metal3.io/v1alpha1"
CRD_NAME = "ironics.ironic.metal3.io"

_REQUIRED_IMAGES = ("ironic", "deploy_ramdisk_downloader", "keepalived")
_IMAGE_KEYS = {
    "ironic": "ironic",
    "deploy_ramdisk_downloader": "deployRamdiskDownloader",
    "keepalived": "keepalived",
    "deploy_ramdisk_branch": "deployRamdiskBranch",
}
_NETWORK_STRING_KEYS = {
    "interface": "interface",
    "ip_address": "ipAddress",
    "external_ip": "externalIP",
    "external_callback_url": "externalCallbackURL",
    "image_server_external_url": "imageServerExternalURL",
    "ip_address_manager": "ipAddressManager",
}
_NETWORK_INTEGER_KEYS = {
    "api_port": "apiPort",
    "rpc_port": "rpcPort",
    "image_server_port": "imageServerPort",
    "image_server_tls_port": "imageServerTLSPort",
}
_NETWORK_BOOLEAN_KEYS = {
    "disable_host_network": "disableHostNetwork",
    "bind_interface": "bindInterface",
}



def _dhcp_config(value: Any, ironic_version: str) -> dict[str, Any]:
    if not isinstance(value, dict):
        raise IronicSpecError("IRONIC_DHCP_CONFIG_INVALID")

    def ipv4(text: Any, code: str) -> ipaddress.IPv4Address:
        if not isinstance(text, str) or not text.strip():
            raise IronicSpecError(code)
        try:
            address = ipaddress.ip_address(text.strip())
        except ValueError as exc:
            raise IronicSpecError(code) from exc
        if not isinstance(address, ipaddress.IPv4Address):
            raise IronicSpecError(code)
        return address

    def address_range(item: Any) -> dict[str, str]:
        if not isinstance(item, dict):
            raise IronicSpecError("IRONIC_DHCP_RANGE_INVALID")
        try:
            network = ipaddress.ip_network(item.get("network_cidr"), strict=False)
        except (TypeError, ValueError) as exc:
            raise IronicSpecError("IRONIC_DHCP_RANGE_INVALID") from exc
        if not isinstance(network, ipaddress.IPv4Network):
            raise IronicSpecError("IRONIC_DHCP_RANGE_INVALID")
        start = ipv4(item.get("range_begin"), "IRONIC_DHCP_RANGE_INVALID")
        end = ipv4(item.get("range_end"), "IRONIC_DHCP_RANGE_INVALID")
        if (
            start > end
            or start not in network
            or end not in network
            or start == network.network_address
            or end == network.broadcast_address
        ):
            raise IronicSpecError("IRONIC_DHCP_RANGE_INVALID")
        result = {
            "networkCIDR": str(network),
            "rangeBegin": str(start),
            "rangeEnd": str(end),
        }
        gateway = item.get("gateway_address")
        if gateway is not None:
            gateway_ip = ipv4(gateway, "IRONIC_DHCP_GATEWAY_INVALID")
            if gateway_ip not in network or start <= gateway_ip <= end:
                raise IronicSpecError("IRONIC_DHCP_GATEWAY_INVALID")
            result["gatewayAddress"] = str(gateway_ip)
        return result

    result: dict[str, Any] = {}
    has_main = any(
        value.get(key) is not None for key in ("network_cidr", "range_begin", "range_end")
    )
    extra = value.get("extra_ranges", [])
    if not isinstance(extra, list) or len(extra) > 32:
        raise IronicSpecError("IRONIC_DHCP_RANGE_INVALID")
    if has_main:
        result.update(address_range(value))
    elif not extra:
        raise IronicSpecError("IRONIC_DHCP_RANGE_REQUIRED")
    if extra:
        major = ironic_version.split(".", 1)[0]
        if not major.isdigit() or int(major) < 37:
            raise IronicSpecError("IRONIC_DHCP_EXTRA_RANGES_VERSION_UNSUPPORTED")
        result["extraRanges"] = [address_range(item) for item in extra]
    ranges = ([result] if has_main else []) + result.get("extraRanges", [])
    for index, left in enumerate(ranges):
        left_start = int(ipaddress.ip_address(left["rangeBegin"]))
        left_end = int(ipaddress.ip_address(left["rangeEnd"]))
        for right in ranges[index + 1 :]:
            right_start = int(ipaddress.ip_address(right["rangeBegin"]))
            right_end = int(ipaddress.ip_address(right["rangeEnd"]))
            if left_start <= right_end and right_start <= left_end:
                raise IronicSpecError("IRONIC_DHCP_RANGE_OVERLAP")
    gateway = value.get("gateway_address")
    if gateway is not None:
        if not has_main:
            raise IronicSpecError("IRONIC_DHCP_GATEWAY_INVALID")
        gateway_ip = ipv4(gateway, "IRONIC_DHCP_GATEWAY_INVALID")
        if (
            gateway_ip not in ipaddress.ip_network(result["networkCIDR"])
            or int(ipaddress.ip_address(result["rangeBegin"]))
            <= int(gateway_ip)
            <= int(ipaddress.ip_address(result["rangeEnd"]))
        ):
            raise IronicSpecError("IRONIC_DHCP_GATEWAY_INVALID")
        result["gatewayAddress"] = str(gateway_ip)
    dns = value.get("dns_address")
    serve_dns = value.get("serve_dns")
    if dns is not None and serve_dns is not None:
        raise IronicSpecError("IRONIC_DHCP_DNS_CONFLICT")
    if dns is not None:
        result["dnsAddress"] = str(ipv4(dns, "IRONIC_DHCP_DNS_INVALID"))
    if serve_dns is not None:
        if not isinstance(serve_dns, bool):
            raise IronicSpecError("IRONIC_DHCP_CONFIG_INVALID")
        result["serveDNS"] = serve_dns
    for key in ("hosts", "ignore"):
        items = value.get(key)
        if items is not None:
            if not isinstance(items, list) or len(items) > 4096 or any(
                not isinstance(item, str)
                or not item.strip()
                or len(item) > 512
                or any(ord(char) < 32 or ord(char) == 127 for char in item)
                for item in items
            ):
                raise IronicSpecError("IRONIC_DHCP_CONFIG_INVALID")
            result[key] = [item.strip() for item in items]
    return result


class IronicSpecError(ValueError):
    """Raised when an Ironic configuration cannot be normalised."""

    def __init__(self, code: str) -> None:
        super().__init__(code)
        self.code = code


def _required_string(value: Any, code: str) -> str:
    if not isinstance(value, str) or not value.strip() or len(value) > 512:
        raise IronicSpecError(code)
    return value.strip()


def normalize_ironic_config(ironic: Any) -> dict[str, Any]:
    """Return the camelCase ``Ironic`` spec for a platform configuration.

    ``ironic`` must be a mapping; callers decide whether the section is
    optional before calling this.
    """

    if not isinstance(ironic, dict):
        raise IronicSpecError("IRONIC_SPEC_INVALID")

    namespace = ironic.get("namespace", CR_NAMESPACE)
    if namespace != CR_NAMESPACE:
        # The control-stack readiness probe observes this exact namespace.
        raise IronicSpecError("IRONIC_NAMESPACE_UNSUPPORTED")

    images_value = ironic.get("images")
    if not isinstance(images_value, dict):
        raise IronicSpecError("IRONIC_IMAGES_REQUIRED")
    images: dict[str, str] = {}
    for key, cr_key in _IMAGE_KEYS.items():
        if key in _REQUIRED_IMAGES:
            images[cr_key] = _required_string(
                images_value.get(key),
                "IRONIC_IMAGE_REQUIRED",
            )
        elif images_value.get(key) is not None:
            images[cr_key] = _required_string(
                images_value.get(key),
                "IRONIC_IMAGE_INVALID",
            )

    networking_value = ironic.get("networking")
    if not isinstance(networking_value, dict):
        raise IronicSpecError("IRONIC_NETWORKING_REQUIRED")
    networking: dict[str, Any] = {
        "interface": _required_string(
            networking_value.get("interface"),
            "IRONIC_INTERFACE_REQUIRED",
        ),
    }
    networking["ipAddress"] = _required_string(
        networking_value.get("ip_address"),
        "IRONIC_IP_ADDRESS_REQUIRED",
    )
    for key, cr_key in _NETWORK_STRING_KEYS.items():
        if key in networking:
            continue
        if networking_value.get(key) is not None:
            networking[cr_key] = _required_string(
                networking_value.get(key),
                "IRONIC_NETWORKING_INVALID",
            )
    for key, cr_key in _NETWORK_INTEGER_KEYS.items():
        value = networking_value.get(key)
        if value is None:
            continue
        if isinstance(value, bool) or not isinstance(value, int) or not 1 <= value <= 65535:
            raise IronicSpecError("IRONIC_NETWORKING_INVALID")
        networking[cr_key] = value
    for key, cr_key in _NETWORK_BOOLEAN_KEYS.items():
        value = networking_value.get(key)
        if value is None:
            continue
        if not isinstance(value, bool):
            raise IronicSpecError("IRONIC_NETWORKING_INVALID")
        networking[cr_key] = value
    if networking_value.get("dhcp") is not None:
        if networking.get("disableHostNetwork") is True:
            raise IronicSpecError("IRONIC_DHCP_HOST_NETWORK_REQUIRED")
        networking["dhcp"] = _dhcp_config(
            networking_value["dhcp"], str(ironic.get("version") or "")
        )
    high_availability = ironic.get("high_availability")
    if high_availability is not None:
        if not isinstance(high_availability, bool):
            raise IronicSpecError("IRONIC_HIGH_AVAILABILITY_INVALID")
        if high_availability and "dhcp" in networking:
            raise IronicSpecError("IRONIC_DHCP_HA_UNSUPPORTED")
    mac_addresses = networking_value.get("mac_addresses")
    if mac_addresses is not None:
        if (
            not isinstance(mac_addresses, list)
            or not 1 <= len(mac_addresses) <= 16
            or any(not isinstance(item, str) or not item.strip() for item in mac_addresses)
        ):
            raise IronicSpecError("IRONIC_NETWORKING_INVALID")
        networking["macAddresses"] = [item.strip() for item in mac_addresses]

    normalized = {
        "apiCredentialsName": _required_string(
            ironic.get("api_credentials_name"),
            "IRONIC_CREDENTIALS_REQUIRED",
        ),
        "version": _required_string(
            ironic.get("version"),
            "IRONIC_VERSION_REQUIRED",
        ),
        "images": images,
        "networking": networking,
    }
    if high_availability is not None:
        normalized["highAvailability"] = high_availability
    return normalized


#: How a template provenance label maps back to the networking key it filled.
_TEMPLATE_SOURCE_KEYS = {
    "interface": "interface",
    "ip_address": "ip_address",
    "ip_address_subnet": "ip_address",
}


def apply_provisioning_defaults(
    ironic: Any,
    defaults: dict[str, Any],
    sources: list[str] | tuple[str, ...] | None = None,
) -> tuple[dict[str, Any], list[str]]:
    """Fill only absent networking keys and report where the values came from.

    ``sources`` is the provenance the template reported. Passing it keeps the
    label honest (an address derived from the subnet stays
    ``ip_address_subnet``) instead of relabelling every filled key ``ip_address``.
    """

    if not isinstance(ironic, dict):
        return ironic, []
    networking = ironic.get("networking")
    if networking is None:
        networking = {}
    if not isinstance(networking, dict):
        return ironic, []
    filled = dict(networking)
    filled_keys: list[str] = []
    for key in ("interface", "ip_address"):
        if filled.get(key) not in (None, "", False):
            continue
        value = defaults.get(key)
        if value in (None, ""):
            continue
        filled[key] = value
        filled_keys.append(key)
    if not filled_keys:
        return ironic, []
    if sources is None:
        used = [key for key in filled_keys if key in ("interface", "ip_address")]
    else:
        used = [
            label
            for label in sources
            if _TEMPLATE_SOURCE_KEYS.get(label) in filled_keys
        ]
    return {**ironic, "networking": filled}, used


# Kept for callers that only need the resolved networking block.
def resolve_provisioning_networking(
    ironic: Any,
    defaults: dict[str, Any],
) -> dict[str, Any]:
    resolved, _ = apply_provisioning_defaults(ironic, defaults)
    return resolved
