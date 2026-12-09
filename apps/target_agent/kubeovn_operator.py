"""Install Kube-OVN into the Metal3 target cluster.

Kube-OVN is a cluster addon: its 20 CRDs, ``ovn-central``, ``ovs-ovn``,
``kube-ovn-controller`` and ``kube-ovn-cni`` must run before a VPC or Subnet
can be created. This module applies the vendored offline manifest, labels the
control-plane nodes the way the upstream installer does, fills the OVN DB node
addresses from the live cluster and waits for the network workloads to be
ready. ``target.kubeovn.create_vpc`` and ``create_subnet`` then work against
the installed CRDs.
"""

from __future__ import annotations

import json
import os
import tempfile
import time
from collections.abc import Callable
from pathlib import Path
from typing import Any

import yaml

FIELD_MANAGER = "ai-agent-target-kube-ovn"
DEFAULT_MANIFEST_DIR = Path("/opt/addons/kube-ovn")
REPO_MANIFEST_DIR = Path(__file__).resolve().parents[2] / "deploy/offline/addons/kube-ovn"
MAX_MANIFEST_BYTES = 8 * 1024 * 1024
NAMESPACE = "kube-system"
NODE_IPS_PLACEHOLDER = "__KUBE_OVN_NODE_IPS__"
REQUIRED_CRDS = (
    "vpcs.kubeovn.io",
    "subnets.kubeovn.io",
    "ips.kubeovn.io",
)
REQUIRED_DEPLOYMENTS = ("ovn-central", "kube-ovn-controller")
REQUIRED_DAEMONSETS = ("ovs-ovn", "kube-ovn-cni")
TUNNEL_TYPES = ("geneve", "vxlan")
DEFAULT_TUNNEL_TYPE = "geneve"


class KubeOvnOperatorError(ValueError):
    def __init__(self, code: str, side_effects: bool = False) -> None:
        super().__init__(code)
        self.code = code
        self.side_effects = side_effects


def _manifest_directory(environ: dict[str, str] | None = None) -> Path:
    env = os.environ if environ is None else environ
    configured = env.get("KUBE_OVN_MANIFEST_DIR")
    if configured:
        return Path(configured)
    if DEFAULT_MANIFEST_DIR.is_dir():
        return DEFAULT_MANIFEST_DIR
    return REPO_MANIFEST_DIR


def _load_manifest(
    supplied: Any = None,
    *,
    environ: dict[str, str] | None = None,
) -> list[dict[str, Any]]:
    if supplied is not None:
        if isinstance(supplied, dict):
            docs = [supplied]
        elif isinstance(supplied, list) and all(isinstance(item, dict) for item in supplied):
            docs = supplied
        elif isinstance(supplied, str):
            try:
                docs = [
                    item
                    for item in yaml.safe_load_all(supplied)
                    if isinstance(item, dict) and item
                ]
            except (ValueError, yaml.YAMLError) as exc:
                raise KubeOvnOperatorError("KUBE_OVN_MANIFEST_INVALID") from exc
        else:
            raise KubeOvnOperatorError("KUBE_OVN_MANIFEST_INVALID")
    else:
        path = _manifest_directory(environ) / "install.yaml"
        if not path.is_file():
            raise KubeOvnOperatorError("KUBE_OVN_MANIFEST_MISSING")
        if path.stat().st_size > MAX_MANIFEST_BYTES:
            raise KubeOvnOperatorError("KUBE_OVN_MANIFEST_TOO_LARGE")
        try:
            docs = [
                item
                for item in yaml.safe_load_all(path.read_text(encoding="utf-8"))
                if isinstance(item, dict) and item
            ]
        except (OSError, ValueError, yaml.YAMLError) as exc:
            raise KubeOvnOperatorError("KUBE_OVN_MANIFEST_INVALID") from exc
    if not docs:
        raise KubeOvnOperatorError("KUBE_OVN_MANIFEST_EMPTY")
    return docs


def _invoke(
    runner: Callable[..., dict[str, Any]],
    arguments: list[str],
    timeout: int,
) -> dict[str, Any]:
    result = runner(arguments, timeout=timeout, max_output_bytes=MAX_MANIFEST_BYTES)
    if not isinstance(result, dict) or result.get("available") is not True:
        raise KubeOvnOperatorError("KUBE_OVN_API_UNAVAILABLE")
    if result.get("returncode") != 0:
        raise KubeOvnOperatorError("KUBE_OVN_OPERATION_FAILED")
    return result


