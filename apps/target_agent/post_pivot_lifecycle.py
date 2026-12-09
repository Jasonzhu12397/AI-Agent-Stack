"""Complete the post-pivot target cluster lifecycle.

After ``clusterctl move`` the target owns the CAPI Cluster and its
BareMetalHosts, but the ephemeral hosts can still be paused and worker pools
can still be at their bootstrap replica count. These actions unpause the
cluster's hosts, wait for Metal3 to settle them, and restore each requested
MachineDeployment pool. Every mutation is scoped by namespace and the CAPI
cluster-name label, and reads the object before writing it.
"""

from __future__ import annotations

import json
import time
from collections.abc import Callable
from typing import Any

CLUSTER_NAME_LABEL = "cluster.x-k8s.io/cluster-name"
PAUSE_ANNOTATION = "baremetalhost.metal3.io/paused"
READY_STATES = frozenset(
    {
        "inspecting",
        "preparing",
        "ready",
        "provisioned",
        "provisioning",
        "available",
        "match profile",
        "registering",
        "deprovisioning",
        "unmanaged",
        "deleting",
    }
)
MAX_POOLS = 64
MAX_REPLICAS = 2500
WAIT_ATTEMPTS = 120
WAIT_INTERVAL_SECONDS = 5


class ClusterLifecycleError(ValueError):
    def __init__(self, code: str, side_effects: bool = False) -> None:
        super().__init__(code)
        self.code = code
        self.side_effects = side_effects


def _name(value: Any, field: str) -> str:
    if (
        not isinstance(value, str)
        or not value
        or len(value) > 63
        or not value[0].isalnum()
        or any(character not in "abcdefghijklmnopqrstuvwxyz0123456789-" for character in value)
    ):
        raise ClusterLifecycleError(f"CLUSTER_LIFECYCLE_{field}_INVALID")
    return value


def _run(
    runner: Callable[..., dict[str, Any]],
    arguments: list[str],
    lease_lost_event: Any,
    *,
    timeout: int = 60,
) -> dict[str, Any]:
    if lease_lost_event is not None and lease_lost_event.is_set():
        raise ClusterLifecycleError("CLUSTER_LIFECYCLE_COMMAND_LEASE_LOST")
    result = runner(arguments, timeout=timeout, max_output_bytes=8 * 1024 * 1024)
    if result.get("available") is True:
        return result
    if result.get("error") == "COMMAND_LEASE_LOST":
        raise ClusterLifecycleError("CLUSTER_LIFECYCLE_COMMAND_LEASE_LOST")
    raise ClusterLifecycleError("CLUSTER_LIFECYCLE_KUBECTL_FAILED")


def _document(result: dict[str, Any]) -> dict[str, Any]:
    try:
        document = json.loads(result.get("stdout") or "")
    except (TypeError, ValueError) as exc:
        raise ClusterLifecycleError("CLUSTER_LIFECYCLE_JSON_INVALID") from exc
    if not isinstance(document, dict):
        raise ClusterLifecycleError("CLUSTER_LIFECYCLE_JSON_INVALID")
    return document


def _items(result: dict[str, Any]) -> list[dict[str, Any]]:
    document = _document(result)
    items = document.get("items")
    if not isinstance(items, list):
        raise ClusterLifecycleError("CLUSTER_LIFECYCLE_LIST_INVALID")
    return [item for item in items if isinstance(item, dict)]


def _cluster_exists(
    runner: Callable[..., dict[str, Any]],
    namespace: str,
    cluster_name: str,
    lease_lost_event: Any,
) -> None:
    _run(
        runner,
        ["get", "clusters.cluster.x-k8s.io", cluster_name, "--namespace", namespace, "-o", "json"],
        lease_lost_event,
    )


def _bmhs(
    runner: Callable[..., dict[str, Any]],
    namespace: str,
    cluster_name: str,
    lease_lost_event: Any,
) -> list[dict[str, Any]]:
    result = _run(
        runner,
        [
            "get",
            "baremetalhosts.metal3.io",
            "--namespace",
            namespace,
            "-l",
            f"{CLUSTER_NAME_LABEL}={cluster_name}",
            "-o",
            "json",
        ],
        lease_lost_event,
    )
    return _items(result)


def _paused(document: dict[str, Any]) -> bool:
    annotations = document.get("metadata", {}).get("annotations", {})
    return annotations.get(PAUSE_ANNOTATION) == "true"


def _state(document: dict[str, Any]) -> Any:
    status = document.get("status", {})
    provisioning = status.get("provisioning", {})
    return provisioning.get("state") if isinstance(provisioning, dict) else None


def _settled(document: dict[str, Any]) -> bool:
    status = document.get("status", {})
    state = _state(document)
    return (
        status.get("operationalStatus") == "OK"
        and not status.get("errorMessage")
        and isinstance(state, str)
        and state.lower() in READY_STATES
    )


