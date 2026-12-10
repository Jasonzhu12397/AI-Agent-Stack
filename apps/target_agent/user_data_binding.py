"""Bind the rendered node user-data document to a Metal3 BareMetalHost.

Ironic reads ``BareMetalHost.spec.userData`` as a reference to a Secret whose
``userData`` key is handed to cloud-init in the config drive. This module turns
one project-owned document per host into that Secret and patches the BMH, so the
OS actually receives the account, time sources and first-boot assertions that
``target.os.user_data.render`` produced.

Writes are scoped by namespace and explicit BMH names. Each host is read first;
an already-bound host with the same document digest is skipped instead of
rewritten. The Secret name is deterministic, derived from the BMH name and a
hash suffix so it stays a valid DNS label even for a 63 character host.
"""

from __future__ import annotations

import base64
import hashlib
import json
import re
import tempfile
from collections.abc import Callable
from pathlib import Path
from typing import Any

from packages.agent_contracts.os_user_data import OsUserDataError, render_user_data

Runner = Callable[..., dict[str, Any]]

FIELD_MANAGER = "ai-agent-target-agent"
MANAGED_BY_LABEL = "ai-agent-stack.io/managed-by"
DIGEST_ANNOTATION = "ai-agent-stack.io/user-data-sha256"
MAX_HOSTS = 250
_NAME = re.compile(r"^[a-z0-9](?:[-a-z0-9]{0,61}[a-z0-9])?$")


class UserDataBindingError(ValueError):
    def __init__(self, code: str, side_effects: bool = False) -> None:
        super().__init__(code)
        self.code = code
        self.side_effects = side_effects


def _namespace(value: Any) -> str:
    if not isinstance(value, str) or len(value) > 63 or not _NAME.fullmatch(value):
        raise UserDataBindingError("USER_DATA_BINDING_NAMESPACE_INVALID")
    return value


def _hosts(value: Any) -> list[str]:
    if not isinstance(value, list) or not 1 <= len(value) <= MAX_HOSTS:
        raise UserDataBindingError("USER_DATA_BINDING_HOSTS_REQUIRED")
    names: list[str] = []
    for item in value:
        if not isinstance(item, str) or len(item) > 63 or not _NAME.fullmatch(item):
            raise UserDataBindingError("USER_DATA_BINDING_HOST_NAME_INVALID")
        if item not in names:
            names.append(item)
    return names


def _payload(value: Any) -> dict[str, Any]:
    if not isinstance(value, dict):
        raise UserDataBindingError("USER_DATA_BINDING_PAYLOAD_INVALID")
    return dict(value)


def secret_name(host: str) -> str:
    """Return the deterministic Secret name for one BMH (always <= 63 chars)."""

    suffix = hashlib.sha256(host.encode("utf-8")).hexdigest()[:8]
    return f"{host[:50]}-ud-{suffix}"


def _cluster_name(value: Any) -> str:
    if not isinstance(value, str) or len(value) > 63 or not _NAME.fullmatch(value):
        raise UserDataBindingError("USER_DATA_BINDING_CLUSTER_NAME_INVALID")
    return value


CONTROL_PLANE_LABEL = "cluster.x-k8s.io/control-plane"
ROLE_LABEL = "cluster.x-k8s.io/role"


def _is_control_plane_host(item: dict[str, Any]) -> bool:
    labels = item.get("metadata", {}).get("labels")
    if not isinstance(labels, dict):
        return False
    return CONTROL_PLANE_LABEL in labels or labels.get(ROLE_LABEL) == "control-plane"


def _hosts_from_cluster(
    runner: Runner,
    namespace: str,
    cluster: str,
    lease_lost_event: Any,
    host_role: str = "worker",
) -> list[str]:
    result = _kubectl(
        runner,
        [
            "get",
            "baremetalhosts.metal3.io",
            "--namespace",
            namespace,
            "-l",
            f"cluster.x-k8s.io/cluster-name={cluster}",
            "-o",
            "json",
        ],
        60,
        lease_lost_event,
    )
    if not result.get("available"):
        raise UserDataBindingError("USER_DATA_BINDING_CLUSTER_HOSTS_READ_FAILED")
    try:
        document = json.loads(result.get("stdout", ""))
    except ValueError as exc:
        raise UserDataBindingError("USER_DATA_BINDING_CLUSTER_HOSTS_JSON_INVALID") from exc
    items = document.get("items") if isinstance(document, dict) else None
    if not isinstance(items, list):
        raise UserDataBindingError("USER_DATA_BINDING_CLUSTER_HOSTS_JSON_INVALID")
    names = [
        item.get("metadata", {}).get("name")
        for item in items
        if isinstance(item, dict)
        and _is_control_plane_host(item) == (host_role == "control_plane")
    ]
    if not names:
        raise UserDataBindingError("USER_DATA_BINDING_NO_HOSTS_FOR_CLUSTER")
    return _hosts(names)