def _apply_documents(
    documents: list[dict[str, Any]],
    runner: Callable[..., dict[str, Any]],
    lease_lost_event: Any,
) -> None:
    serialized = yaml.safe_dump_all(documents, sort_keys=False)
    with tempfile.NamedTemporaryFile(
        mode="w", suffix=".yaml", prefix="kube-ovn-", delete=False, encoding="utf-8"
    ) as handle:
        handle.write(serialized)
        path = Path(handle.name)
    try:
        os.chmod(path, 0o600)
        args = [
            "apply",
            "--server-side",
            f"--field-manager={FIELD_MANAGER}",
            "-f",
            str(path),
        ]
        if lease_lost_event is not None and lease_lost_event.is_set():
            raise KubeOvnOperatorError("KUBE_OVN_LEASE_LOST", True)
        _invoke(runner, args, 180)
    finally:
        path.unlink(missing_ok=True)


def _wait_crd(runner: Callable[..., dict[str, Any]], name: str) -> None:
    _invoke(
        runner,
        [
            "wait",
            f"crd/{name}",
            "--for=condition=Established",
            "--timeout=180s",
        ],
        200,
    )


def _wait_deployment(runner: Callable[..., dict[str, Any]], name: str) -> None:
    document_result = _invoke(
        runner,
        [
            "get",
            "deployment",
            name,
            "--namespace",
            NAMESPACE,
            "-o",
            "json",
        ],
        60,
    )
    try:
        document = json.loads(document_result.get("stdout") or "")
    except (TypeError, ValueError) as exc:
        raise KubeOvnOperatorError("KUBE_OVN_DEPLOYMENT_JSON_INVALID") from exc
    status = document.get("status") if isinstance(document, dict) else None
    if not isinstance(status, dict):
        raise KubeOvnOperatorError("KUBE_OVN_DEPLOYMENT_NOT_READY")
    ready = status.get("readyReplicas", 0)
    desired = document.get("spec", {}).get("replicas", 1)
    if (
        isinstance(ready, int)
        and not isinstance(ready, bool)
        and isinstance(desired, int)
        and ready >= desired
        and desired > 0
    ):
        return
    raise KubeOvnOperatorError("KUBE_OVN_DEPLOYMENT_NOT_READY")


def _wait_daemonset(runner: Callable[..., dict[str, Any]], name: str) -> None:
    result = _invoke(
        runner,
        [
            "get",
            "daemonset",
            name,
            "--namespace",
            NAMESPACE,
            "-o",
            "json",
        ],
        60,
    )
    try:
        document = json.loads(result.get("stdout") or "")
    except (TypeError, ValueError) as exc:
        raise KubeOvnOperatorError("KUBE_OVN_DAEMONSET_JSON_INVALID") from exc
    status = document.get("status") if isinstance(document, dict) else None
    if not isinstance(status, dict):
        raise KubeOvnOperatorError("KUBE_OVN_DAEMONSET_NOT_READY")
    desired = status.get("desiredNumberScheduled", 0)
    ready = status.get("numberReady", 0)
    if (
        isinstance(desired, int)
        and not isinstance(desired, bool)
        and desired > 0
        and isinstance(ready, int)
        and ready >= desired
    ):
        return
    raise KubeOvnOperatorError("KUBE_OVN_DAEMONSET_NOT_READY")


def _ready(
    runner: Callable[..., dict[str, Any]],
    resource: str,
    name: str,
) -> bool:
    try:
        if resource == "deployment":
            _wait_deployment(runner, name)
        else:
            _wait_daemonset(runner, name)
    except KubeOvnOperatorError:
        return False
    return True


