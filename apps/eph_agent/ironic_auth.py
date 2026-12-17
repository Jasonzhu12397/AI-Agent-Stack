"""Resolve Ironic API endpoint and credentials inside the EPH cluster.

The EPH Agent is the component that owns the bootstrap Ironic installation, but
it does not receive a static API token through its own credentials Secret. In a
Standalone Operator deployment the credentials live in the Secret named by the
Ironic CR's ``spec.apiCredentialsName``. Requiring an operator to copy those
credentials into a second Secret would create two sources of truth and a drift
window.

This resolver reads the CR, reads that Secret and discovers the Ironic service
inside the cluster. It never returns the username or password in command output.
"""

from __future__ import annotations

import base64
import binascii
import collections.abc
import hashlib
import ipaddress
import json
import os
import tempfile
from typing import Any

IRONIC_CR_NAMESPACE = "baremetal-operator-system"
IRONIC_CR_NAME = "ironic"
IRONIC_SERVICE_PORT = 6385


class IronicAuthError(ValueError):
    def __init__(self, code: str, detail: str = "") -> None:
        super().__init__(code)
        self.code = code
        self.detail = detail


def _run_json(runner: Any, arguments: list[str], code: str) -> dict[str, Any]:
    result = runner(arguments)
    if not isinstance(result, dict) or result.get("available") is not True:
        detail = str(result.get("error", "")) if isinstance(result, dict) else ""
        raise IronicAuthError(code, detail)
    if result.get("returncode") != 0:
        raise IronicAuthError(code)
    try:
        document = json.loads(result.get("stdout", ""))
    except (TypeError, ValueError) as exc:
        raise IronicAuthError(code) from exc
    if not isinstance(document, dict):
        raise IronicAuthError(code)
    return document


def _credentials_secret_name(runner: Any, namespace: str) -> str:
    cr = _run_json(
        runner,
        [
            "get",
            "ironics.ironic.metal3.io",
            IRONIC_CR_NAME,
            "--namespace",
            namespace,
            "-o",
            "json",
        ],
        "IRONIC_AUTH_CR_UNAVAILABLE",
    )
    name = cr.get("spec", {}).get("apiCredentialsName")
    if (
        not isinstance(name, str)
        or not name
        or len(name) > 253
        or name != name.lower()
        or "/" in name
    ):
        raise IronicAuthError("IRONIC_AUTH_SECRET_NAME_INVALID")
    return name


def _decode_secret_value(value: Any, field: str) -> str:
    if not isinstance(value, str) or not value:
        raise IronicAuthError(f"IRONIC_AUTH_SECRET_{field.upper()}_MISSING")
    try:
        decoded = base64.b64decode(value, validate=True).decode()
    except (binascii.Error, UnicodeDecodeError, ValueError) as exc:
        raise IronicAuthError(f"IRONIC_AUTH_SECRET_{field.upper()}_INVALID") from exc
    if not decoded or any(character in decoded for character in ("\r", "\n")):
        raise IronicAuthError(f"IRONIC_AUTH_SECRET_{field.upper()}_INVALID")
    return decoded


def _cluster_ca_bundle(runner: Any, namespace: str) -> str | None:
    """Materialise the Ironic CA certificate for the in-cluster endpoint.

    The ``ironic-cacert`` Secret lives in the Ironic namespace, which is not the
    Agent's namespace, so it cannot be mounted as a normal pod volume. Reading
    it through the API and writing only the public certificate to a private
    temporary file avoids copying the CA private key into the Agent.
    """

    try:
        secret = _run_json(
            runner,
            [
                "get",
                "secret",
                "ironic-cacert",
                "--namespace",
                namespace,
                "-o",
                "json",
            ],
            "IRONIC_AUTH_CA_UNAVAILABLE",
        )
    except IronicAuthError as exc:
        if exc.code == "IRONIC_AUTH_CA_UNAVAILABLE":
            return None
        raise
    data = secret.get("data")
    value = data.get("tls.crt") if isinstance(data, dict) else None
    if not isinstance(value, str) or not value:
        return None
    try:
        certificate = base64.b64decode(value, validate=True).decode()
    except (binascii.Error, UnicodeDecodeError, ValueError) as exc:
        raise IronicAuthError("IRONIC_AUTH_CA_INVALID") from exc
    if "BEGIN CERTIFICATE" not in certificate:
        raise IronicAuthError("IRONIC_AUTH_CA_INVALID")
    digest = hashlib.sha256(certificate.encode()).hexdigest()[:16]
    path = os.path.join(tempfile.gettempdir(), f"ironic-ca-{digest}.pem")
    if not os.path.exists(path):
        descriptor, temporary = tempfile.mkstemp(prefix=".ironic-ca-", dir=tempfile.gettempdir())
        try:
            with os.fdopen(descriptor, "w") as stream:
                stream.write(certificate)
            os.chmod(temporary, 0o600)
            os.replace(temporary, path)
        finally:
            if os.path.exists(temporary):
                os.unlink(temporary)
    return path


