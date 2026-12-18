"""Target Agent installer for the MetalLB + FRR Network Fabric addon.

The addon is platform infrastructure: MetalLB owns Service VIP allocation,
FRR-K8s owns the per-node BGP sessions, and only the ordinary business
network on bond-data advertises LoadBalancer VIPs.  DPDK and RoCE remain
isolated data paths.  The installer applies vendored offline manifests, the
validated CRs and then reads back addon objects and live BGP sessions.  A
missing offline bundle fails explicitly instead of being replaced by a
simulated success.
"""

from __future__ import annotations

import hashlib
import ipaddress
import json
import os
import socket
import tempfile
from collections.abc import Callable
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from typing import Any

import yaml

from apps.target_agent.calico_bgp import render_calico_bgp_manifests
from packages.agent_contracts.network_fabric import (
    NetworkFabricError,
    plan_network_fabric,
    render_network_fabric_manifests,
    render_switch_bgp_config,
)

FIELD_MANAGER = "ai-agent-target-network-fabric"
MANIFEST_DIR_ENV = "NETWORK_FABRIC_MANIFEST_DIR"
DEFAULT_MANIFEST_DIR = Path("/opt/addons/network-fabric")
REPO_MANIFEST_DIR = (
    Path(__file__).resolve().parents[2] / "deploy" / "offline" / "addons" / "network-fabric"
)
MAX_OUTPUT_BYTES = 4 * 1024 * 1024


class NetworkFabricInstallError(RuntimeError):
    def __init__(self, code: str, side_effects: bool = False) -> None:
        super().__init__(code)
        self.code = code
        self.side_effects = side_effects


def _manifest_dir(environ: Any) -> Path:
    configured = environ.get(MANIFEST_DIR_ENV) if environ is not None else None
    if configured:
        return Path(configured)
    if DEFAULT_MANIFEST_DIR.is_dir():
        return DEFAULT_MANIFEST_DIR
    return REPO_MANIFEST_DIR


def _invoke(
    runner: Callable[..., dict[str, Any]],
    arguments: list[str],
    timeout: int,
) -> dict[str, Any]:
    result = runner(arguments, timeout=timeout, max_output_bytes=MAX_OUTPUT_BYTES)
    if not isinstance(result, dict) or result.get("available") is not True:
        raise NetworkFabricInstallError("NETWORK_FABRIC_KUBERNETES_API_UNAVAILABLE")
    if result.get("returncode") != 0:
        raise NetworkFabricInstallError("NETWORK_FABRIC_OPERATION_FAILED")
    return result


def _ensure_lease(lease_lost_event: Any, code: str) -> None:
    if lease_lost_event is not None and lease_lost_event.is_set():
        raise NetworkFabricInstallError(code)


def _read_manifest(path: Path) -> str:
    if not path.is_file():
        raise NetworkFabricInstallError("NETWORK_FABRIC_ADDON_MANIFESTS_MISSING")
    text = path.read_text(encoding="utf-8")
    if len(text.encode("utf-8")) > 8 * 1024 * 1024:
        raise NetworkFabricInstallError("NETWORK_FABRIC_ADDON_MANIFEST_TOO_LARGE")
    return text


def _verify_manifest_hash(path: Path, addon: str, version: str) -> None:
    lock_path = path.parent / "lock.json"
    if not lock_path.is_file():
        raise NetworkFabricInstallError("NETWORK_FABRIC_LOCK_FILE_MISSING")
    try:
        lock = json.loads(lock_path.read_text(encoding="utf-8"))
    except (OSError, ValueError) as exc:
        raise NetworkFabricInstallError("NETWORK_FABRIC_LOCK_FILE_INVALID") from exc
    entry = lock.get("manifests", {}).get(addon) if isinstance(lock, dict) else None
    if not isinstance(entry, dict) or entry.get("version") != version:
        raise NetworkFabricInstallError(f"NETWORK_FABRIC_{addon.upper()}_LOCK_VERSION_MISMATCH")
    if entry.get("file") and entry["file"] != path.name:
        raise NetworkFabricInstallError(f"NETWORK_FABRIC_{addon.upper()}_MANIFEST_NAME_MISMATCH")
    digest = hashlib.sha256(path.read_bytes()).hexdigest()
    if digest != entry.get("sha256"):
        raise NetworkFabricInstallError(f"NETWORK_FABRIC_{addon.upper()}_MANIFEST_SHA256_MISMATCH")


def _check_manifest_version(text: str, addon: str, version: str) -> None:
    markers = {
        "metallb": ("metallb/controller", "metallb/speaker"),
        "frr_k8s": ("frr-k8s",),
        "ingress": ("ingress-nginx/controller",),
    }
    if not any(f"{marker}:{version}" in text for marker in markers[addon]):
        raise NetworkFabricInstallError(f"NETWORK_FABRIC_{addon.upper()}_MANIFEST_VERSION_MISMATCH")


