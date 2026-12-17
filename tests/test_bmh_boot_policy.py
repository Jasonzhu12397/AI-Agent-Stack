from __future__ import annotations

import pytest

from tools.bmh_from_inventory import InventoryError, Machine, baremetalhost_manifest


def _machine(**overrides):
    values = {
        "name": "worker-01",
        "bmc_address": "redfish+https://10.0.0.11/redfish/v1/Systems/1",
        "boot_mac": "aa:bb:cc:dd:ee:01",
        "username": "operator",
        "password": "not-a-real-secret",
    }
    values.update(overrides)
    return Machine(**values)


def test_bmh_defaults_to_pxe_and_records_boot_policy():
    machine = _machine()

    manifest = baremetalhost_manifest(machine)

    assert machine.boot_method == "pxe"
    assert manifest["spec"]["bootMACAddress"] == "aa:bb:cc:dd:ee:01"
    assert manifest["spec"]["bootMode"] == "UEFI"
    assert manifest["metadata"]["labels"]["ai-agent-stack.io/boot-method"] == "pxe"


def test_virtualmedia_driver_is_rejected_without_explicit_fallback():
    with pytest.raises(InventoryError, match="boot_method=virtualmedia_fallback"):
        _machine(
            bmc_address="redfish-virtualmedia+https://10.0.0.11/redfish/v1/Systems/1"
        )


def test_virtualmedia_requires_explicit_fallback_mode():
    machine = _machine(
        bmc_address="redfish-virtualmedia+https://10.0.0.11/redfish/v1/Systems/1",
        boot_method="virtualmedia_fallback",
    )

    assert baremetalhost_manifest(machine)["metadata"]["labels"][
        "ai-agent-stack.io/boot-method"
    ] == "virtualmedia_fallback"


def test_uefi_http_requires_matching_redfish_driver():
    machine = _machine(
        bmc_address="redfish-uefihttp+https://10.0.0.11/redfish/v1/Systems/1",
        boot_method="uefi_http",
    )

    assert machine.boot_method == "uefi_http"
    with pytest.raises(InventoryError, match="redfish-uefihttp"):
        _machine(boot_method="uefi_http")
