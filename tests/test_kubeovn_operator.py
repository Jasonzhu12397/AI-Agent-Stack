from __future__ import annotations

import json
from pathlib import Path

import pytest
import yaml

from apps.target_agent.kubeovn_operator import (
    KubeOvnOperatorError,
    execute_kubeovn_operator,
)

CRD = {
    "apiVersion": "apiextensions.k8s.io/v1",
    "kind": "CustomResourceDefinition",
    "metadata": {"name": "vpcs.kubeovn.io"},
}
SECOND_CRD = {
    "apiVersion": "apiextensions.k8s.io/v1",
    "kind": "CustomResourceDefinition",
    "metadata": {"name": "subnets.kubeovn.io"},
}
THIRD_CRD = {
    "apiVersion": "apiextensions.k8s.io/v1",
    "kind": "CustomResourceDefinition",
    "metadata": {"name": "ips.kubeovn.io"},
}
OVN = {
    "apiVersion": "apps/v1",
    "kind": "Deployment",
    "metadata": {"name": "ovn-central", "namespace": "kube-system"},
    "spec": {
        "replicas": 1,
        "template": {
            "spec": {
                "containers": [
                    {
                        "env": [
                            {"name": "NODE_IPS", "value": "__KUBE_OVN_NODE_IPS__"}
                        ]
                    }
                ]
            }
        },
    },
}
WORKLOADS = [
    {
        "apiVersion": "apps/v1",
        "kind": "Deployment",
        "metadata": {"name": "kube-ovn-controller", "namespace": "kube-system"},
        "spec": {
            "replicas": 1,
            "template": {
                "spec": {
                    "containers": [
                        {"name": "controller", "args": ["--network-type=geneve"]}
                    ]
                }
            },
        },
    },
    {
        "apiVersion": "apps/v1",
        "kind": "DaemonSet",
        "metadata": {"name": "ovs-ovn", "namespace": "kube-system"},
        "spec": {
            "template": {
                "spec": {
                    "containers": [
                        {
                            "name": "ovs-ovn",
                            "env": [{"name": "TUNNEL_TYPE", "value": "geneve"}],
                        }
                    ]
                }
            }
        },
    },
    {
        "apiVersion": "apps/v1",
        "kind": "DaemonSet",
        "metadata": {"name": "kube-ovn-cni", "namespace": "kube-system"},
        "spec": {
            "template": {
                "spec": {
                    "containers": [{"name": "cni", "args": ["--network-type=geneve"]}]
                }
            }
        },
    },
]


class FakeCluster:
    def __init__(self, *, daemonset_ready: bool = True) -> None:
        self.daemonset_ready = daemonset_ready
        self.calls: list[list[str]] = []
        self.applied: list[list[dict]] = []
        self.waited: list[str] = []

    def runner(self, arguments: list[str], **_: object) -> dict[str, object]:
        self.calls.append(list(arguments))
        if arguments[0] == "apply":
            path = Path(arguments[arguments.index("-f") + 1])
            documents = [
                item
                for item in yaml.safe_load_all(path.read_text(encoding="utf-8"))
                if isinstance(item, dict)
            ]
            self.applied.append(documents)
            return {"available": True, "returncode": 0, "stdout": ""}
        if arguments[0] == "wait":
            self.waited.append(arguments[1])
            return {"available": True, "returncode": 0, "stdout": ""}
        if arguments[0] == "label":
            return {"available": True, "returncode": 0, "stdout": ""}
        if arguments[0] == "get" and arguments[1] == "nodes":
            return {
                "available": True,
                "returncode": 0,
                "stdout": json.dumps(
                    {
                        "items": [
                            {
                                "metadata": {
                                    "labels": {"node-role.kubernetes.io/control-plane": ""}
                                },
                                "status": {
                                    "addresses": [
                                        {"type": "InternalIP", "address": "10.0.0.10"}
                                    ]
                                },
                            },
                            {
                                "metadata": {"labels": {}},
                                "status": {
                                    "addresses": [
                                        {"type": "InternalIP", "address": "10.0.0.20"}
                                    ]
                                },
                            },
                        ]
                    }
                ),
            }
        if arguments[0] == "get" and arguments[1] == "deployment":
            return {
                "available": True,
                "returncode": 0,
                "stdout": json.dumps(
                    {"spec": {"replicas": 1}, "status": {"readyReplicas": 1}}
                ),
            }
        if arguments[0] == "get" and arguments[1] == "daemonset":
            ready = 1 if self.daemonset_ready else 0
            return {
                "available": True,
                "returncode": 0,
                "stdout": json.dumps(
                    {"status": {"desiredNumberScheduled": 1, "numberReady": ready}}
                ),
            }
        return {"available": True, "returncode": 1, "stdout": ""}