def _resolve_hosts(
    data: dict[str, Any],
    runner: Runner,
    namespace: str,
    lease_lost_event: Any,
) -> list[str]:
    explicit = data.get("bmh_names")
    if explicit not in (None, []):
        return _hosts(explicit)
    cluster = data.get("cluster_name")
    if cluster not in (None, ""):
        user_data = data.get("user_data")
        host_role = (
            user_data.get("host_role", "worker")
            if isinstance(user_data, dict)
            else "worker"
        )
        return _hosts_from_cluster(
            runner,
            namespace,
            _cluster_name(cluster),
            lease_lost_event,
            host_role=host_role,
        )
    raise UserDataBindingError("USER_DATA_BINDING_HOSTS_OR_CLUSTER_REQUIRED")


def _kubectl(
    runner: Runner,
    arguments: list[str],
    timeout: int,
    lease_lost_event: Any,
) -> dict[str, Any]:
    return runner(arguments, timeout=timeout, lease_lost_event=lease_lost_event)


def _read_host(
    runner: Runner,
    namespace: str,
    host: str,
    lease_lost_event: Any,
) -> dict[str, Any]:
    result = _kubectl(
        runner,
        ["get", "baremetalhosts.metal3.io", host, "--namespace", namespace, "-o", "json"],
        30,
        lease_lost_event,
    )
    if not result.get("available"):
        raise UserDataBindingError(
            f"USER_DATA_BINDING_HOST_READ_FAILED:{host}:{result.get('error', '')}".rstrip(":")
        )
    try:
        document = json.loads(result.get("stdout", ""))
    except ValueError as exc:
        raise UserDataBindingError(f"USER_DATA_BINDING_HOST_JSON_INVALID:{host}") from exc
    if not isinstance(document, dict) or document.get("kind") != "BareMetalHost":
        raise UserDataBindingError(f"USER_DATA_BINDING_HOST_JSON_INVALID:{host}")
    return document


def _read_secret(
    runner: Runner,
    namespace: str,
    name: str,
    lease_lost_event: Any,
) -> dict[str, Any] | None:
    result = _kubectl(
        runner,
        ["get", "secret", name, "--namespace", namespace, "-o", "json"],
        30,
        lease_lost_event,
    )
    if result.get("available"):
        try:
            document = json.loads(result.get("stdout", ""))
        except ValueError as exc:
            raise UserDataBindingError(f"USER_DATA_BINDING_SECRET_JSON_INVALID:{name}") from exc
        return document if isinstance(document, dict) else None
    message = str(result.get("stderr", "") or result.get("error", ""))
    if "NotFound" in message or "not found" in message.lower():
        return None
    raise UserDataBindingError(f"USER_DATA_BINDING_SECRET_READ_FAILED:{name}")


def _secret_document(
    namespace: str,
    name: str,
    content: str,
    digest: str,
    host: str,
) -> dict[str, Any]:
    return {
        "apiVersion": "v1",
        "kind": "Secret",
        "metadata": {
            "name": name,
            "namespace": namespace,
            "labels": {
                MANAGED_BY_LABEL: "target-agent",
                "ai-agent-stack.io/bmh": host,
            },
            "annotations": {DIGEST_ANNOTATION: digest},
        },
        "type": "Opaque",
        "data": {"userData": base64.b64encode(content.encode("utf-8")).decode("ascii")},
    }


def _existing_content(secret: dict[str, Any]) -> str:
    data = secret.get("data")
    if not isinstance(data, dict):
        return ""
    encoded = data.get("userData")
    if not isinstance(encoded, str):
        return ""
    try:
        return base64.b64decode(encoded).decode("utf-8")
    except (ValueError, UnicodeDecodeError):
        return ""


