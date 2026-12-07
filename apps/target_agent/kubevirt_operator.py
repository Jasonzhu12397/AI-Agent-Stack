"""Install KubeVirt into the Metal3 target cluster.

KubeVirt is a cluster addon, not a per-VM side effect: the operator CRDs,
``virt-operator`` Deployment, the ``KubeVirt`` custom resource and the
``virt-api``/``virt-controller``/``virt-handler`` workloads must exist before
any ``VirtualMachine`` can run. This module deploys that stack with the same
server-side apply and readiness gates used for the SR-IOV operator.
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

FIELD_MANAGER = "ai-agent-target-kubevirt-operator"
DEFAULT_MANIFEST_DIR = Path("/opt/addons/kubevirt")
REPO_MANIFEST_DIR = Path(__file__).resolve().parents[2] / "deploy/offline/addons/kubevirt"
MAX_MANIFEST_BYTES = 8 * 1024 * 1024
OPERATOR_NAMESPACE = "kubevirt"
OPERATOR_DEPLOYMENT = "virt-operator"
KUBEVIRT_CRD = "kubevirt.kubevirt.io"
KUBEVIRT_CR_NAME = "kubevirt"


class KubeVirtOperatorError(ValueError):
    def __init__(self, code: str, side_effects: bool = False) -> None:
        super().__init__(code)
        self.code = code
        self.side_effects = side_effects


def _manifest_directory(environ: dict[str, str] | None = None) -> Path:
    env = os.environ if environ is None else environ
    configured = env.get("KUBEVIRT_OPERATOR_MANIFEST_DIR")
    if configured:
        return Path(configured)
    if DEFAULT_MANIFEST_DIR.is_dir():
        return DEFAULT_MANIFEST_DIR
    return REPO_MANIFEST_DIR


def _documents(
    supplied: Any,
    *,
    filename: str,
    missing_code: str,
    invalid_code: str,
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
                raise KubeVirtOperatorError(invalid_code) from exc
        else:
            raise KubeVirtOperatorError(invalid_code)
    else:
        path = _manifest_directory(environ) / filename
        if not path.is_file():
            raise KubeVirtOperatorError(missing_code)
        if path.stat().st_size > MAX_MANIFEST_BYTES:
            raise KubeVirtOperatorError(invalid_code)
        try:
            docs = [
                item
                for item in yaml.safe_load_all(path.read_text(encoding="utf-8"))
                if isinstance(item, dict) and item
            ]
        except (OSError, ValueError, yaml.YAMLError) as exc:
            raise KubeVirtOperatorError(invalid_code) from exc
    if not docs:
        raise KubeVirtOperatorError(invalid_code)
    return docs


def _invoke(
    runner: Callable[..., dict[str, Any]],
    arguments: list[str],
    timeout: int,
) -> dict[str, Any]:
    result = runner(arguments, timeout=timeout, max_output_bytes=MAX_MANIFEST_BYTES)
    if not isinstance(result, dict):
        raise KubeVirtOperatorError("KUBEVIRT_OPERATOR_API_UNAVAILABLE")
    if result.get("error") == "COMMAND_LEASE_LOST":
        raise KubeVirtOperatorError("KUBEVIRT_OPERATOR_LEASE_LOST", True)
    returncode = result.get("returncode")
    if isinstance(returncode, int) and returncode != 0:
        stderr = str(result.get("stderr") or "").lower()
        if "notfound" in stderr or "not found" in stderr:
            raise KubeVirtOperatorError("KUBEVIRT_OPERATOR_RESOURCE_NOT_READY")
        raise KubeVirtOperatorError("KUBEVIRT_OPERATOR_OPERATION_FAILED", True)
    if result.get("available") is not True:
        raise KubeVirtOperatorError("KUBEVIRT_OPERATOR_API_UNAVAILABLE")
    return result


def _apply_documents(
    documents: list[dict[str, Any]],
    runner: Callable[..., dict[str, Any]],
    lease_lost_event: Any,
) -> None:
    serialized = yaml.safe_dump_all(documents, sort_keys=False)
    with tempfile.NamedTemporaryFile(
        mode="w", suffix=".yaml", prefix="kubevirt-", delete=False, encoding="utf-8"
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
            raise KubeVirtOperatorError("KUBEVIRT_OPERATOR_LEASE_LOST", True)
        _invoke(runner, args, 180)
    finally:
        path.unlink(missing_ok=True)


def _wait_crd(runner: Callable[..., dict[str, Any]]) -> None:
    _invoke(
        runner,
        [
            "wait",
            f"crd/{KUBEVIRT_CRD}",
            "--for=condition=Established",
            "--timeout=180s",
        ],
        200,
    )


def _object_json(
    runner: Callable[..., dict[str, Any]],
    arguments: list[str],
    invalid_code: str,
) -> dict[str, Any]:
    try:
        result = _invoke(runner, arguments, 60)
    except KubeVirtOperatorError as exc:
        # A resource that the operator has not created yet is a readiness
        # condition, not a hard failure: the caller's wait loop retries it.
        if exc.code == "KUBEVIRT_OPERATOR_RESOURCE_NOT_READY":
            return {}
        raise
    try:
        document = json.loads(result.get("stdout") or "")
    except (TypeError, ValueError) as exc:
        raise KubeVirtOperatorError(invalid_code) from exc
    return document if isinstance(document, dict) else {}


def _deployment_ready(runner: Callable[..., dict[str, Any]]) -> bool:
    document = _object_json(
        runner,
        [
            "get",
            "deployment",
            OPERATOR_DEPLOYMENT,
            "--namespace",
            OPERATOR_NAMESPACE,
            "-o",
            "json",
        ],
        "KUBEVIRT_OPERATOR_DEPLOYMENT_JSON_INVALID",
    )
    status = document.get("status")
    if not isinstance(status, dict):
        return False
    ready = status.get("readyReplicas", 0)
    desired = document.get("spec", {}).get("replicas", 1)
    return (
        isinstance(ready, int)
        and not isinstance(ready, bool)
        and isinstance(desired, int)
        and ready >= desired
        and desired > 0
    )


def _kubevirt_phase(runner: Callable[..., dict[str, Any]]) -> str:
    document = _object_json(
        runner,
        [
            "get",
            "kubevirt",
            KUBEVIRT_CR_NAME,
            "--namespace",
            OPERATOR_NAMESPACE,
            "-o",
            "json",
        ],
        "KUBEVIRT_CR_JSON_INVALID",
    )
    status = document.get("status")
    phase = status.get("phase") if isinstance(status, dict) else None
    return phase if isinstance(phase, str) else ""


def _wait(
    runner: Callable[..., dict[str, Any]],
    lease_lost_event: Any,
    *,
    ready: Callable[[], bool],
    timeout_code: str,
    timeout_seconds: int,
    sleep: Callable[[float], None],
    monotonic: Callable[[], float],
) -> None:
    deadline = monotonic() + timeout_seconds
    attempts = 0
    max_attempts = max(2, timeout_seconds // 5 + 2)
    delay = 5.0
    while monotonic() < deadline and attempts < max_attempts:
        attempts += 1
        if lease_lost_event is not None and lease_lost_event.is_set():
            raise KubeVirtOperatorError("KUBEVIRT_OPERATOR_LEASE_LOST", True)
        if ready():
            return
        sleep(delay)
        delay = min(delay * 1.5, 30.0)
    raise KubeVirtOperatorError(timeout_code, True)


def _configuration(value: Any) -> dict[str, Any] | bool:
    if value is None or value is False:
        return False
    if value is True:
        return {}
    if not isinstance(value, dict):
        raise KubeVirtOperatorError("KUBEVIRT_OPERATOR_CONFIG_INVALID")
    enabled = value.get("enabled", True)
    if not isinstance(enabled, bool):
        raise KubeVirtOperatorError("KUBEVIRT_OPERATOR_CONFIG_INVALID")
    return value if enabled else False


def execute_kubevirt_operator(
    config: Any,
    *,
    runner: Callable[..., dict[str, Any]],
    manifest: Any = None,
    custom_resource: Any = None,
    lease_lost_event: Any = None,
    environ: dict[str, str] | None = None,
    sleep: Callable[[float], None] = time.sleep,
    monotonic: Callable[[], float] = time.monotonic,
    timeout_seconds: int = 900,
) -> dict[str, Any]:
    """Deploy KubeVirt and wait for the CR phase ``Deployed``.

    ``config`` may be ``true`` or ``{"enabled": true}``. A disabled or missing
    value is a no-op so a cluster without virtualization stays untouched.
    """

    configuration = _configuration(config)
    if configuration is False:
        return {
            "kubevirt_operator_enabled": False,
            "kubevirt_operator_installed": False,
            "kubevirt_operator_ready": False,
            "side_effects": False,
        }
    if (
        not isinstance(timeout_seconds, int)
        or isinstance(timeout_seconds, bool)
        or not 60 <= timeout_seconds <= 1800
    ):
        raise KubeVirtOperatorError("KUBEVIRT_OPERATOR_TIMEOUT_INVALID")
    docs = _documents(
        manifest,
        filename="operator.yaml",
        missing_code="KUBEVIRT_OPERATOR_MANIFEST_MISSING",
        invalid_code="KUBEVIRT_OPERATOR_MANIFEST_INVALID",
        environ=environ,
    )
    cr_docs = _documents(
        custom_resource,
        filename="kubevirt-cr.yaml",
        missing_code="KUBEVIRT_OPERATOR_CR_MANIFEST_MISSING",
        invalid_code="KUBEVIRT_OPERATOR_CR_MANIFEST_INVALID",
        environ=environ,
    )
    crds = [doc for doc in docs if doc.get("kind") == "CustomResourceDefinition"]
    rest = [doc for doc in docs if doc.get("kind") != "CustomResourceDefinition"]
    if not crds:
        raise KubeVirtOperatorError("KUBEVIRT_OPERATOR_CRDS_MISSING")
    _apply_documents(crds, runner, lease_lost_event)
    _wait_crd(runner)
    _apply_documents(rest, runner, lease_lost_event)
    _wait(
        runner,
        lease_lost_event,
        ready=lambda: _deployment_ready(runner),
        timeout_code="KUBEVIRT_OPERATOR_READY_TIMEOUT",
        timeout_seconds=timeout_seconds,
        sleep=sleep,
        monotonic=monotonic,
    )
    _apply_documents(cr_docs, runner, lease_lost_event)
    _wait(
        runner,
        lease_lost_event,
        ready=lambda: _kubevirt_phase(runner) == "Deployed",
        timeout_code="KUBEVIRT_CR_READY_TIMEOUT",
        timeout_seconds=timeout_seconds,
        sleep=sleep,
        monotonic=monotonic,
    )
    return {
        "kubevirt_operator_enabled": True,
        "kubevirt_operator_installed": True,
        "kubevirt_operator_ready": True,
        "kubevirt_operator_namespace": OPERATOR_NAMESPACE,
        "kubevirt_operator_deployment": OPERATOR_DEPLOYMENT,
        "kubevirt_cr": KUBEVIRT_CR_NAME,
        "kubevirt_phase": "Deployed",
        "side_effects": True,
    }
