"""Read-only client for the Ironic API shared by EPH and Target agents.

Both agents observe the same Ironic installation during different phases of
the deployment: the EPH owns it while the target control plane is being
provisioned, and the Target Agent verifies ownership after the pivot. Keeping
one client avoids two subtly different interpretations of a node's state.

Authentication is explicit. Ironic Standalone Operator deployments normally
protect the API with the username/password stored in the Secret named by
``spec.apiCredentialsName``; Keystone deployments use a pre-issued token. The
client accepts either, but never invents credentials: an ambiguous or partial
configuration fails closed instead of sending an unauthenticated request.
"""

from __future__ import annotations

import base64
import collections.abc
import json
import math
import os
import ssl
import typing
import urllib.error
import urllib.parse
import urllib.request
import uuid

MAX_IRONIC_RESPONSE_BYTES = 1024 * 1024


class IronicObservationError(ValueError):
    pass


class _NoRedirectHandler(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, request, fp, code, msg, headers, new_url):
        return None


def _credential(values: collections.abc.Mapping[str, str]) -> dict[str, str]:
    token = values.get("IRONIC_API_TOKEN", "")
    username = values.get("IRONIC_API_USERNAME", "")
    password = values.get("IRONIC_API_PASSWORD", "")
    has_token = bool(token)
    has_username = bool(username)
    has_password = bool(password)
    if has_token and (has_username or has_password):
        raise IronicObservationError("IRONIC_API_AUTH_AMBIGUOUS")
    if has_username != has_password:
        raise IronicObservationError("IRONIC_API_CONFIGURATION_INCOMPLETE")
    if has_token:
        if any(character in token for character in ("\r", "\n", "\\r", "\\n")):
            raise IronicObservationError("IRONIC_API_TOKEN_INVALID")
        return {"X-Auth-Token": token}
    if has_username:
        if (
            ":" in username
            or any(character in username for character in ("\r", "\n"))
            or any(character in password for character in ("\r", "\n"))
        ):
            raise IronicObservationError("IRONIC_API_BASIC_AUTH_INVALID")
        encoded = base64.b64encode(f"{username}:{password}".encode()).decode()
        return {"Authorization": f"Basic {encoded}"}
    raise IronicObservationError("IRONIC_API_CONFIGURATION_INCOMPLETE")


def _has_credentials(values: collections.abc.Mapping[str, str]) -> bool:
    return bool(
        values.get("IRONIC_API_TOKEN")
        or values.get("IRONIC_API_USERNAME")
        or values.get("IRONIC_API_PASSWORD")
    )


def ironic_api_configured(environ: typing.Any = None) -> bool:
    values = os.environ if environ is None else environ
    has_endpoint = bool(values.get("IRONIC_API_URL"))
    if not has_endpoint and not _has_credentials(values):
        return False
    if not has_endpoint:
        raise IronicObservationError("IRONIC_API_CONFIGURATION_INCOMPLETE")
    _configuration(values)
    return True


def _configuration(
    environ: collections.abc.Mapping[str, str],
) -> tuple[str, dict[str, str], float, ssl.SSLContext | None]:
    endpoint = environ.get("IRONIC_API_URL", "").strip()
    microversion = environ.get("IRONIC_API_MICROVERSION", "1.82").strip()
    if not endpoint:
        raise IronicObservationError("IRONIC_API_CONFIGURATION_INCOMPLETE")
    headers = _credential(environ)
    parsed = urllib.parse.urlsplit(endpoint)
    allow_http = str(environ.get("IRONIC_API_ALLOW_HTTP", "")).lower() in {
        "1",
        "true",
        "yes",
    }
    if (
        parsed.scheme not in ({"https", "http"} if allow_http else {"https"})
        or not parsed.hostname
        or parsed.username
        or parsed.password
        or parsed.query
        or parsed.fragment
    ):
        raise IronicObservationError("IRONIC_API_URL_INVALID")
    try:
        timeout = float(environ.get("IRONIC_API_TIMEOUT_SECONDS", "10"))
    except (TypeError, ValueError) as exc:
        raise IronicObservationError("IRONIC_API_TIMEOUT_INVALID") from exc
    if not math.isfinite(timeout) or not 0 < timeout <= 60:
        raise IronicObservationError("IRONIC_API_TIMEOUT_INVALID")
    if not microversion or any(character in microversion for character in ("\r", "\n")):
        raise IronicObservationError("IRONIC_API_MICROVERSION_INVALID")
    headers["X-OpenStack-Ironic-API-Version"] = microversion
    headers["Accept"] = "application/json"
    path = parsed.path.rstrip("/")
    if path.endswith("/v1"):
        path = path[:-3]
    endpoint = urllib.parse.urlunsplit((parsed.scheme, parsed.netloc, path, "", ""))
    context = None
    if parsed.scheme == "https":
        ca_file = environ.get("IRONIC_API_CA_FILE", "").strip()
        optional_ca = str(environ.get("IRONIC_API_CA_OPTIONAL", "")).lower() in {
            "1",
            "true",
            "yes",
        }
        if ca_file and optional_ca and not os.path.exists(ca_file):
            ca_file = ""
        try:
            context = ssl.create_default_context(cafile=ca_file or None)
        except (OSError, ssl.SSLError) as exc:
            raise IronicObservationError("IRONIC_API_CA_INVALID") from exc
    return endpoint, headers, timeout, context


