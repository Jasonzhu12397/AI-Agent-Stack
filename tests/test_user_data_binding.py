from __future__ import annotations

import base64
import json
from pathlib import Path

import pytest

from apps.target_agent.user_data_binding import (
    UserDataBindingError,
    bind_user_data,
    secret_name,
    unbind_user_data,
    verify_user_data,
)

KEY = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAITestKeyForUnitTestsOnly user@test"
NAMESPACE = "metal3"
HOST = "target-01"


class FakeRunner:
    def __init__(self) -> None:
        self.host = {
            "apiVersion": "metal3.io/v1alpha1",
            "kind": "BareMetalHost",
            "metadata": {"name": HOST, "namespace": NAMESPACE},
            "spec": {"online": True},
        }
        self.secret: dict | None = None
        self.calls: list[list[str]] = []
        self.secret_writes = 0
        self.host_patches = 0
        self.empty_list = False
        self.extra_hosts: list[dict] = []

    def __call__(self, arguments, timeout=30, lease_lost_event=None, **_kwargs):
        self.calls.append(list(arguments))
        if arguments[:1] == ["get"] and arguments[1] == "baremetalhosts.metal3.io":
            if "-l" in arguments:
                items = [] if self.empty_list else [self.host, *self.extra_hosts]
                return {"available": True, "stdout": json.dumps({"items": items})}
            return {"available": True, "stdout": json.dumps(self.host)}
        if arguments[:1] == ["get"] and arguments[1] == "secret":
            if self.secret is None:
                return {"available": False, "stderr": "Error from server (NotFound)"}
            return {"available": True, "stdout": json.dumps(self.secret)}
        if arguments[:1] == ["apply"]:
            self.secret_writes += 1
            self.secret = json.loads(Path(arguments[-1]).read_text(encoding="utf-8"))
            return {"available": True, "stdout": "secret applied"}
        if arguments[:1] == ["patch"]:
            self.host_patches += 1
            body = json.loads(arguments[arguments.index("-p") + 1])
            for key, value in body["spec"].items():
                if value is None:
                    self.host["spec"].pop(key, None)
                else:
                    self.host["spec"][key] = value
            return {"available": True, "stdout": "host patched"}
        if arguments[:1] == ["delete"]:
            self.secret = None
            return {"available": True, "stdout": "secret deleted"}
        return {"available": False, "error": "unexpected"}


def _payload(**overrides):
    payload = {
        "namespace": NAMESPACE,
        "bmh_names": [HOST],
        "user_data": {
            "host_role": "worker",
            "admin_user": "aiagent",
            "ssh_authorized_keys": [KEY],
            "ip_family": "dualstack",
            "ntp_sources": ["10.0.0.1"],
        },
    }
    payload.update(overrides)
    return payload


def test_bind_creates_secret_and_patches_the_host():
    runner = FakeRunner()
    result = bind_user_data(_payload(), runner)
    assert result["side_effects"] is True
    assert result["bound"][0]["changed"] is True
    assert runner.secret_writes == 1
    assert runner.host_patches == 1
    name = result["bound"][0]["secret_name"]
    assert name == secret_name(HOST)
    assert runner.secret["metadata"]["namespace"] == NAMESPACE
    assert base64.b64decode(runner.secret["data"]["userData"]).decode().startswith(
        "#cloud-config\n"
    )
    assert runner.host["spec"]["userData"] == {"name": name, "namespace": NAMESPACE}


def test_rebinding_the_same_document_is_a_noop():
    runner = FakeRunner()
    first = bind_user_data(_payload(), runner)
    second = bind_user_data(_payload(), runner)
    assert second["side_effects"] is False
    assert second["already_bound"] == [HOST]
    assert second["bound"][0]["changed"] is False
    assert runner.secret_writes == 1
    assert runner.host_patches == 1
    assert first["bound"][0]["sha256"] == second["bound"][0]["sha256"]


def test_changed_keys_rewrite_the_secret_without_patching_twice():
    runner = FakeRunner()
    bind_user_data(_payload(), runner)
    changed = _payload(
        user_data={
            "host_role": "worker",
            "admin_user": "aiagent",
            "ssh_authorized_keys": [KEY.replace("user@test", "second@test")],
        }
    )
    result = bind_user_data(changed, runner)
    assert result["side_effects"] is True
    assert result["bound"][0]["changed"] is True
    assert runner.secret_writes == 2
    assert runner.host_patches == 1


def test_secret_name_stays_a_dns_label_for_a_long_host():
    name = secret_name("a" * 63)
    assert len(name) <= 63
    assert name.startswith("a" * 50 + "-ud-")