def _recycle_payload(payload: dict[str, Any]) -> tuple[str, str, list[str] | None]:
    namespace = _name(payload.get("namespace") or "default", "NAMESPACE")
    cluster_name = _name(payload.get("cluster_name"), "CLUSTER_NAME")
    names = payload.get("bmh_names")
    if names is None:
        return namespace, cluster_name, None
    if not isinstance(names, list) or not names:
        raise ClusterLifecycleError("CLUSTER_LIFECYCLE_BMH_NAMES_INVALID")
    if len(set(names)) != len(names):
        raise ClusterLifecycleError("CLUSTER_LIFECYCLE_BMH_NAMES_DUPLICATED")
    validated = [_name(name, "BMH_NAME") for name in names]
    return namespace, cluster_name, validated


def recycle_cluster(
    payload: dict[str, Any],
    runner: Callable[..., dict[str, Any]],
    lease_lost_event: Any = None,
    *,
    sleep: Any = time.sleep,
) -> dict[str, Any]:
    namespace, cluster_name, requested = _recycle_payload(payload)
    _cluster_exists(runner, namespace, cluster_name, lease_lost_event)
    hosts = _bmhs(runner, namespace, cluster_name, lease_lost_event)
    if not hosts:
        raise ClusterLifecycleError("CLUSTER_LIFECYCLE_BMH_INVENTORY_EMPTY")
    by_name = {item.get("metadata", {}).get("name"): item for item in hosts}
    if requested is None:
        selected = hosts
    else:
        missing = [name for name in requested if name not in by_name]
        if missing:
            raise ClusterLifecycleError("CLUSTER_LIFECYCLE_BMH_NOT_IN_CLUSTER")
        selected = [by_name[name] for name in requested]
    paused = [item for item in selected if _paused(item)]
    if not paused:
        return {
            "operation": "recycle_cluster",
            "cluster_name": cluster_name,
            "namespace": namespace,
            "bmh_names": [item["metadata"]["name"] for item in selected],
            "unpaused": [],
            "already_unpaused": True,
            "settled": all(_settled(item) for item in selected),
            "side_effects": False,
        }
    for host in paused:
        name = host["metadata"]["name"]
        _run(
            runner,
            [
                "annotate",
                "baremetalhosts.metal3.io",
                name,
                "--namespace",
                namespace,
                f"{PAUSE_ANNOTATION}-",
            ],
            lease_lost_event,
        )
    attempts = payload.get("wait_attempts", WAIT_ATTEMPTS)
    if not isinstance(attempts, int) or isinstance(attempts, bool) or not 1 <= attempts <= 600:
        raise ClusterLifecycleError("CLUSTER_LIFECYCLE_WAIT_ATTEMPTS_INVALID", True)
    for attempt in range(attempts):
        observed = _bmhs(runner, namespace, cluster_name, lease_lost_event)
        observed_by_name = {item.get("metadata", {}).get("name"): item for item in observed}
        names = [item["metadata"]["name"] for item in selected]
        if all(
            name in observed_by_name
            and _settled(observed_by_name[name])
            and not _paused(observed_by_name[name])
            for name in names
        ):
            return {
                "operation": "recycle_cluster",
                "cluster_name": cluster_name,
                "namespace": namespace,
                "bmh_names": names,
                "unpaused": [item["metadata"]["name"] for item in paused],
                "already_unpaused": False,
                "settled": True,
                "wait_attempts_used": attempt + 1,
                "side_effects": True,
            }
        if attempt + 1 < attempts:
            sleep(WAIT_INTERVAL_SECONDS)
    raise ClusterLifecycleError("CLUSTER_LIFECYCLE_BMH_SETTLE_TIMEOUT", True)


def _scope(payload: dict[str, Any]) -> tuple[str, str]:
    namespace = _name(payload.get("namespace") or "default", "NAMESPACE")
    cluster_name = _name(payload.get("cluster_name"), "CLUSTER_NAME")
    return namespace, cluster_name


def observe_cluster_pools(
    payload: dict[str, Any],
    runner: Callable[..., dict[str, Any]],
    lease_lost_event: Any = None,
) -> dict[str, Any]:
    """Return the MachineDeployments that belong to one CAPI cluster.

    The read-only inventory lets an operator populate the scale form with the
    real pool names and current replica counts instead of typing them by hand.
    """

    namespace, cluster_name = _scope(payload)
    _cluster_exists(runner, namespace, cluster_name, lease_lost_event)
    deployments = _machine_deployments(runner, namespace, cluster_name, lease_lost_event)
    pools: list[dict[str, Any]] = []
    for name in sorted(deployments):
        document = deployments[name]
        spec = document.get("spec", {})
        status = document.get("status", {})
        replicas = spec.get("replicas") if isinstance(spec, dict) else None
        if isinstance(replicas, bool) or not isinstance(replicas, int):
            raise ClusterLifecycleError("CLUSTER_LIFECYCLE_MACHINE_DEPLOYMENT_SPEC_INVALID")
        ready = status.get("readyReplicas", 0) if isinstance(status, dict) else 0
        updated = status.get("updatedReplicas", 0) if isinstance(status, dict) else 0
        pools.append(
            {
                "name": name,
                "replicas": replicas,
                "ready_replicas": ready if isinstance(ready, int) else 0,
                "updated_replicas": updated if isinstance(updated, int) else 0,
            }
        )
    return {
        "operation": "observe_cluster_pools",
        "namespace": namespace,
        "cluster_name": cluster_name,
        "pools": pools,
        "side_effects": False,
    }