def get_ironic_node(
    node_uuid: str,
    environ: collections.abc.Mapping[str, str] | None = None,
    opener: typing.Any = None,
) -> dict[str, typing.Any]:
    try:
        normalized_uuid = str(uuid.UUID(node_uuid))
    except (TypeError, ValueError, AttributeError) as exc:
        raise IronicObservationError("IRONIC_NODE_UUID_INVALID") from exc
    if normalized_uuid != node_uuid.lower():
        raise IronicObservationError("IRONIC_NODE_UUID_INVALID")
    values = os.environ if environ is None else environ
    endpoint, headers, timeout, context = _configuration(values)
    request = urllib.request.Request(
        f"{endpoint}/v1/nodes/{normalized_uuid}",
        headers=headers,
        method="GET",
    )
    try:
        if opener is None:
            handlers: list[typing.Any] = [_NoRedirectHandler()]
            if context is not None:
                handlers.append(urllib.request.HTTPSHandler(context=context))
            active_opener = urllib.request.build_opener(*handlers)
            response = active_opener.open(request, timeout=timeout)
        else:
            response = opener(
                request,
                context=context,
                timeout=timeout,
            )
        with response:
            content_type = response.headers.get("Content-Type", "")
            if content_type.split(";", 1)[0].strip().lower() != "application/json":
                raise IronicObservationError("IRONIC_API_CONTENT_TYPE_INVALID")
            raw = response.read(MAX_IRONIC_RESPONSE_BYTES + 1)
    except urllib.error.HTTPError as exc:
        raise IronicObservationError(f"IRONIC_API_HTTP_{exc.code}") from None
    except IronicObservationError:
        raise
    except (urllib.error.URLError, TimeoutError, OSError) as exc:
        raise IronicObservationError("IRONIC_API_UNAVAILABLE") from exc
    if len(raw) > MAX_IRONIC_RESPONSE_BYTES:
        raise IronicObservationError("IRONIC_API_RESPONSE_TOO_LARGE")
    try:
        document = json.loads(
            raw,
            parse_constant=lambda _value: (_ for _ in ()).throw(ValueError()),
        )
    except (ValueError, UnicodeDecodeError) as exc:
        raise IronicObservationError("IRONIC_API_RESPONSE_INVALID_JSON") from exc
    if not isinstance(document, dict):
        raise IronicObservationError("IRONIC_API_RESPONSE_INVALID_OBJECT")
    returned_uuid = document.get("uuid")
    if not isinstance(returned_uuid, str) or not returned_uuid:
        raise IronicObservationError("IRONIC_NODE_IDENTITY_INVALID")
    if returned_uuid != normalized_uuid:
        raise IronicObservationError("IRONIC_NODE_IDENTITY_MISMATCH")
    provision_state = document.get("provision_state")
    maintenance = document.get("maintenance")
    if not isinstance(provision_state, str) or not provision_state:
        raise IronicObservationError("IRONIC_NODE_STATE_INVALID")
    if not isinstance(maintenance, bool):
        raise IronicObservationError("IRONIC_NODE_MAINTENANCE_STATE_INVALID")
    target_state = document.get("target_provision_state")
    if target_state is not None and not isinstance(target_state, str):
        raise IronicObservationError("IRONIC_NODE_TARGET_STATE_INVALID")
    return {
        "uuid": normalized_uuid,
        "provision_state": provision_state,
        "maintenance": maintenance,
        "target_provision_state": target_state,
        "last_error": document.get("last_error"),
        "maintenance_reason": document.get("maintenance_reason"),
    }