def test_bad_hosts_and_missing_fields_are_refused():
    runner = FakeRunner()
    with pytest.raises(UserDataBindingError) as raised:
        bind_user_data(_payload(bmh_names=[]), runner)
    assert raised.value.code == "USER_DATA_BINDING_HOSTS_OR_CLUSTER_REQUIRED"
    with pytest.raises(UserDataBindingError) as raised:
        bind_user_data(_payload(bmh_names=["Target_01"]), runner)
    assert raised.value.code == "USER_DATA_BINDING_HOST_NAME_INVALID"
    with pytest.raises(UserDataBindingError) as raised:
        bind_user_data(_payload(user_data={"host_role": "worker"}), runner)
    assert raised.value.code == "OS_USER_DATA_SSH_KEYS_REQUIRED"

def test_verify_reports_a_missing_reference():
    runner = FakeRunner()
    result = verify_user_data(_payload(), runner)
    assert result["side_effects"] is False
    assert result["missing"] == [HOST]
    assert result["hosts"][0]["status"] == "missing"


def test_verify_matches_the_rendered_document():
    runner = FakeRunner()
    bind_user_data(_payload(), runner)
    result = verify_user_data(_payload(), runner)
    assert result["side_effects"] is False
    assert result["drifted"] == []
    assert result["hosts"][0]["status"] == "matches"
    assert result["hosts"][0]["managed"] is True
    assert result["hosts"][0]["sha256"]


def test_verify_detects_a_drifted_document():
    runner = FakeRunner()
    bind_user_data(_payload(), runner)
    result = verify_user_data(
        _payload(user_data={
            "host_role": "worker",
            "admin_user": "aiagent",
            "ssh_authorized_keys": [KEY.replace("user@test", "other@test")],
        }),
        runner,
    )
    assert result["drifted"] == [HOST]
    assert result["hosts"][0]["status"] == "drifted"

def test_unbind_removes_reference_and_managed_secret():
    runner = FakeRunner()
    bind_user_data(_payload(), runner)
    result = unbind_user_data(_payload(), runner)
    assert result["side_effects"] is True
    assert result["hosts"][0]["changed"] is True
    assert "userData" not in runner.host["spec"]
    assert runner.secret is None
    again = unbind_user_data(_payload(), runner)
    assert again["side_effects"] is False
    assert again["hosts"][0]["changed"] is False


def test_unbind_refuses_a_secret_it_does_not_manage():
    runner = FakeRunner()
    runner.host["spec"]["userData"] = {"name": "foreign", "namespace": NAMESPACE}
    runner.secret = {
        "metadata": {"name": "foreign", "namespace": NAMESPACE, "labels": {}},
        "data": {"userData": "Zm9yZWlnbg=="},
    }
    with pytest.raises(UserDataBindingError) as raised:
        unbind_user_data(_payload(), runner)
    assert raised.value.code == "USER_DATA_BINDING_SECRET_NOT_MANAGED:foreign"
    assert runner.host["spec"]["userData"] == {"name": "foreign", "namespace": NAMESPACE}

def test_bind_can_resolve_every_host_of_a_cluster():
    runner = FakeRunner()
    result = bind_user_data(
        _payload(bmh_names=None, cluster_name="target-cluster"),
        runner,
    )
    assert result["bound"][0]["bmh_name"] == HOST
    assert result["side_effects"] is True
    list_calls = [
        call for call in runner.calls
        if call[:2] == ["get", "baremetalhosts.metal3.io"] and "-l" in call
    ]
    assert list_calls
    assert "cluster.x-k8s.io/cluster-name=target-cluster" in list_calls[0]


def test_empty_cluster_selection_is_refused():
    runner = FakeRunner()
    runner.empty_list = True
    with pytest.raises(UserDataBindingError) as raised:
        bind_user_data(_payload(bmh_names=None, cluster_name="empty"), runner)
    assert raised.value.code == "USER_DATA_BINDING_NO_HOSTS_FOR_CLUSTER"


def test_cluster_binding_skips_control_plane_hosts_for_worker_role():
    runner = FakeRunner()
    runner.extra_hosts = [{
        "apiVersion": "metal3.io/v1alpha1",
        "kind": "BareMetalHost",
        "metadata": {
            "name": "cp-01",
            "namespace": NAMESPACE,
            "labels": {"cluster.x-k8s.io/control-plane": ""},
        },
        "spec": {"online": True},
    }]
    result = bind_user_data(
        _payload(bmh_names=None, cluster_name="target-cluster"),
        runner,
    )
    assert [item["bmh_name"] for item in result["bound"]] == [HOST]


def test_cluster_binding_keeps_control_plane_for_control_plane_role():
    runner = FakeRunner()
    runner.host["metadata"]["labels"] = {"cluster.x-k8s.io/control-plane": ""}
    runner.extra_hosts = [{
        "apiVersion": "metal3.io/v1alpha1",
        "kind": "BareMetalHost",
        "metadata": {"name": "worker-01", "namespace": NAMESPACE},
        "spec": {"online": True},
    }]
    result = bind_user_data(
        _payload(
            bmh_names=None,
            cluster_name="target-cluster",
            user_data={
                "host_role": "control_plane",
                "admin_user": "aiagent",
                "ssh_authorized_keys": [KEY],
            },
        ),
        runner,
    )
    assert [item["bmh_name"] for item in result["bound"]] == [HOST]
