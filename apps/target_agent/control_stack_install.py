"""Install the target Kubernetes control stack from vendored manifests.

The target cluster needs cert-manager, the Cluster API providers, Metal3 and
Kyverno before it can manage machines or admit policies. This module applies
the vendored release manifests in dependency order, verifies every controller
Deployment becomes ready, and skips components that are already healthy so a
retry or a partially installed cluster converges instead of reinstalling.
"""

from __future__ import annotations

import json
import time
from dataclasses import dataclass
from pathlib import Path
from typing import Any

import yaml

from packages.agent_contracts.kustomize_vars import KustomizeVarError, expand_kustomize_vars

from .kubectl_runner import run_kubectl

DEFAULT_MANIFEST_DIR = Path("/opt/addons/control-stack")
MAX_MANIFEST_BYTES = 8 * 1024 * 1024
FIELD_MANAGER = "ai-agent-target-agent-control-stack"
DEFAULT_TIMEOUT_SECONDS = 1800


class ControlStackInstallError(ValueError):
    """A control-stack component cannot be applied or observed safely."""

    def __init__(self, code: str, side_effects: bool = False) -> None:
        super().__init__(code)
        self.code = code
        self.side_effects = side_effects


@dataclass(frozen=True)
class ControlStackComponent:
    name: str
    deployments: tuple[tuple[str, str], ...]


_COMPONENTS: tuple[ControlStackComponent, ...] = (
    ControlStackComponent(
        "cert-manager",
        (
            ("cert-manager", "cert-manager"),
            ("cert-manager-cainjector", "cert-manager"),
            ("cert-manager-webhook", "cert-manager"),
        ),
    ),
    ControlStackComponent("ipam", (("ipam-controller-manager", "metal3-ipam-system"),)),
    ControlStackComponent("capi-core", (("capi-controller-manager", "capi-system"),)),
    ControlStackComponent(
        "capi-bootstrap",
        (("capi-kubeadm-bootstrap-controller-manager", "capi-kubeadm-bootstrap-system"),),
    ),
    ControlStackComponent(
        "capi-control-plane",
        (("capi-kubeadm-control-plane-controller-manager", "capi-kubeadm-control-plane-system"),),
    ),
    ControlStackComponent(
        "baremetal-operator",
        (("baremetal-operator-controller-manager", "baremetal-operator-system"),),
    ),
    ControlStackComponent(
        "ironic",
        (("ironic-standalone-operator-controller-manager", "ironic-standalone-operator-system"),),
    ),
    ControlStackComponent("capm3", (("capm3-controller-manager", "capm3-system"),)),
    ControlStackComponent(
        "kyverno",
        (
            ("kyverno-admission-controller", "kyverno"),
            ("kyverno-background-controller", "kyverno"),
            ("kyverno-cleanup-controller", "kyverno"),
            ("kyverno-reports-controller", "kyverno"),
        ),
    ),
)

_COMPONENT_BY_NAME = {component.name: component for component in _COMPONENTS}


def _plan(payload: dict[str, Any]) -> list[ControlStackComponent]:
    requested = payload.get("components")
    if requested is None:
        return list(_COMPONENTS)
    if not isinstance(requested, list) or not requested:
        raise ControlStackInstallError("CONTROL_STACK_COMPONENTS_INVALID")
    if len(set(requested)) != len(requested):
        raise ControlStackInstallError("CONTROL_STACK_COMPONENTS_DUPLICATED")
    for name in requested:
        if not isinstance(name, str) or name not in _COMPONENT_BY_NAME:
            raise ControlStackInstallError("CONTROL_STACK_COMPONENT_UNKNOWN")
    return [component for component in _COMPONENTS if component.name in requested]


def _manifest_path(name: str, directory: Path) -> Path:
    if "/" in name or ".." in name:
        raise ControlStackInstallError("CONTROL_STACK_MANIFEST_NAME_INVALID")
    path = directory / f"{name}.yaml"
    if not path.is_file():
        raise ControlStackInstallError("CONTROL_STACK_MANIFEST_MISSING")
    if path.stat().st_size > MAX_MANIFEST_BYTES:
        raise ControlStackInstallError("CONTROL_STACK_MANIFEST_TOO_LARGE")
    return path


def _load_manifests(path: Path) -> list[dict[str, Any]]:
    try:
        text = expand_kustomize_vars(path.read_text(encoding="utf-8"))
    except OSError as exc:
        raise ControlStackInstallError("CONTROL_STACK_MANIFEST_INVALID") from exc
    except KustomizeVarError as exc:
        raise ControlStackInstallError(exc.code) from exc
    try:
        documents = [item for item in yaml.safe_load_all(text) if isinstance(item, dict) and item]
    except (ValueError, yaml.YAMLError) as exc:
        raise ControlStackInstallError("CONTROL_STACK_MANIFEST_INVALID") from exc
    if not documents:
        raise ControlStackInstallError("CONTROL_STACK_MANIFEST_EMPTY")
    return documents