def _apply_file(path: Path, runner: Callable[..., dict[str, Any]], lease_lost_event: Any) -> None:
    _ensure_lease(lease_lost_event, "NETWORK_FABRIC_LEASE_LOST_BEFORE_APPLY")
    _invoke(
        runner,
        ["apply", "--server-side", f"--field-manager={FIELD_MANAGER}", "-f", str(path)],
        900,
    )


def _apply_documents(
    documents: list[dict[str, Any]],
    runner: Callable[..., dict[str, Any]],
    lease_lost_event: Any,
) -> None:
    serialized = yaml.safe_dump_all(documents, sort_keys=False)
    with tempfile.NamedTemporaryFile(
        mode="w",
        prefix="network-fabric-",
        suffix=".yaml",
        delete=False,
        encoding="utf-8",
    ) as handle:
        handle.write(serialized)
        path = Path(handle.name)
    try:
        os.chmod(path, 0o600)
        _ensure_lease(lease_lost_event, "NETWORK_FABRIC_LEASE_LOST_BEFORE_APPLY")
        _invoke(
            runner,
            [
                "apply",
                "--server-side",
                f"--field-manager={FIELD_MANAGER}",
                "--dry-run=server",
                "-f",
                str(path),
            ],
            300,
        )
        _ensure_lease(lease_lost_event, "NETWORK_FABRIC_LEASE_LOST_AFTER_DRY_RUN")
        _invoke(
            runner,
            ["apply", "--server-side", f"--field-manager={FIELD_MANAGER}", "-f", str(path)],
            600,
        )
    finally:
        path.unlink(missing_ok=True)


def _crd_installed(name: str, runner: Callable[..., dict[str, Any]]) -> bool:
    result = runner(
        ["get", "crd", name],
        timeout=60,
        max_output_bytes=256 * 1024,
    )
    return (
        isinstance(result, dict)
        and result.get("available") is True
        and result.get("returncode") == 0
    )


def _resource_exists(
    resource: str,
    namespace: str,
    runner: Callable[..., dict[str, Any]],
) -> bool:
    result = runner(
        ["get", resource, "--namespace", namespace],
        timeout=60,
        max_output_bytes=256 * 1024,
    )
    return (
        isinstance(result, dict)
        and result.get("available") is True
        and result.get("returncode") == 0
    )


def _wait_rollout(
    resource: str,
    namespace: str,
    runner: Callable[..., dict[str, Any]],
    timeout_seconds: int,
) -> None:
    _invoke(
        runner,
        ["rollout", "status", resource, "--namespace", namespace, f"--timeout={timeout_seconds}s"],
        timeout_seconds + 10,
    )


def _observe_documents(
    resource: str,
    namespace: str | None,
    runner: Callable[..., dict[str, Any]],
    *,
    all_namespaces: bool = False,
) -> list[dict[str, Any]]:
    command = ["get", resource]
    if all_namespaces:
        command.append("--all-namespaces")
    elif namespace:
        command.extend(["--namespace", namespace])
    command.extend(["-o", "json"])
    result = runner(
        command,
        timeout=60,
        max_output_bytes=2 * 1024 * 1024,
    )
    if not isinstance(result, dict) or result.get("available") is not True:
        raise NetworkFabricInstallError("NETWORK_FABRIC_KUBERNETES_API_UNAVAILABLE")
    if result.get("returncode") != 0:
        return []
    try:
        document = json.loads(result.get("stdout", ""))
    except (TypeError, ValueError) as exc:
        raise NetworkFabricInstallError("NETWORK_FABRIC_OBSERVE_DOCUMENT_INVALID") from exc
    items = document.get("items") if isinstance(document, dict) else None
    if not isinstance(items, list):
        raise NetworkFabricInstallError("NETWORK_FABRIC_OBSERVE_DOCUMENT_INVALID")
    return [item for item in items if isinstance(item, dict)]