def _credentials_from_secret(
    runner: Any,
    namespace: str,
) -> tuple[str, str]:
    secret_name = _credentials_secret_name(runner, namespace)
    secret = _run_json(
        runner,
        [
            "get",
            "secret",
            secret_name,
            "--namespace",
            namespace,
            "-o",
            "json",
        ],
        "IRONIC_AUTH_SECRET_UNAVAILABLE",
    )
    data = secret.get("data")
    if not isinstance(data, dict):
        raise IronicAuthError("IRONIC_AUTH_SECRET_INVALID")
    return (
        _decode_secret_value(data.get("username"), "username"),
        _decode_secret_value(data.get("password"), "password"),
    )


def _service_endpoint(
    runner: Any,
    namespace: str,
    environ: collections.abc.Mapping[str, str],
) -> str:
    services = _run_json(
        runner,
        ["get", "services", "--namespace", namespace, "-o", "json"],
        "IRONIC_AUTH_SERVICE_UNAVAILABLE",
    )
    items = services.get("items")
    if not isinstance(items, list):
        raise IronicAuthError("IRONIC_AUTH_SERVICE_INVALID")
    candidates: list[tuple[str, str]] = []
    for item in items:
        if not isinstance(item, dict):
            continue
        metadata = item.get("metadata", {})
        spec = item.get("spec", {})
        name = metadata.get("name") if isinstance(metadata, dict) else None
        cluster_ip = spec.get("clusterIP") if isinstance(spec, dict) else None
        ports = spec.get("ports") if isinstance(spec, dict) else None
        if not isinstance(name, str) or not isinstance(cluster_ip, str):
            continue
        try:
            ipaddress.ip_address(cluster_ip)
        except ValueError:
            continue
        if not isinstance(ports, list):
            continue
        if any(
            isinstance(port, dict)
            and port.get("port") == IRONIC_SERVICE_PORT
            and port.get("protocol", "TCP") == "TCP"
            for port in ports
        ):
            candidates.append((name, cluster_ip))
    if not candidates:
        raise IronicAuthError("IRONIC_AUTH_SERVICE_NOT_FOUND")
    named = [item for item in candidates if item[0] == "ironic"]
    selected = named[0] if named else candidates[0]
    if not named and len(candidates) > 1:
        raise IronicAuthError("IRONIC_AUTH_SERVICE_AMBIGUOUS")
    scheme = (environ.get("IRONIC_API_SCHEME") or "https").strip().lower()
    if scheme not in {"https", "http"}:
        raise IronicAuthError("IRONIC_AUTH_SCHEME_INVALID")
    host = f"[{selected[1]}]" if ":" in selected[1] else selected[1]
    return f"{scheme}://{host}:{IRONIC_SERVICE_PORT}"


def resolve_ironic_api_environment(
    runner: Any,
    environ: collections.abc.Mapping[str, str] | None = None,
    namespace: str | None = None,
) -> dict[str, str]:
    """Return an environment map enriched with Ironic endpoint and credentials.

    Explicit environment credentials are authoritative. The Secret is read only
    when no username/password/token is supplied, so an operator can still point
    the Agent at an external Keystone endpoint without touching the CR.
    """

    values = dict(environ or {})
    selected_namespace = namespace or values.get("IRONIC_NAMESPACE") or IRONIC_CR_NAMESPACE
    if not isinstance(selected_namespace, str) or not selected_namespace:
        raise IronicAuthError("IRONIC_AUTH_NAMESPACE_INVALID")
    discovered = not values.get("IRONIC_API_URL")
    if discovered:
        values["IRONIC_API_URL"] = _service_endpoint(runner, selected_namespace, values)
    scheme = (values.get("IRONIC_API_SCHEME") or "https").strip().lower()
    if discovered and scheme == "https" and not values.get("IRONIC_API_CA_FILE"):
        ca_file = _cluster_ca_bundle(runner, selected_namespace)
        if ca_file:
            values["IRONIC_API_CA_FILE"] = ca_file
    has_token = bool(values.get("IRONIC_API_TOKEN"))
    has_basic = bool(values.get("IRONIC_API_USERNAME") or values.get("IRONIC_API_PASSWORD"))
    if has_token and has_basic:
        raise IronicAuthError("IRONIC_AUTH_AMBIGUOUS")
    if not has_token and not has_basic:
        username, password = _credentials_from_secret(runner, selected_namespace)
        values["IRONIC_API_USERNAME"] = username
        values["IRONIC_API_PASSWORD"] = password
    return values