def _apply_secret(
    runner: Runner,
    namespace: str,
    document: dict[str, Any],
    lease_lost_event: Any,
) -> None:
    path: Path | None = None
    try:
        with tempfile.NamedTemporaryFile(
            mode="w", suffix=".json", encoding="utf-8", delete=False
        ) as handle:
            json.dump(document, handle, separators=(",", ":"))
            path = Path(handle.name)
        result = _kubectl(
            runner,
            [
                "apply",
                "--server-side",
                f"--field-manager={FIELD_MANAGER}",
                "-f",
                str(path),
            ],
            120,
            lease_lost_event,
        )
        if not result.get("available"):
            raise UserDataBindingError(
                f"USER_DATA_BINDING_SECRET_APPLY_FAILED:{document['metadata']['name']}"
            )
    finally:
        if path is not None:
            path.unlink(missing_ok=True)


def _patch_host(
    runner: Runner,
    namespace: str,
    host: str,
    secret: str,
    lease_lost_event: Any,
) -> None:
    body = json.dumps(
        {"spec": {"userData": {"name": secret, "namespace": namespace}}},
        separators=(",", ":"),
    )
    result = _kubectl(
        runner,
        [
            "patch",
            "baremetalhosts.metal3.io",
            host,
            "--namespace",
            namespace,
            "--type",
            "merge",
            "-p",
            body,
        ],
        60,
        lease_lost_event,
    )
    if not result.get("available"):
        raise UserDataBindingError(f"USER_DATA_BINDING_HOST_PATCH_FAILED:{host}")


def _reference(host_document: dict[str, Any]) -> tuple[str, str]:
    reference = host_document.get("spec", {}).get("userData")
    if not isinstance(reference, dict):
        return "", ""
    name = reference.get("name") if isinstance(reference.get("name"), str) else ""
    namespace = (
        reference.get("namespace") if isinstance(reference.get("namespace"), str) else ""
    )
    return name, namespace


def bind_user_data(
    payload: Any,
    runner: Runner,
    lease_lost_event: Any = None,
) -> dict[str, Any]:
    data = _payload(payload)
    namespace = _namespace(data.get("namespace") or data.get("target_namespace"))
    hosts = _resolve_hosts(data, runner, namespace, lease_lost_event)
    render_payload = _payload(data.get("user_data"))
    if data.get("network_profile") is not None:
        render_payload["network_profile"] = data["network_profile"]

    bound: list[dict[str, Any]] = []
    already_bound: list[str] = []
    side_effects = False
    for host in hosts:
        document = _read_host(runner, namespace, host, lease_lost_event)
        try:
            rendered = render_user_data({**render_payload, "hostname": host})
        except OsUserDataError as exc:
            raise UserDataBindingError(exc.code) from exc
        name = secret_name(host)
        digest = rendered["sha256"]
        existing = _read_secret(runner, namespace, name, lease_lost_event)
        current_name, current_namespace = _reference(document)
        if (
            existing is not None
            and _existing_content(existing) == rendered["content"]
            and current_name == name
            and current_namespace == namespace
        ):
            already_bound.append(host)
            bound.append(
                {
                    "bmh_name": host,
                    "secret_name": name,
                    "sha256": digest,
                    "changed": False,
                }
            )
            continue
        secret = _secret_document(namespace, name, rendered["content"], digest, host)
        _apply_secret(runner, namespace, secret, lease_lost_event)
        side_effects = True
        if current_name != name or current_namespace != namespace:
            _patch_host(runner, namespace, host, name, lease_lost_event)
            side_effects = True
        bound.append(
            {
                "bmh_name": host,
                "secret_name": name,
                "sha256": digest,
                "changed": True,
            }
        )
    return {
        "operation": "target.metal3.user_data.bind",
        "namespace": namespace,
        "bound": bound,
        "already_bound": already_bound,
        "side_effects": side_effects,
    }


def _desired_digest(data: dict[str, Any], host: str) -> str | None:
    render_payload = data.get("user_data")
    if render_payload is None:
        return None
    if not isinstance(render_payload, dict):
        raise UserDataBindingError("USER_DATA_BINDING_PAYLOAD_INVALID")
    try:
        return render_user_data({**render_payload, "hostname": host})["sha256"]
    except OsUserDataError as exc:
        raise UserDataBindingError(exc.code) from exc


