import json
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from apps.target_agent.cluster_scale import (  # noqa: E402
    ClusterScaleExecutionError,
    execute_cluster_scale,
)


def _result(document):
    return {"available": True, "stdout": json.dumps(document), "returncode": 0}


class FakeCluster:
    def __init__(self, *, fail_drain=None):
        self.calls = []
        self.replicas = 3
        self.generation = 1
        self.fail_drain = fail_drain
        self.control_plane = False
        self.cordoned = []

    def machine_deployment(self):
        return {
            "metadata": {
                "name": "md-0",
                "generation": self.generation,
                "labels": {
                    "ai-agent-stack.io/managed-by": "target-agent",
                    "ai-agent-stack.io/deployment-id": "dep-1",
                    "cluster.x-k8s.io/cluster-name": "prod-a",
                },
                "annotations": {"ai-agent-stack.io/target-cluster-uid": "uid-1"},
            },
            "spec": {"replicas": self.replicas},
            "status": {
                "replicas": self.replicas,
                "observedGeneration": self.generation,
                "readyReplicas": self.replicas,
            },
        }

    def __call__(self, arguments, **_kwargs):
        self.calls.append(list(arguments))
        verb = arguments[0] if arguments else ""
        if verb == "get" and arguments[1].startswith("clusters."):
            return _result({"metadata": {"uid": "uid-1"}})
        if verb == "get" and arguments[1] == "machinedeployments":
            return _result(self.machine_deployment())
        if verb == "get" and arguments[1] == "machines":
            return _result(
                {
                    "items": [
                        {
                            "metadata": {"name": f"md-0-{node}"},
                            "status": {"nodeRef": {"name": node}},
                        }
                        for node in ("node-a", "node-b", "node-c")
                    ]
                }
            )
        if verb == "get" and arguments[1] == "node":
            labels = {
                "node-role.kubernetes.io/control-plane"
                if self.control_plane
                else "node-role.kubernetes.io/worker": ""
            }
            return _result({"metadata": {"name": arguments[2], "labels": labels}})
        if verb == "drain":
            if self.fail_drain == arguments[1]:
                raise_cls = ClusterScaleExecutionError(
                    "CLUSTER_SCALE_DRAIN_FAILED", "drain failed"
                )
                raise_cls.returncode = 1
                raise raise_cls
            self.cordoned.append(arguments[1])
            return {"available": True, "stdout": f"node/{arguments[1]} cordoned\n", "returncode": 0}
        if verb == "uncordon":
            self.cordoned.remove(arguments[1])
            return {"available": True, "stdout": "", "returncode": 0}
        if verb == "patch":
            self.replicas = 2
            self.generation += 1
            return {"available": True, "stdout": "machinedeployment patched", "returncode": 0}
        raise AssertionError(f"unexpected command {arguments}")


def _payload():
    return {
        "target_cluster_name": "prod-a",
        "machine_deployment": "md-0",
        "target_namespace": "default",
        "desired_workers": 2,
        "execution_mode": "execute",
        "reason": "test scale-down",
    }


def test_scale_down_drains_workers_before_patching_replicas():
    runner = FakeCluster()
    result = execute_cluster_scale(_payload(), runner)
    verbs = [call[0] for call in runner.calls]
    assert verbs.index("drain") < verbs.index("patch")
    assert result["drained_nodes"] == ["node-a"]
    assert result["previous_workers"] == 3
    assert result["controller_replicas"] == 2
    assert result["scale_performed"] is True
    assert result["side_effects"] is True


def test_a_failed_drain_uncordones_earlier_nodes_and_never_patches():
    runner = FakeCluster(fail_drain="node-b")
    payload = _payload() | {"desired_workers": 1}
    try:
        execute_cluster_scale(payload, runner)
    except ClusterScaleExecutionError as error:
        assert error.code == "CLUSTER_SCALE_DRAIN_FAILED"
    else:
        raise AssertionError("scale-down must fail when drain fails")
    assert "patch" not in [call[0] for call in runner.calls]
    assert runner.cordoned == []


def test_scale_down_refuses_control_plane_nodes():
    runner = FakeCluster()
    runner.control_plane = True
    try:
        execute_cluster_scale(_payload(), runner)
    except ClusterScaleExecutionError as error:
        assert error.code == "CLUSTER_SCALE_DRAIN_CONTROL_PLANE_REFUSED"
    else:
        raise AssertionError("scale-down must refuse control-plane nodes")


def test_simulation_reports_that_drain_is_required():
    runner = FakeCluster()
    payload = _payload() | {"execution_mode": "simulation"}
    result = execute_cluster_scale(payload, runner)
    assert result["drain_required"] is True
    assert result["scale_simulated"] is True
    assert "drain" not in [call[0] for call in runner.calls]