def _wait_workloads(
    runner: Callable[..., dict[str, Any]],
    lease_lost_event: Any,
    *,
    sleep: Callable[[float], None],
    monotonic: Callable[[], float],
    timeout_seconds: int,
) -> None:
    for resource, names in (
        ("deployment", REQUIRED_DEPLOYMENTS),
        ("daemonset", REQUIRED_DAEMONSETS),
    ):
        for name in names:
            deadline = monotonic() + timeout_seconds
            attempts = 0
            max_attempts = max(2, timeout_seconds // 5 + 2)
            delay = 5.0
            while monotonic() < deadline and attempts < max_attempts:
                attempts += 1
                if lease_lost_event is not None and lease_lost_event.is_set():
                    raise KubeOvnOperatorError("KUBE_OVN_LEASE_LOST", True)
                if _ready(runner, resource, name):
                    break
                sleep(delay)
                delay = min(delay * 1.5, 30.0)
            else:
                raise KubeOvnOperatorError(
                    f"KUBE_OVN_{resource.upper()}_READY_TIMEOUT", True
                )


def _label_control_plane(runner: Callable[..., dict[str, Any]], lease_lost_event: Any) -> None:
    for selector in ("node-role.kubernetes.io/control-plane", "node-role.kubernetes.io/master"):
        if lease_lost_event is not None and lease_lost_event.is_set():
            raise KubeOvnOperatorError("KUBE_OVN_LEASE_LOST", True)
        _invoke(
            runner,
            [
                "label",
                "nodes",
                "-l",
                selector,
                "kube-ovn/role=master",
                "--overwrite",
            ],
            60,
        )


def _node_ips(
    runner: Callable[..., dict[str, Any]],
    supplied: Any,
) -> str:
    if supplied is not None:
        if isinstance(supplied, str):
            values = [item.strip() for item in supplied.split(",") if item.strip()]
        elif isinstance(supplied, list) and all(isinstance(item, str) for item in supplied):
            values = [item.strip() for item in supplied if item.strip()]
        else:
            raise KubeOvnOperatorError("KUBE_OVN_NODE_IPS_INVALID")
        if not values:
            raise KubeOvnOperatorError("KUBE_OVN_NODE_IPS_INVALID")
        return ",".join(values)
    result = _invoke(runner, ["get", "nodes", "-o", "json"], 60)
    try:
        document = json.loads(result.get("stdout") or "")
    except (TypeError, ValueError) as exc:
        raise KubeOvnOperatorError("KUBE_OVN_NODES_JSON_INVALID") from exc
    masters: list[str] = []
    others: list[str] = []
    for item in document.get("items", []) if isinstance(document, dict) else []:
        if not isinstance(item, dict):
            continue
        labels = item.get("metadata", {}).get("labels", {})
        if not isinstance(labels, dict):
            labels = {}
        master = any(
            key in labels
            for key in ("node-role.kubernetes.io/control-plane", "node-role.kubernetes.io/master")
        )
        bucket = masters if master else others
        addresses = item.get("status", {}).get("addresses", [])
        for address in addresses if isinstance(addresses, list) else []:
            if isinstance(address, dict) and address.get("type") == "InternalIP":
                value = address.get("address")
                if isinstance(value, str) and value and value not in bucket:
                    bucket.append(value)
                break
    selected = masters or others
    if not selected:
        raise KubeOvnOperatorError("KUBE_OVN_NODE_IPS_MISSING")
    return ",".join(selected)


def _render_node_ips(value: Any, node_ips: str) -> Any:
    if isinstance(value, str):
        return node_ips if value == NODE_IPS_PLACEHOLDER else value
    if isinstance(value, list):
        return [_render_node_ips(item, node_ips) for item in value]
    if isinstance(value, dict):
        return {key: _render_node_ips(item, node_ips) for key, item in value.items()}
    return value


def _tunnel_type(
    configuration: dict[str, Any],
    environ: dict[str, str] | None,
) -> str:
    env = os.environ if environ is None else environ
    requested = configuration.get("tunnel_type")
    if requested is None:
        requested = env.get("KUBE_OVN_TUNNEL_TYPE", DEFAULT_TUNNEL_TYPE)
    if not isinstance(requested, str):
        raise KubeOvnOperatorError("KUBE_OVN_TUNNEL_TYPE_INVALID")
    value = requested.strip().lower()
    if value not in TUNNEL_TYPES:
        raise KubeOvnOperatorError("KUBE_OVN_TUNNEL_TYPE_INVALID")
    return value


def _containers(document: dict[str, Any]) -> list[dict[str, Any]]:
    containers = (
        document.get("spec", {})
        .get("template", {})
        .get("spec", {})
        .get("containers")
    )
    return containers if isinstance(containers, list) else []


def _replace_tunnel_arg(containers: list[dict[str, Any]], tunnel_type: str) -> bool:
    replaced = False
    for container in containers:
        args = container.get("args")
        if not isinstance(args, list):
            continue
        for index, arg in enumerate(args):
            if isinstance(arg, str) and arg.startswith("--network-type="):
                args[index] = f"--network-type={tunnel_type}"
                replaced = True
    return replaced


def _configure_tunnel_type(
    documents: list[dict[str, Any]], tunnel_type: str
) -> list[dict[str, Any]]:
    """Rewrite the three Kube-OVN tunnel settings before apply.

    Kube-OVN defaults to Geneve. VXLAN must be selected consistently in
    ``ovs-ovn`` (``TUNNEL_TYPE``), the controller and the CNI server, otherwise
    the control plane and the data plane create different tunnel interfaces.
    """

    if tunnel_type == DEFAULT_TUNNEL_TYPE:
        return documents
    ovs_ok = False
    controller_ok = False
    cni_ok = False
    for document in documents:
        name = document.get("metadata", {}).get("name")
        containers = _containers(document)
        if name == "ovs-ovn" and document.get("kind") == "DaemonSet":
            for container in containers:
                env = container.get("env")
                if not isinstance(env, list):
                    continue
                for item in env:
                    if (
                        isinstance(item, dict)
                        and item.get("name") == "TUNNEL_TYPE"
                    ):
                        item["value"] = tunnel_type
                        ovs_ok = True
        if name == "kube-ovn-controller" and document.get("kind") == "Deployment":
            controller_ok = _replace_tunnel_arg(containers, tunnel_type)
        if name == "kube-ovn-cni" and document.get("kind") == "DaemonSet":
            cni_ok = _replace_tunnel_arg(containers, tunnel_type)
    if not (ovs_ok and controller_ok and cni_ok):
        raise KubeOvnOperatorError("KUBE_OVN_TUNNEL_TYPE_UNSUPPORTED")
    return documents


def execute_kubeovn_operator(
    config: Any,
    *,
    runner: Callable[..., dict[str, Any]],
    manifest: Any = None,
    lease_lost_event: Any = None,
    environ: dict[str, str] | None = None,
    sleep: Callable[[float], None] = time.sleep,
    monotonic: Callable[[], float] = time.monotonic,
    timeout_seconds: int = 900,
) -> dict[str, Any]:
    """Deploy Kube-OVN and wait for its OVN and CNI workloads.

    ``config`` may be ``true`` or ``{"enabled": true, "node_ips": [...]}``.
    A disabled or missing value is a no-op.
    """

    if config is None or config is False:
        configuration: dict[str, Any] = {}
        enabled = False
    elif config is True:
        configuration = {}
        enabled = True
    elif isinstance(config, dict):
        enabled_value = config.get("enabled", True)
        if not isinstance(enabled_value, bool):
            raise KubeOvnOperatorError("KUBE_OVN_CONFIG_INVALID")
        configuration = config
        enabled = enabled_value
    else:
        raise KubeOvnOperatorError("KUBE_OVN_CONFIG_INVALID")
    if not enabled:
        return {
            "kubeovn_operator_enabled": False,
            "kubeovn_operator_installed": False,
            "kubeovn_operator_ready": False,
            "side_effects": False,
        }
    if (
        not isinstance(timeout_seconds, int)
        or isinstance(timeout_seconds, bool)
        or not 60 <= timeout_seconds <= 1800
    ):
        raise KubeOvnOperatorError("KUBE_OVN_TIMEOUT_INVALID")
    tunnel_type = _tunnel_type(configuration, environ)
    docs = _load_manifest(manifest, environ=environ)
    crds = [doc for doc in docs if doc.get("kind") == "CustomResourceDefinition"]
    rest = [doc for doc in docs if doc.get("kind") != "CustomResourceDefinition"]
    if not crds:
        raise KubeOvnOperatorError("KUBE_OVN_CRDS_MISSING")
    _apply_documents(crds, runner, lease_lost_event)
    for name in REQUIRED_CRDS:
        _wait_crd(runner, name)
    _label_control_plane(runner, lease_lost_event)
    node_ips = _node_ips(runner, configuration.get("node_ips"))
    rest = [_render_node_ips(doc, node_ips) for doc in rest]
    rest = _configure_tunnel_type(rest, tunnel_type)
    _apply_documents(rest, runner, lease_lost_event)
    _wait_workloads(
        runner,
        lease_lost_event,
        sleep=sleep,
        monotonic=monotonic,
        timeout_seconds=timeout_seconds,
    )
    return {
        "kubeovn_operator_enabled": True,
        "kubeovn_operator_installed": True,
        "kubeovn_operator_ready": True,
        "kubeovn_namespace": NAMESPACE,
        "kubeovn_tunnel_type": tunnel_type,
        "kubeovn_node_ips": node_ips,
        "kubeovn_crds": list(REQUIRED_CRDS),
        "kubeovn_workloads": [
            *REQUIRED_DEPLOYMENTS,
            *REQUIRED_DAEMONSETS,
        ],
        "side_effects": True,
    }