def _pools_payload(payload: dict[str, Any]) -> tuple[str, str, dict[str, int]]:
    namespace, cluster_name = _scope(payload)
    raw = payload.get("pool_replicas")
    if not isinstance(raw, dict) or not raw:
        raise ClusterLifecycleError("CLUSTER_LIFECYCLE_POOL_REPLICAS_INVALID")
    if len(raw) > MAX_POOLS:
        raise ClusterLifecycleError("CLUSTER_LIFECYCLE_POOL_REPLICAS_INVALID")
    pools: dict[str, int] = {}
    for name, replicas in raw.items():
        validated_name = _name(name, "MACHINE_DEPLOYMENT_NAME")
        if (
            isinstance(replicas, bool)
            or not isinstance(replicas, int)
            or not 0 <= replicas <= MAX_REPLICAS
        ):
            raise ClusterLifecycleError("CLUSTER_LIFECYCLE_POOL_REPLICAS_INVALID")
        pools[validated_name] = replicas
    return namespace, cluster_name, pools


def _machine_deployments(
    runner: Callable[..., dict[str, Any]],
    namespace: str,
    cluster_name: str,
    lease_lost_event: Any,
) -> dict[str, dict[str, Any]]:
    result = _run(
        runner,
        [
            "get",
            "machinedeployments.cluster.x-k8s.io",
            "--namespace",
            namespace,
            "-l",
            f"{CLUSTER_NAME_LABEL}={cluster_name}",
            "-o",
            "json",
        ],
        lease_lost_event,
    )
    return {
        item.get("metadata", {}).get("name"): item
        for item in _items(result)
        if isinstance(item.get("metadata", {}).get("name"), str)
    }


def scale_cluster_pools(
    payload: dict[str, Any],
    runner: Callable[..., dict[str, Any]],
    lease_lost_event: Any = None,
    *,
    sleep: Any = time.sleep,
) -> dict[str, Any]:
    namespace, cluster_name, pools = _pools_payload(payload)
    _cluster_exists(runner, namespace, cluster_name, lease_lost_event)
    deployments = _machine_deployments(runner, namespace, cluster_name, lease_lost_event)
    missing = [name for name in pools if name not in deployments]
    if missing:
        raise ClusterLifecycleError("CLUSTER_LIFECYCLE_MACHINE_DEPLOYMENT_NOT_FOUND")
    results: list[dict[str, Any]] = []
    side_effects = False
    for name, desired in pools.items():
        current = deployments[name].get("spec", {}).get("replicas")
        if isinstance(current, bool) or not isinstance(current, int):
            raise ClusterLifecycleError(
                "CLUSTER_LIFECYCLE_MACHINE_DEPLOYMENT_SPEC_INVALID", side_effects
            )
        if current == desired:
            results.append(
                {
                    "name": name,
                    "previous_replicas": current,
                    "desired_replicas": desired,
                    "action": "already_scaled",
                }
            )
            continue
        _run(
            runner,
            [
                "patch",
                "machinedeployments.cluster.x-k8s.io",
                name,
                "--namespace",
                namespace,
                "--type=merge",
                "-p",
                json.dumps({"spec": {"replicas": desired}}, separators=(",", ":")),
            ],
            lease_lost_event,
        )
        side_effects = True
        attempts = payload.get("wait_attempts", WAIT_ATTEMPTS)
        if not isinstance(attempts, int) or isinstance(attempts, bool) or not 1 <= attempts <= 600:
            raise ClusterLifecycleError("CLUSTER_LIFECYCLE_WAIT_ATTEMPTS_INVALID", True)
        observed: dict[str, Any] = {}
        for attempt in range(attempts):
            refreshed = _machine_deployments(
                runner, namespace, cluster_name, lease_lost_event
            ).get(name, {})
            status = refreshed.get("status", {})
            ready = status.get("readyReplicas", 0) if isinstance(status, dict) else 0
            observed = {
                "ready_replicas": ready,
                "updated_replicas": status.get("updatedReplicas", 0)
                if isinstance(status, dict)
                else 0,
                "replicas": status.get("replicas", 0) if isinstance(status, dict) else 0,
            }
            if isinstance(ready, int) and not isinstance(ready, bool) and ready >= desired:
                break
            if attempt + 1 < attempts:
                sleep(WAIT_INTERVAL_SECONDS)
        else:
            raise ClusterLifecycleError(
                "CLUSTER_LIFECYCLE_MACHINE_DEPLOYMENT_NOT_READY", True
            )
        results.append(
            {
                "name": name,
                "previous_replicas": current,
                "desired_replicas": desired,
                "action": "scaled",
                "observed": observed,
            }
        )
    return {
        "operation": "scale_cluster_pools",
        "cluster_name": cluster_name,
        "namespace": namespace,
        "pools": results,
        "side_effects": side_effects,
    }