def verify_user_data(
    payload: Any,
    runner: Runner,
    lease_lost_event: Any = None,
) -> dict[str, Any]:
    """Inspect the real BMH reference, Secret and document without writing."""

    data = _payload(payload)
    namespace = _namespace(data.get("namespace") or data.get("target_namespace"))
    hosts = _resolve_hosts(data, runner, namespace, lease_lost_event)
    rows: list[dict[str, Any]] = []
    for host in hosts:
        document = _read_host(runner, namespace, host, lease_lost_event)
        reference_name, reference_namespace = _reference(document)
        desired = _desired_digest(data, host)
        row: dict[str, Any] = {
            "bmh_name": host,
            "reference_name": reference_name,
            "reference_namespace": reference_namespace,
            "secret_name": reference_name,
            "sha256": None,
            "managed": False,
            "matches_desired": None,
        }
        if not reference_name:
            row["status"] = "missing"
            rows.append(row)
            continue
        secret = _read_secret(runner, namespace, reference_name, lease_lost_event)
        if secret is None:
            row["status"] = "secret_missing"
            rows.append(row)
            continue
        labels = secret.get("metadata", {}).get("labels", {})
        row["managed"] = isinstance(labels, dict) and labels.get(MANAGED_BY_LABEL) == "target-agent"
        content = _existing_content(secret)
        if not content.startswith("#cloud-config"):
            row["status"] = "invalid_document"
            rows.append(row)
            continue
        digest = hashlib.sha256(content.encode("utf-8")).hexdigest()
        row["sha256"] = digest
        if desired is not None:
            row["matches_desired"] = digest == desired
            row["status"] = "matches" if digest == desired else "drifted"
        else:
            row["status"] = "bound"
        rows.append(row)
    return {
        "operation": "target.metal3.user_data.verify",
        "namespace": namespace,
        "hosts": rows,
        "missing": [row["bmh_name"] for row in rows if row["status"] == "missing"],
        "drifted": [row["bmh_name"] for row in rows if row["status"] == "drifted"],
        "side_effects": False,
    }


def _clear_reference(
    runner: Runner,
    namespace: str,
    host: str,
    lease_lost_event: Any,
) -> None:
    result = _kubectl(
        runner,
        [
            "patch",
            "baremetalhosts.metal3.io",
            host,
            "--namespace",
            namespace,
            "--type",
            "merge",
            "-p",
            '{"spec":{"userData":null}}',
        ],
        60,
        lease_lost_event,
    )
    if not result.get("available"):
        raise UserDataBindingError(f"USER_DATA_BINDING_HOST_PATCH_FAILED:{host}")


def _delete_secret(
    runner: Runner,
    namespace: str,
    name: str,
    lease_lost_event: Any,
) -> None:
    result = _kubectl(
        runner,
        [
            "delete",
            "secret",
            name,
            "--namespace",
            namespace,
            "--ignore-not-found=true",
        ],
        60,
        lease_lost_event,
    )
    if not result.get("available"):
        raise UserDataBindingError(f"USER_DATA_BINDING_SECRET_DELETE_FAILED:{name}")


def unbind_user_data(
    payload: Any,
    runner: Runner,
    lease_lost_event: Any = None,
) -> dict[str, Any]:
    """Remove the reference and the managed Secret for explicit hosts only."""

    data = _payload(payload)
    namespace = _namespace(data.get("namespace") or data.get("target_namespace"))
    hosts = _resolve_hosts(data, runner, namespace, lease_lost_event)
    rows: list[dict[str, Any]] = []
    side_effects = False
    for host in hosts:
        document = _read_host(runner, namespace, host, lease_lost_event)
        reference_name, reference_namespace = _reference(document)
        if not reference_name:
            rows.append({"bmh_name": host, "secret_name": "", "changed": False})
            continue
        if reference_namespace and reference_namespace != namespace:
            raise UserDataBindingError(
                f"USER_DATA_BINDING_SECRET_NOT_MANAGED:{reference_name}"
            )
        secret = _read_secret(runner, namespace, reference_name, lease_lost_event)
        labels = secret.get("metadata", {}).get("labels", {}) if secret else {}
        managed = isinstance(labels, dict) and labels.get(MANAGED_BY_LABEL) == "target-agent"
        if secret is not None and not managed:
            raise UserDataBindingError(
                f"USER_DATA_BINDING_SECRET_NOT_MANAGED:{reference_name}"
            )
        _clear_reference(runner, namespace, host, lease_lost_event)
        side_effects = True
        if secret is not None:
            _delete_secret(runner, namespace, reference_name, lease_lost_event)
        rows.append(
            {
                "bmh_name": host,
                "secret_name": reference_name,
                "secret_namespace": reference_namespace or namespace,
                "changed": True,
            }
        )
    return {
        "operation": "target.metal3.user_data.unbind",
        "namespace": namespace,
        "hosts": rows,
        "side_effects": side_effects,
    }