def _observe_load_balancer_services(
    runner: Callable[..., dict[str, Any]],
) -> list[dict[str, Any]]:
    result = runner(
        ["get", "services", "--all-namespaces", "-o", "json"],
        timeout=60,
        max_output_bytes=4 * 1024 * 1024,
    )
    if not isinstance(result, dict) or result.get("available") is not True:
        raise NetworkFabricInstallError("NETWORK_FABRIC_SERVICE_OBSERVATION_UNAVAILABLE")
    if result.get("returncode") != 0:
        raise NetworkFabricInstallError("NETWORK_FABRIC_SERVICE_OBSERVATION_FAILED")
    try:
        document = json.loads(result.get("stdout", ""))
    except (TypeError, ValueError) as exc:
        raise NetworkFabricInstallError("NETWORK_FABRIC_SERVICE_OBSERVATION_INVALID") from exc
    items = document.get("items") if isinstance(document, dict) else None
    if not isinstance(items, list):
        raise NetworkFabricInstallError("NETWORK_FABRIC_SERVICE_OBSERVATION_INVALID")
    observed: list[dict[str, Any]] = []
    for item in items:
        if not isinstance(item, dict):
            continue
        metadata = item.get("metadata", {})
        spec = item.get("spec", {})
        status = item.get("status", {})
        if (
            not isinstance(metadata, dict)
            or not isinstance(spec, dict)
            or not isinstance(status, dict)
        ):
            continue
        if spec.get("type") != "LoadBalancer":
            continue
        load_balancer_status = status.get("loadBalancer", {})
        ingress = (
            load_balancer_status.get("ingress", [])
            if isinstance(load_balancer_status, dict)
            else []
        )
        addresses = []
        if isinstance(ingress, list):
            for entry in ingress:
                if isinstance(entry, dict):
                    address = entry.get("ip") or entry.get("hostname")
                    if isinstance(address, str) and address:
                        addresses.append(address)
        observed.append({
            "namespace": metadata.get("namespace", "default"),
            "name": metadata.get("name", ""),
            "requested_ip": spec.get("loadBalancerIP"),
            "external_traffic_policy": spec.get("externalTrafficPolicy", "Cluster"),
            "assigned_addresses": addresses,
            "pending": not bool(addresses),
        })
    return observed


def _bgp_peer_node_name(item: dict[str, Any]) -> str | None:
    spec = item.get("spec", {})
    selectors = spec.get("nodeSelectors") if isinstance(spec, dict) else None
    if not isinstance(selectors, list) or not selectors or not isinstance(selectors[0], dict):
        return None
    labels = selectors[0].get("matchLabels", {})
    if not isinstance(labels, dict):
        return None
    node_name = labels.get("kubernetes.io/hostname")
    return node_name if isinstance(node_name, str) else None


def _observe_bgp_sessions(
    namespace: str,
    runner: Callable[..., dict[str, Any]],
) -> tuple[list[dict[str, Any]], str]:
    """Read per-node BGP session state reported by FRR-K8s."""

    try:
        states = _observe_documents("bgpsessionstates.frrk8s.metallb.io", namespace, runner)
    except NetworkFabricInstallError as exc:
        return [], str(exc)
    sessions: list[dict[str, Any]] = []
    for item in states:
        status = item.get("status", {})
        if not isinstance(status, dict):
            continue
        peer = status.get("peer")
        state = status.get("bgpStatus")
        if not isinstance(peer, str) or not peer:
            continue
        sessions.append({
            "peer": peer,
            "state": str(state or "unknown"),
            "bfd_state": str(status.get("bfdStatus") or "unknown"),
            "node": str(status.get("node") or ""),
        })
    if not sessions:
        return [], "NETWORK_FABRIC_BGP_SESSION_STATE_EMPTY"
    return sessions, ""


def _probe_bgp_peer(peer_ip: str, timeout: float) -> bool:
    try:
        with socket.create_connection((peer_ip, 179), timeout=timeout):
            return True
    except OSError:
        return False


def probe_bgp_peers(peers: list[dict[str, Any]], timeout: float = 2.0) -> dict[str, Any]:
    """Check that each configured peer accepts a TCP/179 connection.

    This is an observation, not a gate: a switch can be reachable while its
    BGP session is still converging, and an established session is stronger
    evidence than a successful TCP handshake. Both facts are reported.
    """

    addresses = []
    for peer in peers:
        address = str(peer.get("peer_ip") or "")
        if address and address not in addresses:
            addresses.append(address)
    if not addresses:
        return {
            "checked": 0,
            "reachable": [],
            "unreachable": [],
            "observation_error": "NETWORK_FABRIC_BGP_PREFLIGHT_NO_PEERS",
        }
    try:
        with ThreadPoolExecutor(max_workers=min(8, len(addresses))) as pool:
            results = list(pool.map(lambda address: _probe_bgp_peer(address, timeout), addresses))
    except (OSError, RuntimeError) as exc:
        return {
            "checked": len(addresses),
            "reachable": [],
            "unreachable": addresses,
            "observation_error": f"NETWORK_FABRIC_BGP_PREFLIGHT_FAILED: {exc}",
        }
    reachable = [address for address, ok in zip(addresses, results, strict=True) if ok]
    unreachable = [address for address, ok in zip(addresses, results, strict=True) if not ok]
    return {
        "checked": len(addresses),
        "reachable": reachable,
        "unreachable": unreachable,
        "observation_error": "",
    }


