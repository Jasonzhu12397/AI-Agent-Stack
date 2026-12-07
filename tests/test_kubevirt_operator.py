from __future__ import annotations

import json
from pathlib import Path

import pytest
import yaml

from apps.target_agent.kubevirt_operator import (
    KubeVirtOperatorError,
    execute_kubevirt_operator,
)

NAMESPACE = {
    "apiVersion": "v1",
    "kind": "Namespace",
    "metadata": {"name": "kubevirt"},
}
CRD = {
    "apiVersion": "apiextensions.k8s.io/v1",
    "kind": "CustomResourceDefinition",
    "metadata": {"name": "kubevirt.kubevirt.io"},
}
OPERATOR = {
    "apiVersion": "apps/v1",
    "kind": "Deployment",
    "metadata": {"name": "virt-operator", "namespace": "kubevirt"},
    "spec": {"replicas": 2},
}
CR = {
    "apiVersion": "kubevirt.io/v1",
    "kind": "KubeVirt",
    "metadata": {"name": "kubevirt", "namespace": "kubevirt"},
    "spec": {},
}


class FakeCluster:
    def __init__(self, *, ready: bool = True, phase: str = "Deployed") -> None:
        self.ready = ready
        self.phase = phase
        self.applied: list[list[str]] = []
        self.calls: list[list[str]] = []
        self.crd_waited = False
        self.lease_lost = False

    def runner(self, arguments: list[str], **_: object) -> dict[str, object]:
        self.calls.append(list(arguments))
        if arguments[0] == "apply":
            path = Path(arguments[arguments.index("-f") + 1])
            documents = [
                item
                for item in yaml.safe_load_all(path.read_text(encoding="utf-8"))
                if isinstance(item, dict)
            ]
            self.applied.append([str(item.get("kind")) for item in documents])
            if any(item.get("kind") == "CustomResourceDefinition" for item in documents):
                self.crd_waited = True
            return {"available": True, "returncode": 0, "stdout": ""}
        if arguments[0] == "wait":
            self.crd_waited = True
            return {"available": True, "returncode": 0, "stdout": ""}
        if arguments[0] == "get" and arguments[1] == "deployment":
            ready = 2 if self.ready else 0
            return {
                "available": True,
                "returncode": 0,
                "stdout": json.dumps({"spec": {"replicas": 2}, "status": {"readyReplicas": ready}}),
            }
        if arguments[0] == "get" and arguments[1] == "kubevirt":
            return {
                "available": True,
                "returncode": 0,
                "stdout": json.dumps({"status": {"phase": self.phase}}),
            }
        return {"available": True, "returncode": 1, "stdout": ""}


def _clock() -> tuple[list[float], object, object]:
    now = [0.0]

    def monotonic() -> float:
        return now[0]

    def sleep(seconds: float) -> None:
        now[0] += seconds

    return now, monotonic, sleep


def test_disabled_kubevirt_is_a_no_op() -> None:
    cluster = FakeCluster()
    result = execute_kubevirt_operator(False, runner=cluster.runner)
    assert result["kubevirt_operator_enabled"] is False
    assert result["side_effects"] is False
    assert cluster.calls == []


def test_deploys_crds_operator_and_custom_resource_in_order() -> None:
    cluster = FakeCluster()
    result = execute_kubevirt_operator(
        True,
        runner=cluster.runner,
        manifest=[CRD, NAMESPACE, OPERATOR],
        custom_resource=[CR],
    )
    assert result["kubevirt_operator_ready"] is True
    assert result["kubevirt_phase"] == "Deployed"
    assert cluster.calls[0][0] == "apply"
    crd_index = cluster.applied.index(["CustomResourceDefinition"])
    rest_index = cluster.applied.index(["Namespace", "Deployment"])
    cr_index = cluster.applied.index(["KubeVirt"])
    assert crd_index < rest_index < cr_index
    assert cluster.crd_waited is True


def test_requires_at_least_one_crd() -> None:
    cluster = FakeCluster()
    with pytest.raises(KubeVirtOperatorError) as raised:
        execute_kubevirt_operator(
            True,
            runner=cluster.runner,
            manifest=[OPERATOR],
            custom_resource=[CR],
        )
    assert raised.value.code == "KUBEVIRT_OPERATOR_CRDS_MISSING"


def test_times_out_when_virt_operator_is_not_ready() -> None:
    cluster = FakeCluster(ready=False)
    _, monotonic, sleep = _clock()
    with pytest.raises(KubeVirtOperatorError) as raised:
        execute_kubevirt_operator(
            True,
            runner=cluster.runner,
            manifest=[CRD, OPERATOR],
            custom_resource=[CR],
            monotonic=monotonic,
            sleep=sleep,
            timeout_seconds=60,
        )
    assert raised.value.code == "KUBEVIRT_OPERATOR_READY_TIMEOUT"


def test_times_out_when_the_kubevirt_cr_is_not_deployed() -> None:
    cluster = FakeCluster(phase="Deploying")
    _, monotonic, sleep = _clock()
    with pytest.raises(KubeVirtOperatorError) as raised:
        execute_kubevirt_operator(
            True,
            runner=cluster.runner,
            manifest=[CRD, OPERATOR],
            custom_resource=[CR],
            monotonic=monotonic,
            sleep=sleep,
            timeout_seconds=60,
        )
    assert raised.value.code == "KUBEVIRT_CR_READY_TIMEOUT"


def test_stops_before_apply_when_the_lease_is_lost() -> None:
    cluster = FakeCluster()
    event = type("Lease", (), {"is_set": lambda self: True})()
    with pytest.raises(KubeVirtOperatorError) as raised:
        execute_kubevirt_operator(
            True,
            runner=cluster.runner,
            manifest=[CRD, OPERATOR],
            custom_resource=[CR],
            lease_lost_event=event,
        )
    assert raised.value.code == "KUBEVIRT_OPERATOR_LEASE_LOST"
    assert raised.value.side_effects is True
    assert cluster.calls == []


def test_vendored_release_manifest_is_complete() -> None:
    cluster = FakeCluster()
    result = execute_kubevirt_operator(True, runner=cluster.runner, environ={})
    assert result["kubevirt_operator_ready"] is True
    assert cluster.applied[0] == ["CustomResourceDefinition"]
    assert "Deployment" in cluster.applied[1]
    assert cluster.applied[-1] == ["KubeVirt"]