def _deployment_ready(name: str, namespace: str) -> dict[str, Any]:
    result = run_kubectl(
        ["get", "deployment", name, "-n", namespace, "-o", "json"],
        timeout=30,
        max_output_bytes=1024 * 1024,
    )
    if not result.get("available"):
        return {"name": name, "namespace": namespace, "ready": False, "error": result.get("error")}
    try:
        document = json.loads(result.get("stdout") or "{}")
    except ValueError:
        return {
            "name": name,
            "namespace": namespace,
            "ready": False,
            "error": "CONTROL_STACK_DEPLOYMENT_INVALID",
        }
    spec = document.get("spec") if isinstance(document, dict) else {}
    status = document.get("status") if isinstance(document, dict) else {}
    desired = spec.get("replicas", 1) if isinstance(spec, dict) else 1
    if not isinstance(desired, int) or isinstance(desired, bool) or desired < 1:
        desired = 1
    ready = status.get("readyReplicas", 0) if isinstance(status, dict) else 0
    available = status.get("availableReplicas", 0) if isinstance(status, dict) else 0
    if not isinstance(ready, int) or isinstance(ready, bool):
        ready = 0
    if not isinstance(available, int) or isinstance(available, bool):
        available = 0
    return {
        "name": name,
        "namespace": namespace,
        "ready": ready >= desired and available >= desired,
        "desired_replicas": desired,
        "ready_replicas": ready,
        "available_replicas": available,
    }


def _component_ready(component: ControlStackComponent) -> tuple[bool, list[dict[str, Any]]]:
    observations = [
        _deployment_ready(deployment, namespace)
        for deployment, namespace in component.deployments
    ]
    return all(item["ready"] for item in observations), observations


def _apply(path: Path, lease_lost_event: Any) -> dict[str, Any]:
    if lease_lost_event is not None and lease_lost_event.is_set():
        raise ControlStackInstallError("COMMAND_LEASE_LOST_BEFORE_CONTROL_STACK_APPLY")
    result = run_kubectl(
        [
            "apply",
            "--server-side",
            "--force-conflicts",
            f"--field-manager={FIELD_MANAGER}",
            "-f",
            str(path),
            "--output=name",
        ],
        timeout=300,
        max_output_bytes=MAX_MANIFEST_BYTES,
        lease_lost_event=lease_lost_event,
    )
    if not result.get("available"):
        return {"available": False, "error": result.get("error") or result.get("stderr")}
    return {"available": True, "output": result.get("stdout", "")[-8000:]}


def _wait_component(
    component: ControlStackComponent,
    *,
    sleep: Any,
    monotonic: Any,
    timeout_seconds: int,
) -> list[dict[str, Any]]:
    deadline = monotonic() + timeout_seconds
    delay = 5.0
    observations: list[dict[str, Any]] = []
    while monotonic() < deadline:
        ready, observations = _component_ready(component)
        if ready:
            return observations
        remaining = max(0.0, deadline - monotonic())
        sleep(min(delay, remaining))
        delay = min(delay * 1.5, 30.0)
    raise ControlStackInstallError("CONTROL_STACK_READY_TIMEOUT:" + component.name, True)


def install_control_stack(
    payload: dict[str, Any],
    *,
    directory: Path | None = None,
    sleep: Any = time.sleep,
    monotonic: Any = time.monotonic,
    lease_lost_event: Any = None,
    timeout_seconds: int = DEFAULT_TIMEOUT_SECONDS,
) -> dict[str, Any]:
    """Apply every planned component and wait for its controllers."""

    if (
        not isinstance(timeout_seconds, int)
        or isinstance(timeout_seconds, bool)
        or not 60 <= timeout_seconds <= 3600
    ):
        raise ControlStackInstallError("CONTROL_STACK_TIMEOUT_INVALID")
    plan = _plan(payload)
    base = directory or DEFAULT_MANIFEST_DIR
    evidence: list[dict[str, Any]] = []
    applied_any = False
    for component in plan:
        ready, before = _component_ready(component)
        if ready:
            evidence.append(
                {
                    "name": component.name,
                    "action": "already_ready",
                    "deployments": before,
                }
            )
            continue
        path = _manifest_path(component.name, base)
        _load_manifests(path)
        applied = _apply(path, lease_lost_event)
        if not applied["available"]:
            return {
                "available": False,
                "operation": "install_control_stack",
                "components": evidence,
                "stage": component.name,
                "error": applied.get("error"),
                "output": applied.get("output", ""),
            }
        applied_any = True
        observations = _wait_component(
            component,
            sleep=sleep,
            monotonic=monotonic,
            timeout_seconds=timeout_seconds,
        )
        evidence.append(
            {
                "name": component.name,
                "action": "applied",
                "deployments": observations,
            }
        )
    return {
        "available": True,
        "operation": "install_control_stack",
        "components": evidence,
        "side_effects": applied_any,
        "error": None,
        "output": "",
    }
