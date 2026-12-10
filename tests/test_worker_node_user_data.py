import json

import pytest

from apps.target_agent.user_data_binding import UserDataBindingError
from apps.target_agent.worker_provisioning import (
    WorkerProvisioningError,
    _bind_worker_node_user_data,
)

KEY = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAITestKeyForUnitTestsOnly user@test"
NAMESPACE = "metal3"
HOST = "worker-01"


class FakeRunner:
    def __init__(self) -> None:
        self.host = {
            "apiVersion": "metal3.io/v1alpha1",
            "kind": "BareMetalHost",
            "metadata": {"name": HOST, "namespace": NAMESPACE},
            "spec": {"online": True},
        }
        self.secret = None

    def __call__(self, arguments, timeout=30, lease_lost_event=None, **_kwargs):
        if arguments[:2] == ["get", "baremetalhosts.metal3.io"]:
            return {"available": True, "stdout": json.dumps(self.host)}
        if arguments[:2] == ["get", "secret"]:
            if self.secret is None:
                return {"available": False, "stderr": "NotFound"}
            return {"available": True, "stdout": json.dumps(self.secret)}
        if arguments[0] == "apply":
            from pathlib import Path
            self.secret = json.loads(Path(arguments[-1]).read_text(encoding="utf-8"))
            return {"available": True, "stdout": "applied"}
        if arguments[0] == "patch":
            return {"available": True, "stdout": "patched"}
        return {"available": False, "error": "unexpected"}


def _node_user_data(**overrides):
    data = {
        "bmh_names": [HOST],
        "host_role": "worker",
        "admin_user": "aiagent",
        "ssh_authorized_keys": [KEY],
    }
    data.update(overrides)
    return data


def test_no_node_user_data_is_a_noop():
    assert _bind_worker_node_user_data(None, NAMESPACE, FakeRunner(), None) is None


def test_node_user_data_must_be_an_object():
    with pytest.raises(WorkerProvisioningError) as raised:
        _bind_worker_node_user_data("x", NAMESPACE, FakeRunner(), None)
    assert str(raised.value) == "WORKER_PROVISIONING_NODE_USER_DATA_INVALID"


def test_node_user_data_requires_explicit_bmh_names():
    with pytest.raises(WorkerProvisioningError) as raised:
        _bind_worker_node_user_data(
            _node_user_data(bmh_names=[]), NAMESPACE, FakeRunner(), None
        )
    assert str(raised.value) == "WORKER_PROVISIONING_NODE_USER_DATA_BMH_NAMES_REQUIRED"


def test_node_user_data_binds_the_named_hosts():
    result = _bind_worker_node_user_data(
        _node_user_data(), NAMESPACE, FakeRunner(), None
    )
    assert result["bound"][0]["bmh_name"] == HOST
    assert result["side_effects"] is True


def test_binding_failures_keep_their_side_effect_flag():
    class BrokenRunner(FakeRunner):
        def __call__(self, arguments, timeout=30, lease_lost_event=None, **_kwargs):
            if arguments[0] == "apply":
                return {"available": False, "error": "denied"}
            return super().__call__(arguments, timeout, lease_lost_event, **_kwargs)

    with pytest.raises(WorkerProvisioningError) as raised:
        _bind_worker_node_user_data(
            _node_user_data(), NAMESPACE, BrokenRunner(), None
        )
    assert str(raised.value).startswith(
        "WORKER_PROVISIONING_NODE_USER_DATA_BIND_FAILED:"
    )
    assert isinstance(raised.value.__cause__, UserDataBindingError)