def execute_network_fabric(
    value: Any,
    *,
    worker_network_contract: Any = None,
    runner: Callable[..., dict[str, Any]],
    lease_lost_event: Any = None,
    environ: Any = None,
    mode: str = "execute",
    change_approval_id: str | None = None,
    deployment_id: str | None = None,
) -> dict[str, Any]:
    """Install MetalLB/FRR, apply BGP objects and read back real state."""

    if value is None:
        return {"network_fabric_enabled": False, "side_effects": False}
    try:
        plan = plan_network_fabric(value)
    except NetworkFabricError as exc:
        raise NetworkFabricInstallError(str(exc)) from exc
    if not plan.get("enabled"):
        return {"network_fabric_enabled": False, "side_effects": False}
    approval = (change_approval_id or plan.get("change_approval_id") or "").strip()
    if mode not in ("plan", "execute", "status"):
        raise NetworkFabricInstallError("NETWORK_FABRIC_MODE_INVALID")
    if mode == "execute" and not approval:
        raise NetworkFabricInstallError("NETWORK_FABRIC_CHANGE_APPROVAL_REQUIRED")

    metallb = plan["addons"]["metallb"]
    frr = plan["addons"]["frr_k8s"]
    ingress = plan["addons"]["ingress"]
    manifest_dir = _manifest_dir(environ)
    files = {
        "metallb": manifest_dir / "metallb-frr-k8s.yaml",
        "frr_k8s": manifest_dir / "frr-k8s.yaml",
        "ingress": manifest_dir / "ingress-nginx.yaml",
    }
    plan_hash = hashlib.sha256(
        json.dumps(plan, sort_keys=True, separators=(",", ":")).encode("utf-8")
    ).hexdigest()
    calico_documents = render_calico_bgp_manifests(plan)
    if mode == "plan":
        return {
            "network_fabric_enabled": True,
            "network_fabric_mode": "plan",
            "network_fabric_deployment_id": deployment_id,
            "network_fabric_change_approval_id": approval or None,
            "network_fabric_plan_sha256": plan_hash,
            "network_fabric_plan": plan,
            "network_fabric_rendered_objects": [
                {"kind": doc.get("kind"), "name": doc.get("metadata", {}).get("name")}
                for doc in (
                    render_calico_bgp_manifests(plan) + render_network_fabric_manifests(plan)
                )
            ],
            "network_fabric_calico_bgp_rendered_objects": [
                {"kind": doc.get("kind"), "name": doc.get("metadata", {}).get("name")}
                for doc in calico_documents
            ],
            "switch_bgp_config": {
                "vendor": plan["switch_bgp"]["vendor"],
                "text": render_switch_bgp_config(plan) if plan["switch_bgp"].get("enabled") else "",
            },
            "network_fabric_addon_ready": False,
            "network_fabric_deployment_gate_ready": False,
            "side_effects": False,
        }
    if mode == "status" and not deployment_id:
        raise NetworkFabricInstallError("NETWORK_FABRIC_DEPLOYMENT_ID_REQUIRED")
    if mode not in ("plan", "execute", "status"):
        raise NetworkFabricInstallError("NETWORK_FABRIC_MODE_INVALID")
    side_effects = False
    try:
        if mode == "execute":
            if calico_documents:
                required_calico_crds = (
                    "bgpconfigurations.crd.projectcalico.org",
                    "bgppeers.crd.projectcalico.org",
                    "nodes.crd.projectcalico.org",
                )
                if not all(_crd_installed(name, runner) for name in required_calico_crds):
                    raise NetworkFabricInstallError("NETWORK_FABRIC_CALICO_CRD_MISSING")
                _apply_documents(calico_documents, runner, lease_lost_event)
                side_effects = True
            if frr.get("enabled") and (
                not _crd_installed("frrconfigurations.frrk8s.metallb.io", runner)
                or not _resource_exists("daemonset/frr-k8s-daemon", frr["namespace"], runner)
            ):
                text = _read_manifest(files["frr_k8s"])
                _verify_manifest_hash(files["frr_k8s"], "frr_k8s", frr["version"])
                _check_manifest_version(text, "frr_k8s", frr["version"])
                _apply_file(files["frr_k8s"], runner, lease_lost_event)
                side_effects = True
            if frr.get("enabled"):
                _wait_rollout("daemonset/frr-k8s-daemon", frr["namespace"], runner, 300)

            if (
                not _crd_installed("ipaddresspools.metallb.io", runner)
                or not _resource_exists(
                    "deployment/metallb-controller", metallb["namespace"], runner
                )
                or not _resource_exists("daemonset/speaker", metallb["namespace"], runner)
            ):
                text = _read_manifest(files["metallb"])
                _verify_manifest_hash(files["metallb"], "metallb", metallb["version"])
                _check_manifest_version(text, "metallb", metallb["version"])
                _apply_file(files["metallb"], runner, lease_lost_event)
                side_effects = True
            _wait_rollout("deployment/metallb-controller", metallb["namespace"], runner, 300)
            _wait_rollout("daemonset/speaker", metallb["namespace"], runner, 300)

            if (
                ingress.get("enabled")
                and ingress.get("controller") == "ingress-nginx"
                and not _resource_exists(
                    "deployment/ingress-nginx-controller", "ingress-nginx", runner
                )
            ):
                text = _read_manifest(files["ingress"])
                _verify_manifest_hash(files["ingress"], "ingress", ingress["version"])
                _check_manifest_version(text, "ingress", ingress["version"])
                _apply_file(files["ingress"], runner, lease_lost_event)
                side_effects = True

            _apply_documents(render_network_fabric_manifests(plan), runner, lease_lost_event)
            side_effects = True
        load_balancer_services = _observe_load_balancer_services(runner)
        endpoint_slices = _observe_documents(
            "endpointslices.discovery.k8s.io", None, runner, all_namespaces=True
        )
        pools = _observe_documents("ipaddresspools.metallb.io", metallb["namespace"], runner)
        bgp_peers = _observe_documents("bgppeers.metallb.io", metallb["namespace"], runner)
        bfd_profiles = _observe_documents("bfdprofiles.metallb.io", metallb["namespace"], runner)
        advertisements = _observe_documents(
            "bgpadvertisements.metallb.io", metallb["namespace"], runner
        )
        frr_configs = (
            _observe_documents("frrconfigurations.frrk8s.metallb.io", frr["namespace"], runner)
            if frr.get("enabled")
            else []
        )
        sessions, bgp_error = (
            _observe_bgp_sessions(frr["namespace"], runner) if frr.get("enabled") else ([], "")
        )
        frr_node_states = (
            _observe_documents("frrnodestates.frrk8s.metallb.io", None, runner)
            if frr.get("enabled")
            else []
        )
        calico_bgp_configurations = (
            _observe_documents("bgpconfigurations.crd.projectcalico.org", None, runner)
            if plan.get("calico_bgp") else []
        )
        calico_nodes = (
            _observe_documents("nodes.crd.projectcalico.org", None, runner)
            if plan.get("calico_bgp") else []
        )
        calico_bgp_peers = (
            _observe_documents("bgppeers.crd.projectcalico.org", None, runner)
            if plan.get("calico_bgp") else []
        )
    except NetworkFabricInstallError as exc:
        exc.side_effects = exc.side_effects or side_effects
        raise

    peers = plan["routing"]["peers"]
    preflight = probe_bgp_peers(peers)
    business = plan["planes"]["external_data"]
    service_pool = business.get("service_pool")
    pool_network = ipaddress.ip_network(service_pool, strict=False) if service_pool else None
    advertised_nodes_by_ip: dict[str, set[str]] = {}
    frr_node_state_evidence: list[dict[str, Any]] = []
    for node_state in frr_node_states:
        metadata = node_state.get("metadata", {})
        status = node_state.get("status", {})
        if not isinstance(metadata, dict) or not isinstance(status, dict):
            continue
        running_config = status.get("runningConfig")
        state_ready = (
            str(status.get("lastConversionResult", "")).lower() == "success"
            and str(status.get("lastReloadResult", "")).lower() == "success"
        )
        node_name = metadata.get("name")
        if state_ready and isinstance(running_config, str) and isinstance(node_name, str):
            for service in load_balancer_services:
                for address in service["assigned_addresses"]:
                    try:
                        parsed_address = ipaddress.ip_address(address)
                    except ValueError:
                        continue
                    if (
                        isinstance(parsed_address, ipaddress.IPv4Address)
                        and pool_network is not None
                        and parsed_address in pool_network
                        and f"network {address}/32" in running_config
                    ):
                        advertised_nodes_by_ip.setdefault(address, set()).add(node_name)
        frr_node_state_evidence.append({
            "node": metadata.get("name", ""),
            "last_conversion_result": status.get("lastConversionResult"),
            "last_reload_result": status.get("lastReloadResult"),
            "running_config_present": isinstance(running_config, str) and bool(running_config),
        })
    endpoint_nodes_by_service: dict[tuple[str, str], set[str]] = {}
    for endpoint_slice in endpoint_slices:
        metadata = endpoint_slice.get("metadata", {})
        if not isinstance(metadata, dict):
            continue
        labels = metadata.get("labels", {})
        if not isinstance(labels, dict):
            continue
        service_name = labels.get("kubernetes.io/service-name")
        namespace = metadata.get("namespace", "default")
        if not isinstance(service_name, str) or not service_name:
            continue
        endpoints = endpoint_slice.get("endpoints", [])
        if not isinstance(endpoints, list):
            continue
        for endpoint in endpoints:
            if not isinstance(endpoint, dict):
                continue
            conditions = endpoint.get("conditions", {})
            if isinstance(conditions, dict) and (
                conditions.get("ready") is False or conditions.get("terminating") is True
            ):
                continue
            node_name = endpoint.get("nodeName")
            if isinstance(node_name, str) and node_name:
                endpoint_nodes_by_service.setdefault(
                    (namespace, service_name), set()
                ).add(node_name)
    unadvertised_services: list[dict[str, Any]] = []
    for service in load_balancer_services:
        pool_addresses = []
        for address in service["assigned_addresses"]:
            try:
                parsed_address = ipaddress.ip_address(address)
            except ValueError:
                continue
            if pool_network is not None and parsed_address in pool_network:
                pool_addresses.append(address)
        service["pool_addresses"] = pool_addresses
        service["advertisement_enabled"] = bool(business.get("advertise"))
        configured_nodes = {peer["node_name"] for peer in peers}
        service_key = (service["namespace"], service["name"])
        endpoint_nodes = endpoint_nodes_by_service.get(service_key, set())
        service["local_endpoint_nodes"] = sorted(endpoint_nodes)
        if service["external_traffic_policy"] == "Local":
            expected_nodes = endpoint_nodes & configured_nodes
            missing_peer_nodes = endpoint_nodes - configured_nodes
        else:
            expected_nodes = configured_nodes
            missing_peer_nodes = set()
        missing_nodes_by_address = {
            address: sorted(
                (expected_nodes - advertised_nodes_by_ip.get(address, set())) | missing_peer_nodes
            )
            for address in pool_addresses
        }
        service["advertised_addresses"] = [
            address
            for address, missing in missing_nodes_by_address.items()
            if expected_nodes and not missing
        ]
        service["unadvertised_addresses"] = [
            address for address, missing in missing_nodes_by_address.items() if missing
        ]
        service["unadvertised_nodes"] = sorted({
            node for missing in missing_nodes_by_address.values() for node in missing
        })
        service["advertised"] = (
            bool(pool_addresses)
            and bool(expected_nodes)
            and all(not missing for missing in missing_nodes_by_address.values())
            if business.get("advertise") and not (
                service["external_traffic_policy"] == "Local" and not endpoint_nodes
            )
            else None
        )
        if not business.get("advertise"):
            service["advertisement_state"] = "disabled"
        elif not pool_addresses:
            service["advertisement_state"] = "not-in-pool"
        elif service["external_traffic_policy"] == "Local" and not endpoint_nodes:
            service["advertisement_state"] = "no-local-endpoints"
        elif service["unadvertised_addresses"]:
            service["advertisement_state"] = "not-advertised"
        else:
            service["advertisement_state"] = "advertised"
        if business.get("advertise") and service["unadvertised_addresses"]:
            unadvertised_services.append({
                "namespace": service["namespace"],
                "name": service["name"],
                "addresses": service["unadvertised_addresses"],
                "nodes": service["unadvertised_nodes"],
            })
    established = {
        (session["peer"], session["node"])
        for session in sessions
        if session["state"].lower() in ("established", "estab")
    }
    missing_peers = [
        f"{peer['node_name']}/{peer['peer_ip']}"
        for peer in peers
        if (peer["peer_ip"], peer["node_name"]) not in established
    ]
    sessions_by_peer = {(session["peer"], session["node"]): session for session in sessions}
    missing_bfd_sessions = [
        f"{peer['node_name']}/{peer['peer_ip']}"
        for peer in peers
        if peer["bfd_enabled"]
        and (
            sessions_by_peer.get((peer["peer_ip"], peer["node_name"])) is None
            or sessions_by_peer[(peer["peer_ip"], peer["node_name"])]["bfd_state"].lower()
            not in ("up", "established")
        )
    ]
    observed_peers_by_name = {
        item.get("metadata", {}).get("name"): item
        for item in bgp_peers
        if isinstance(item.get("metadata"), dict)
    }
    missing_peer_resources: list[str] = []
    for peer in peers:
        observed = observed_peers_by_name.get(peer["name"])
        observed_spec = observed.get("spec", {}) if isinstance(observed, dict) else {}
        if (
            not isinstance(observed_spec, dict)
            or observed_spec.get("peerAddress") != peer["peer_ip"]
            or observed_spec.get("sourceAddress") != peer["local_ip"]
            or observed_spec.get("peerASN") != peer["peer_asn"]
            or observed_spec.get("myASN") != plan["routing"]["local_asn"]
            or observed_spec.get("routerID") != peer["router_id"]
            or _bgp_peer_node_name(observed) != peer["node_name"]
        ):
            missing_peer_resources.append(peer["name"])
    observed_bfd_by_name = {
        item.get("metadata", {}).get("name"): item
        for item in bfd_profiles
        if isinstance(item.get("metadata"), dict)
    }
    missing_bfd_profiles: list[str] = []
    for peer in peers:
        if not peer["bfd_enabled"]:
            continue
        profile_name = f"{peer['name']}-bfd"
        profile = observed_bfd_by_name.get(profile_name)
        profile_spec = profile.get("spec", {}) if isinstance(profile, dict) else {}
        if (
            not isinstance(profile_spec, dict)
            or profile_spec.get("transmitInterval") != 300
            or profile_spec.get("receiveInterval") != 300
            or profile_spec.get("detectMultiplier") != 3
        ):
            missing_bfd_profiles.append(profile_name)
    expected_pool = "external-data-vip"
    matching_pool = next(
        (
            item
            for item in pools
            if isinstance(item.get("metadata"), dict)
            and item["metadata"].get("name") == expected_pool
            and isinstance(item.get("spec"), dict)
            and item["spec"].get("addresses") == [business.get("service_pool")]
            and item["spec"].get("autoAssign") is business.get("auto_assign")
        ),
        None,
    )
    pools_ready = matching_pool is not None if business.get("service_pool") else True
    expected_peer_names_ordered = [peer["name"] for peer in peers]
    matching_advertisement = next(
        (
            item
            for item in advertisements
            if isinstance(item.get("metadata"), dict)
            and item["metadata"].get("name") == "external-data-bgp"
            and isinstance(item.get("spec"), dict)
            and item["spec"].get("ipAddressPools") == [expected_pool]
            and isinstance(item["spec"].get("peers"), list)
            and set(item["spec"].get("peers", [])) == set(expected_peer_names_ordered)
        ),
        None,
    )
    advertisements_ready = (
        matching_advertisement is not None
        if business.get("service_pool") and business.get("advertise")
        else True
    )
    frr_configs_ready = bool(frr_configs) if frr.get("enabled") and peers else True
    vip_advertisements_ready = not unadvertised_services
    calico_config_ready = True
    if plan.get("calico_bgp"):
        calico = plan["calico_bgp"]
        observed_default = next(
            (item for item in calico_bgp_configurations
             if item.get("metadata", {}).get("name") == "default"), None
        )
        observed_spec = (
            observed_default.get("spec", {})
            if isinstance(observed_default, dict)
            else {}
        )
        calico_config_ready = (
            observed_spec.get("asNumber") == calico["local_asn"]
            and observed_spec.get("nodeToNodeMeshEnabled") == (calico["mode"] == "node_mesh")
        )
        nodes_by_name = {
            item.get("metadata", {}).get("name"): item
            for item in calico_nodes if isinstance(item.get("metadata"), dict)
        }
        expected_cluster_id = next(
            (node["router_id"] for node in calico["nodes"]
             if node["name"] in calico["route_reflectors"]), None
        )
        for node in calico["nodes"]:
            observed = nodes_by_name.get(node["name"])
            observed_bgp = (
                observed.get("spec", {}).get("bgp", {})
                if isinstance(observed, dict)
                else {}
            )
            observed_metadata = observed.get("metadata", {}) if isinstance(observed, dict) else {}
            observed_labels = (
                observed_metadata.get("labels", {})
                if isinstance(observed_metadata, dict)
                else {}
            )
            is_reflector = node["name"] in calico["route_reflectors"]
            expected_role_label = "route-reflector" if is_reflector else node["role"]
            if (
                observed_bgp.get("ipv4Address") != f'{node["transport_ip"]}/32'
                or observed_labels.get("ai-agent-stack.io/calico-role") != expected_role_label
                or observed_labels.get("ai-agent-stack.io/managed-by") != "ai-agent-stack"
            ):
                calico_config_ready = False
                break
            if is_reflector and observed_bgp.get("routeReflectorClusterID") != expected_cluster_id:
                calico_config_ready = False
                break
        expected_calico_peers = {}
        if calico["mode"] == "route_reflector":
            expected_calico_peers = {
                "ai-agent-stack-calico-rr-clients": {
                    "nodeSelector": "ai-agent-stack.io/calico-role != 'route-reflector'",
                    "peerSelector": "ai-agent-stack.io/calico-role == 'route-reflector'",
                },
                "ai-agent-stack-calico-rr-mesh": {
                    "nodeSelector": "ai-agent-stack.io/calico-role == 'route-reflector'",
                    "peerSelector": "ai-agent-stack.io/calico-role == 'route-reflector'",
                },
            }
        observed_calico_peers = {
            item.get("metadata", {}).get("name"): item
            for item in calico_bgp_peers
            if isinstance(item.get("metadata"), dict)
            and isinstance(item.get("metadata", {}).get("labels"), dict)
            and item["metadata"]["labels"].get("ai-agent-stack.io/managed-by") == "ai-agent-stack"
        }
        for name, expected_peer_spec in expected_calico_peers.items():
            observed_peer = observed_calico_peers.get(name)
            observed_peer_spec = (
                observed_peer.get("spec", {}) if isinstance(observed_peer, dict) else {}
            )
            if any(
                observed_peer_spec.get(key) != value
                for key, value in expected_peer_spec.items()
            ):
                calico_config_ready = False
                break
            if observed_peer_spec.get("asNumber") != calico["local_asn"]:
                calico_config_ready = False
                break
    addon_ready = (
        pools_ready
        and not missing_peer_resources
        and not missing_bfd_profiles
        and advertisements_ready
        and frr_configs_ready
        and vip_advertisements_ready
        and calico_config_ready
    )
    bgp_verified = (
        bool(peers)
        and not missing_peers
        and not missing_bfd_sessions
        and not missing_peer_resources
        and not missing_bfd_profiles
        and frr_configs_ready
        and not bgp_error
    )
    return {
        "network_fabric_enabled": True,
        "network_fabric_mode": mode,
        "network_fabric_deployment_id": deployment_id,
        "network_fabric_change_approval_id": approval,
        "network_fabric_plan_sha256": plan_hash,
        "network_fabric_addons": {
            "metallb": {"enabled": True, "version": metallb["version"], "mode": metallb["mode"]},
            "frr_k8s": {"enabled": bool(frr.get("enabled")), "version": frr.get("version")},
            "ingress": {
                "enabled": bool(ingress.get("enabled")),
                "controller": ingress.get("controller"),
            },
        },
        "network_fabric_namespaces": {
            "metallb": metallb["namespace"],
            "frr_k8s": frr["namespace"],
        },
        "network_fabric_pools": [
            {
                "name": item.get("metadata", {}).get("name"),
                "addresses": item.get("spec", {}).get("addresses"),
                "auto_assign": item.get("spec", {}).get("autoAssign"),
            }
            for item in pools
        ],
        "network_fabric_bgp_peers": [
            {
                "name": item.get("metadata", {}).get("name"),
                "node_name": _bgp_peer_node_name(item),
                "peer_address": item.get("spec", {}).get("peerAddress"),
                "peer_asn": item.get("spec", {}).get("peerASN"),
                "router_id": item.get("spec", {}).get("routerID"),
            }
            for item in bgp_peers
        ],
        "network_fabric_missing_bgp_peer_resources": missing_peer_resources,
        "network_fabric_bfd_profiles": [
            item.get("metadata", {}).get("name") for item in bfd_profiles
        ],
        "network_fabric_missing_bfd_profiles": missing_bfd_profiles,
        "network_fabric_missing_bfd_sessions": missing_bfd_sessions,
        "network_fabric_frr_node_states": frr_node_state_evidence,
        "network_fabric_unadvertised_load_balancer_services": unadvertised_services,
        "network_fabric_load_balancer_services": load_balancer_services,
        "network_fabric_load_balancer_pending_services": [
            f"{item['namespace']}/{item['name']}"
            for item in load_balancer_services
            if item["pending"]
        ],
        "network_fabric_advertisements": [
            item.get("metadata", {}).get("name") for item in advertisements
        ],
        "network_fabric_frr_configurations": [
            item.get("metadata", {}).get("name") for item in frr_configs
        ],
        "network_fabric_calico_bgp": {
            "enabled": bool(plan.get("calico_bgp")),
            "mode": plan.get("calico_bgp", {}).get("mode") if plan.get("calico_bgp") else None,
            "local_asn": (
                plan.get("calico_bgp", {}).get("local_asn")
                if plan.get("calico_bgp") else None
            ),
            "ready": calico_config_ready,
            "nodes": sorted(
                item.get("metadata", {}).get("name") for item in calico_nodes
                if isinstance(item.get("metadata"), dict)
            ),
            "peers": sorted(
                item.get("metadata", {}).get("name") for item in calico_bgp_peers
                if isinstance(item.get("metadata"), dict)
                and item.get("metadata", {}).get("labels", {}).get(
                    "ai-agent-stack.io/managed-by"
                ) == "ai-agent-stack"
            ),
        },
        "bgp_sessions": sessions,
        "bgp_preflight": preflight,
        "bgp_observation_error": bgp_error,
        "bgp_missing_peers": missing_peers,
        "bgp_verified": bgp_verified,
        "network_fabric_addon_ready": addon_ready,
        "network_fabric_deployment_gate_ready": addon_ready and bgp_verified,
        "switch_bgp_config": {
            "vendor": plan["switch_bgp"]["vendor"],
            "text": render_switch_bgp_config(plan) if plan["switch_bgp"].get("enabled") else "",
        },
        "side_effects": side_effects,
    }