def _clock() -> tuple[object, object]:
    now = [0.0]

    def monotonic() -> float:
        return now[0]

    def sleep(seconds: float) -> None:
        now[0] += seconds

    return monotonic, sleep


def _manifest() -> list[dict]:
    return [CRD, SECOND_CRD, THIRD_CRD, OVN, *WORKLOADS]


def test_disabled_kubeovn_is_a_no_op() -> None:
    cluster = FakeCluster()
    result = execute_kubeovn_operator(False, runner=cluster.runner)
    assert result["kubeovn_operator_enabled"] is False
    assert result["side_effects"] is False
    assert cluster.calls == []


def test_deploys_crds_labels_nodes_and_renders_node_ips() -> None:
    cluster = FakeCluster()
    result = execute_kubeovn_operator(True, runner=cluster.runner, manifest=_manifest())
    assert result["kubeovn_operator_ready"] is True
    assert result["kubeovn_node_ips"] == "10.0.0.10"
    assert cluster.applied[0][0]["kind"] == "CustomResourceDefinition"
    assert cluster.waited == [
        "crd/vpcs.kubeovn.io",
        "crd/subnets.kubeovn.io",
        "crd/ips.kubeovn.io",
    ]
    assert any(call[0] == "label" for call in cluster.calls)
    rendered = cluster.applied[-1]
    ovn = next(doc for doc in rendered if doc.get("metadata", {}).get("name") == "ovn-central")
    env = ovn["spec"]["template"]["spec"]["containers"][0]["env"]
    assert env[0]["value"] == "10.0.0.10"


def test_explicit_node_ips_skip_cluster_discovery() -> None:
    cluster = FakeCluster()
    result = execute_kubeovn_operator(
        {"enabled": True, "node_ips": ["10.1.0.1", "10.1.0.2"]},
        runner=cluster.runner,
        manifest=_manifest(),
    )
    assert result["kubeovn_node_ips"] == "10.1.0.1,10.1.0.2"
    assert not any(call[:2] == ["get", "nodes"] for call in cluster.calls)


def test_requires_at_least_one_crd() -> None:
    cluster = FakeCluster()
    with pytest.raises(KubeOvnOperatorError) as raised:
        execute_kubeovn_operator(True, runner=cluster.runner, manifest=[OVN])
    assert raised.value.code == "KUBE_OVN_CRDS_MISSING"


def test_times_out_when_a_cni_daemonset_is_not_ready() -> None:
    cluster = FakeCluster(daemonset_ready=False)
    monotonic, sleep = _clock()
    with pytest.raises(KubeOvnOperatorError) as raised:
        execute_kubeovn_operator(
            True,
            runner=cluster.runner,
            manifest=_manifest(),
            monotonic=monotonic,
            sleep=sleep,
            timeout_seconds=60,
        )
    assert raised.value.code == "KUBE_OVN_DAEMONSET_READY_TIMEOUT"


def test_stops_before_apply_when_the_lease_is_lost() -> None:
    cluster = FakeCluster()
    event = type("Lease", (), {"is_set": lambda self: True})()
    with pytest.raises(KubeOvnOperatorError) as raised:
        execute_kubeovn_operator(
            True,
            runner=cluster.runner,
            manifest=_manifest(),
            lease_lost_event=event,
        )
    assert raised.value.code == "KUBE_OVN_LEASE_LOST"
    assert raised.value.side_effects is True
    assert cluster.calls == []


