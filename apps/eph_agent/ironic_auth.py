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
import re
import tempfile
from typing import Any

IRONIC_CR_NAMESPACE = "baremetal-operator-system"
IRONIC_CR_NAME = "ironic"
IRONIC_SERVICE_PORT = 6385
_NAMESPACE = re.compile(r"^[a-z0-9]([-a-z0-9]*[a-z0-9])?$")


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


def _ironic_spec(runner: Any, namespace: str) -> dict[str, Any]:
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
    spec = cr.get("spec")
    if not isinstance(spec, dict):
        raise IronicAuthError("IRONIC_AUTH_CR_INVALID")
    return spec


def _credentials_secret_name(spec: dict[str, Any]) -> str:
    name = spec.get("apiCredentialsName")
    if (
        not isinstance(name, str)
        or not name
        or len(name) > 253
        or name != name.lower()
        or "/" in name
    ):
        raise IronicAuthError("IRONIC_AUTH_SECRET_NAME_INVALID")
    return name


def _tls_enabled(spec: dict[str, Any]) -> bool:
    tls = spec.get("tls")
    if not isinstance(tls, dict):
        return False
    certificate_name = tls.get("certificateName")
    return isinstance(certificate_name, str) and bool(certificate_name.strip())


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
    if not isinstance(data, dict):
        raise IronicAuthError("IRONIC_AUTH_CA_INVALID")
    value = data.get("tls.crt") or data.get("ca.crt")
    if not isinstance(value, str) or not value:
        raise IronicAuthError("IRONIC_AUTH_CA_INVALID")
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
    spec: dict[str, Any],
) -> tuple[str, str]:
    secret_name = _credentials_secret_name(spec)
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


def _select_service_port(ports: list[Any]) -> int:
    valid: list[tuple[str, int]] = []
    for port in ports:
        if not isinstance(port, dict):
            continue
        if str(port.get("protocol", "TCP")).upper() != "TCP":
            continue
        number = port.get("port")
        if isinstance(number, bool) or not isinstance(number, int):
            continue
        if not 1 <= number <= 65535:
            continue
        name = str(port.get("name", "")).strip().lower()
        valid.append((name, number))
    if not valid:
        raise IronicAuthError("IRONIC_AUTH_SERVICE_PORT_NOT_FOUND")
    numbers = {number for _, number in valid}
    api_ports = {number for name, number in valid if "api" in name}
    if len(api_ports) == 1:
        return api_ports.pop()
    if len(api_ports) > 1:
        raise IronicAuthError("IRONIC_AUTH_SERVICE_PORT_AMBIGUOUS")
    if IRONIC_SERVICE_PORT in numbers:
        return IRONIC_SERVICE_PORT
    if len(numbers) == 1:
        return numbers.pop()
    raise IronicAuthError("IRONIC_AUTH_SERVICE_PORT_AMBIGUOUS")


def _service_endpoint(
    runner: Any,
    namespace: str,
    scheme: str,
) -> str:
    services = _run_json(
        runner,
        ["get", "services", "--namespace", namespace, "-o", "json"],
        "IRONIC_AUTH_SERVICE_UNAVAILABLE",
    )
    items = services.get("items")
    if not isinstance(items, list):
        raise IronicAuthError("IRONIC_AUTH_SERVICE_INVALID")
    candidates: list[tuple[str, str, int]] = []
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
        try:
            selected_port = _select_service_port(ports)
        except IronicAuthError as exc:
            if exc.code == "IRONIC_AUTH_SERVICE_PORT_NOT_FOUND":
                continue
            raise
        candidates.append((name, cluster_ip, selected_port))
    if not candidates:
        raise IronicAuthError("IRONIC_AUTH_SERVICE_NOT_FOUND")
    named = [item for item in candidates if item[0] == "ironic"]
    if len(named) > 1:
        raise IronicAuthError("IRONIC_AUTH_SERVICE_AMBIGUOUS")
    if not named and len(candidates) > 1:
        raise IronicAuthError("IRONIC_AUTH_SERVICE_AMBIGUOUS")
    selected = named[0] if named else candidates[0]
    host = f"[{selected[1]}]" if ":" in selected[1] else selected[1]
    return f"{scheme}://{host}:{selected[2]}"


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
    if (
        not isinstance(selected_namespace, str)
        or len(selected_namespace) > 63
        or not _NAMESPACE.fullmatch(selected_namespace)
    ):
        raise IronicAuthError("IRONIC_AUTH_NAMESPACE_INVALID")
    discovered = not values.get("IRONIC_API_URL")
    has_token = bool(values.get("IRONIC_API_TOKEN"))
    has_username = bool(values.get("IRONIC_API_USERNAME"))
    has_password = bool(values.get("IRONIC_API_PASSWORD"))
    has_basic = has_username or has_password
    if has_token and has_basic:
        raise IronicAuthError("IRONIC_AUTH_AMBIGUOUS")
    if has_username != has_password:
        raise IronicAuthError("IRONIC_AUTH_CONFIGURATION_INCOMPLETE")
    spec: dict[str, Any] | None = None
    if discovered or not (has_token or has_basic):
        spec = _ironic_spec(runner, selected_namespace)
    scheme_override = values.get("IRONIC_API_SCHEME")
    if scheme_override is not None and str(scheme_override).strip():
        scheme = str(scheme_override).strip().lower()
    elif spec is not None and _tls_enabled(spec):
        scheme = "https"
    elif spec is not None:
        scheme = "http"
    else:
        scheme = "https"
    if scheme not in {"https", "http"}:
        raise IronicAuthError("IRONIC_AUTH_SCHEME_INVALID")
    if discovered:
        values["IRONIC_API_URL"] = _service_endpoint(runner, selected_namespace, scheme)
        if scheme == "http" and "IRONIC_API_ALLOW_HTTP" not in values:
            values["IRONIC_API_ALLOW_HTTP"] = "true"
    if discovered and scheme == "https" and not values.get("IRONIC_API_CA_FILE"):
        ca_file = _cluster_ca_bundle(runner, selected_namespace)
        if ca_file:
            values["IRONIC_API_CA_FILE"] = ca_file
    if not has_token and not has_basic:
        assert spec is not None
        username, password = _credentials_from_secret(runner, selected_namespace, spec)
        values["IRONIC_API_USERNAME"] = username
        values["IRONIC_API_PASSWORD"] = password
    return values
