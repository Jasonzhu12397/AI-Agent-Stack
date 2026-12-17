from __future__ import annotations

import json
from typing import Any

import pytest
import yaml

from apps.eph_agent.pxe_chain import PxeChainError, observe_pxe_chain

NODE_ID = "11111111-1111-4111-8111-111111111111"
BASE_ENV = {
    "IRONIC_API_URL": "https://ironic.example.test",
    "IRONIC_API_TOKEN": "token",
}


class FakeResponse:
    def __init__(self, document: dict[str, Any]) -> None:
        self._body = json.dumps(document).encode()
        self.headers = {"Content-Type": "application/json"}

    def __enter__(self):
        return self

    def __exit__(self, *args):
        return False

    def read(self, size: int = -1) -> bytes:
        return self._body[:size] if size >= 0 else self._body


def opener_for(document: dict[str, Any]):
    def opener(request, context=None, timeout=None):
        assert request.full_url.endswith(f"/v1/nodes/{NODE_ID}")
        return FakeResponse(document)

    return opener


def bmh_document(
    *,
    state: str = "available",
    online: bool = True,
    mac: str = "AA:BB:CC:DD:EE:01",
    node_id: str | None = NODE_ID,
    error: str = "",
) -> dict[str, Any]:
    provisioning: dict[str, Any] = {"state": state}
    if node_id is not None:
        provisioning["ID"] = node_id
    return {
        "items": [
            {
                "metadata": {"name": "bmh-1", "namespace": "metal3"},
                "spec": {"bootMACAddress": mac, "online": online, "bootMode": "UEFI"},
                "status": {
                    "provisioning": provisioning,
                    "operationalStatus": "OK",
                    "errorMessage": error,
                    "hardware": {
                        "systemUUID": "system-1",
                        "systemSerialNumber": "serial-1",
                        "cpu": {"count": 2},
                        "ramMebibytes": 4096,
                        "nics": [{"name": "eno1"}],
                        "storage": [],
                    },
                },
            }
        ]
    }


def runner_for(document: dict[str, Any]) -> Any:
    def runner(arguments: list[str], timeout: int = 60, **kwargs):
        if arguments[1] == "ironics.ironic.metal3.io":
            return {
                "available": True,
                "returncode": 0,
                "stdout": '{"spec": {}}',
                "stderr": "",
            }
        if arguments[1] == "services":
            return {
                "available": True,
                "returncode": 0,
                "stdout": '{"items": []}',
                "stderr": "",
            }
        assert arguments[:3] == [
            "get",
            "baremetalhosts.metal3.io",
            "--namespace",
        ] or arguments[:2] == ["get", "baremetalhosts.metal3.io"]
        return {
            "available": True,
            "returncode": 0,
            "stdout": yaml.safe_dump(document),
            "stderr": "",
        }

    return runner


def node_document(
    state: str = "available",
    *,
    target: str | None = None,
    maintenance: bool = False,
    last_error: str | None = None,
) -> dict[str, Any]:
    return {
        "uuid": NODE_ID,
        "provision_state": state,
        "target_provision_state": target,
        "maintenance": maintenance,
        "last_error": last_error,
    }


def observe(
    bmh: dict[str, Any],
    node: dict[str, Any],
    *,
    env: dict[str, str] | None = None,
    payload: dict[str, Any] | None = None,
) -> dict[str, Any]:
    return observe_pxe_chain(
        payload or {"namespace": "metal3"},
        runner_for(bmh),
        environ=BASE_ENV if env is None else env,
        opener=opener_for(node),
    )


def test_available_node_is_ready_and_does_not_claim_disk_boot():
    result = observe(bmh_document(), node_document())
    assert result["chain_ready"] is True
    assert result["ready_host_count"] == 1
    assert result["hosts"][0]["phase"] == "ready"
    assert result["hosts"][0]["local_disk_boot"] == "not_verified"
    assert result["local_disk_boot_verified"] is False


def test_active_node_and_provisioned_bmh_are_reported_as_provisioned():
    result = observe(
        bmh_document(state="provisioned"),
        node_document("active"),
    )
    assert result["chain_ready"] is True
    assert result["provisioned_host_count"] == 1
    assert result["hosts"][0]["phase"] == "provisioned"


def test_transitioning_node_blocks_the_chain():
    result = observe(
        bmh_document(state="provisioning"),
        node_document("deploying", target="active"),
    )
    assert result["chain_ready"] is False
    assert result["transitioning_host_count"] == 1
    assert result["hosts"][0]["phase"] == "transitioning"


def test_ironic_error_is_reported_against_the_bmh():
    result = observe(
        bmh_document(state="provisioning"),
        node_document("deploy failed", last_error="IPA did not start"),
    )
    assert result["chain_ready"] is False
    assert result["failed_host_count"] == 1
    assert {"host": "bmh-1", "code": "IRONIC_NODE_HAS_ERROR"} in result["blockers"]


def test_missing_ironic_identity_is_a_blocker():
    result = observe(bmh_document(node_id=None), node_document())
    assert result["chain_ready"] is False
    assert result["failed_host_count"] == 1
    assert {"host": "bmh-1", "code": "PXE_CHAIN_IRONIC_NODE_ID_MISSING"} in result["blockers"]


def test_invalid_boot_mac_is_a_blocker():
    result = observe(bmh_document(mac="not-a-mac"), node_document())
    assert result["chain_ready"] is False
    assert {"host": "bmh-1", "code": "PXE_CHAIN_BOOT_MAC_INVALID"} in result["blockers"]


def test_bmh_and_ironic_disagreement_is_not_treated_as_ready():
    result = observe(
        bmh_document(state="available"),
        node_document("active"),
    )
    assert result["chain_ready"] is False
    assert result["inconsistent_host_count"] == 1
    assert {"host": "bmh-1", "code": "BMH_AND_IRONIC_DISAGREE"} in result["blockers"]


def test_ironic_auth_discovery_failure_is_explicit():
    with pytest.raises(PxeChainError) as raised:
        observe(
            bmh_document(),
            node_document(),
            env={},
        )
    assert raised.value.code == "PXE_CHAIN_IRONIC_AUTH_UNAVAILABLE"


def test_unknown_host_name_is_rejected():
    with pytest.raises(PxeChainError) as raised:
        observe(
            bmh_document(),
            node_document(),
            payload={"namespace": "metal3", "host_names": ["missing"]},
        )
    assert raised.value.code == "PXE_CHAIN_BMH_NOT_FOUND"


def test_duplicate_host_names_are_rejected():
    with pytest.raises(PxeChainError) as raised:
        observe(
            bmh_document(),
            node_document(),
            payload={"namespace": "metal3", "host_names": ["bmh-1", "bmh-1"]},
        )
    assert raised.value.code == "PXE_CHAIN_HOST_LIST_INVALID"
