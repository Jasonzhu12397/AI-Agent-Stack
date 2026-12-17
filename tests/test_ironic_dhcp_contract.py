from __future__ import annotations

import pytest

from packages.agent_contracts.ironic_spec import IronicSpecError, normalize_ironic_config


def _spec():
    return {
        "api_credentials_name": "ironic-credentials",
        "version": "37.0.0",
        "images": {
            "ironic": "registry.example.test/metal3/ironic:37.0.0",
            "deploy_ramdisk_downloader": "registry.example.test/metal3/ipa-downloader:37.0.0",
            "keepalived": "registry.example.test/metal3/keepalived:37.0.0",
        },
        "networking": {
            "interface": "eno1",
            "ip_address": "10.40.0.2",
        },
    }


def test_ironic_dhcp_service_renders_operator_crd_object():
    spec = _spec()
    spec["networking"]["dhcp"] = {
        "network_cidr": "10.40.0.0/24",
        "range_begin": "10.40.0.100",
        "range_end": "10.40.0.180",
        "gateway_address": "10.40.0.1",
        "serve_dns": True,
    }

    normalized = normalize_ironic_config(spec)

    assert normalized["networking"]["ipAddress"] == "10.40.0.2"
    assert normalized["networking"]["dhcp"] == {
        "networkCIDR": "10.40.0.0/24",
        "rangeBegin": "10.40.0.100",
        "rangeEnd": "10.40.0.180",
        "gatewayAddress": "10.40.0.1",
        "serveDNS": True,
    }


@pytest.mark.parametrize(
    "dhcp",
    [
        True,
        {"network_cidr": "10.40.0.0/24", "range_begin": "10.40.1.10", "range_end": "10.40.1.20"},
        {"network_cidr": "10.40.0.0/24", "range_begin": "10.40.0.180", "range_end": "10.40.0.100"},
    ],
)
def test_ironic_dhcp_rejects_boolean_and_invalid_ranges(dhcp):
    spec = _spec()
    spec["networking"]["dhcp"] = dhcp

    with pytest.raises(IronicSpecError):
        normalize_ironic_config(spec)


def test_ironic_dhcp_is_incompatible_with_ha_and_disabled_host_network():
    spec = _spec()
    spec["networking"]["dhcp"] = {
        "network_cidr": "10.40.0.0/24",
        "range_begin": "10.40.0.100",
        "range_end": "10.40.0.180",
    }
    spec["high_availability"] = True

    with pytest.raises(IronicSpecError, match="IRONIC_DHCP_HA_UNSUPPORTED"):
        normalize_ironic_config(spec)

    spec["high_availability"] = False
    spec["networking"]["disable_host_network"] = True
    with pytest.raises(IronicSpecError, match="IRONIC_DHCP_HOST_NETWORK_REQUIRED"):
        normalize_ironic_config(spec)


def test_ironic_dhcp_server_does_not_replace_ironic_static_address():
    spec = _spec()
    spec["networking"].pop("ip_address")
    spec["networking"]["dhcp"] = {
        "network_cidr": "10.40.0.0/24",
        "range_begin": "10.40.0.100",
        "range_end": "10.40.0.180",
    }

    with pytest.raises(IronicSpecError, match="IRONIC_IP_ADDRESS_REQUIRED"):
        normalize_ironic_config(spec)


def test_ironic_dhcp_rejects_overlapping_ranges_and_gateway_inside_lease_range():
    spec = _spec()
    spec["networking"]["dhcp"] = {
        "network_cidr": "10.40.0.0/24",
        "range_begin": "10.40.0.100",
        "range_end": "10.40.0.180",
        "gateway_address": "10.40.0.120",
    }
    with pytest.raises(IronicSpecError, match="IRONIC_DHCP_GATEWAY_INVALID"):
        normalize_ironic_config(spec)

    spec["networking"]["dhcp"] = {
        "extra_ranges": [
            {
                "network_cidr": "10.41.0.0/24",
                "range_begin": "10.41.0.100",
                "range_end": "10.41.0.180",
            },
            {
                "network_cidr": "10.41.0.128/25",
                "range_begin": "10.41.0.170",
                "range_end": "10.41.0.200",
            },
        ]
    }
    with pytest.raises(IronicSpecError, match="IRONIC_DHCP_RANGE_OVERLAP"):
        normalize_ironic_config(spec)


def test_ironic_dhcp_extra_ranges_require_operator_version_37_or_newer():
    spec = _spec()
    spec["version"] = "36.2.0"
    spec["networking"]["dhcp"] = {
        "extra_ranges": [
            {
                "network_cidr": "10.41.0.0/24",
                "range_begin": "10.41.0.100",
                "range_end": "10.41.0.180",
            }
        ]
    }
    with pytest.raises(
        IronicSpecError, match="IRONIC_DHCP_EXTRA_RANGES_VERSION_UNSUPPORTED"
    ):
        normalize_ironic_config(spec)