def test_vendored_manifest_contains_the_required_workloads() -> None:
    cluster = FakeCluster()
    result = execute_kubeovn_operator(True, runner=cluster.runner, environ={})
    assert result["kubeovn_operator_ready"] is True
    docs = cluster.applied[0] + cluster.applied[1]
    kinds = {(doc.get("kind"), doc.get("metadata", {}).get("name")) for doc in docs}
    assert ("CustomResourceDefinition", "vpcs.kubeovn.io") in kinds
    assert ("Deployment", "ovn-central") in kinds
    assert ("Deployment", "kube-ovn-controller") in kinds
    assert ("DaemonSet", "ovs-ovn") in kinds
    assert ("DaemonSet", "kube-ovn-cni") in kinds


def test_vxlan_is_selected_consistently_across_the_data_plane() -> None:
    cluster = FakeCluster()
    result = execute_kubeovn_operator(
        {"enabled": True, "tunnel_type": "vxlan"},
        runner=cluster.runner,
        environ={},
    )
    assert result["kubeovn_tunnel_type"] == "vxlan"
    docs = cluster.applied[0] + cluster.applied[1]
    ovs = next(
        doc for doc in docs if doc.get("metadata", {}).get("name") == "ovs-ovn"
    )
    env = ovs["spec"]["template"]["spec"]["containers"][0]["env"]
    assert next(item for item in env if item["name"] == "TUNNEL_TYPE")["value"] == "vxlan"
    for name, kind in (
        ("kube-ovn-controller", "Deployment"),
        ("kube-ovn-cni", "DaemonSet"),
    ):
        document = next(
            doc
            for doc in docs
            if doc.get("kind") == kind
            and doc.get("metadata", {}).get("name") == name
        )
        containers = document["spec"]["template"]["spec"]["containers"]
        args = [
            arg
            for container in containers
            for arg in container.get("args", [])
            if isinstance(arg, str) and arg.startswith("--network-type=")
        ]
        assert args and all(arg == "--network-type=vxlan" for arg in args)


def test_vendored_manifest_defaults_to_vxlan() -> None:
    path = (
        Path(__file__).resolve().parent.parent
        / "deploy"
        / "offline"
        / "addons"
        / "kube-ovn"
        / "install.yaml"
    )
    documents = [
        item
        for item in yaml.safe_load_all(path.read_text(encoding="utf-8"))
        if isinstance(item, dict)
    ]
    ovs = next(item for item in documents if item.get("metadata", {}).get("name") == "ovs-ovn")
    env = ovs["spec"]["template"]["spec"]["containers"][0]["env"]
    assert next(item for item in env if item["name"] == "TUNNEL_TYPE")["value"] == "vxlan"
    controller = next(
        item for item in documents if item.get("metadata", {}).get("name") == "kube-ovn-controller"
    )
    args = controller["spec"]["template"]["spec"]["containers"][0]["args"]
    assert "--network-type=vxlan" in args


def test_geneve_can_still_be_selected_explicitly() -> None:
    cluster = FakeCluster()
    result = execute_kubeovn_operator(
        {"enabled": True, "tunnel_type": "geneve"},
        runner=cluster.runner,
        manifest=_manifest(),
    )
    assert result["kubeovn_tunnel_type"] == "geneve"
    docs = cluster.applied[0] + cluster.applied[1]
    ovs = next(doc for doc in docs if doc.get("metadata", {}).get("name") == "ovs-ovn")
    env = ovs["spec"]["template"]["spec"]["containers"][0]["env"]
    assert next(item for item in env if item["name"] == "TUNNEL_TYPE")["value"] == "geneve"


def test_tunnel_type_defaults_to_vxlan_and_rejects_unknown_values() -> None:
    cluster = FakeCluster()
    result = execute_kubeovn_operator(True, runner=cluster.runner, environ={})
    assert result["kubeovn_tunnel_type"] == "vxlan"
    with pytest.raises(KubeOvnOperatorError) as raised:
        execute_kubeovn_operator(
            {"enabled": True, "tunnel_type": "stt"},
            runner=cluster.runner,
            environ={},
        )
    assert raised.value.code == "KUBE_OVN_TUNNEL_TYPE_INVALID"
