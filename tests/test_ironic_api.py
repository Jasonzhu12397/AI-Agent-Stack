from __future__ import annotations

import base64
import json
from typing import Any

import pytest

from packages.agent_contracts.ironic_api import (
    IronicObservationError,
    get_ironic_node,
)

NODE_ID = "11111111-1111-4111-8111-111111111111"


class FakeResponse:
    def __init__(self, document: dict[str, Any]) -> None:
        self._body = json.dumps(document).encode()
        self.headers = {"Content-Type": "application/json"}

    def __enter__(self):
        return self

    def __exit__(self, *args):
        return False

    def read(self, size: int = -1) -> bytes:
        return self._body[:size] if size >= 0 else self._body


def node_document() -> dict[str, Any]:
    return {
        "uuid": NODE_ID,
        "provision_state": "available",
        "target_provision_state": None,
        "maintenance": False,
        "last_error": None,
    }


def request_with(environ: dict[str, str]):
    seen = {}

    def opener(request, context=None, timeout=None):
        seen["authorization"] = request.get_header("Authorization")
        seen["x_auth_token"] = request.get_header("X-auth-token")
        seen["url"] = request.full_url
        return FakeResponse(node_document())

    return get_ironic_node(NODE_ID, environ=environ, opener=opener), seen


def test_basic_auth_is_used_when_username_and_password_are_configured():
    result, seen = request_with(
        {
            "IRONIC_API_URL": "https://ironic.example.test",
            "IRONIC_API_USERNAME": "ironic-user",
            "IRONIC_API_PASSWORD": "ironic-secret",
        }
    )
    expected = base64.b64encode(b"ironic-user:ironic-secret").decode()
    assert seen["authorization"] == f"Basic {expected}"
    assert seen["x_auth_token"] is None
    assert result["provision_state"] == "available"


def test_static_token_still_uses_x_auth_token():
    _, seen = request_with(
        {
            "IRONIC_API_URL": "https://ironic.example.test",
            "IRONIC_API_TOKEN": "keystone-token",
        }
    )
    assert seen["x_auth_token"] == "keystone-token"
    assert seen["authorization"] is None


def test_token_and_basic_auth_together_are_rejected():
    with pytest.raises(IronicObservationError) as raised:
        request_with(
            {
                "IRONIC_API_URL": "https://ironic.example.test",
                "IRONIC_API_TOKEN": "token",
                "IRONIC_API_USERNAME": "user",
                "IRONIC_API_PASSWORD": "password",
            }
        )
    assert str(raised.value) == "IRONIC_API_AUTH_AMBIGUOUS"


def test_http_endpoint_requires_an_explicit_allow_flag():
    with pytest.raises(IronicObservationError) as raised:
        request_with(
            {
                "IRONIC_API_URL": "http://ironic.example.test:6385",
                "IRONIC_API_TOKEN": "token",
            }
        )
    assert str(raised.value) == "IRONIC_API_URL_INVALID"
    result, seen = request_with(
        {
            "IRONIC_API_URL": "http://ironic.example.test:6385",
            "IRONIC_API_TOKEN": "token",
            "IRONIC_API_ALLOW_HTTP": "true",
        }
    )
    assert result["uuid"] == NODE_ID
    assert seen["url"].startswith("http://")


def test_missing_ca_file_fails_before_the_request():
    with pytest.raises(IronicObservationError) as raised:
        request_with(
            {
                "IRONIC_API_URL": "https://ironic.example.test",
                "IRONIC_API_TOKEN": "token",
                "IRONIC_API_CA_FILE": "/does/not/exist.pem",
            }
        )
    assert str(raised.value) == "IRONIC_API_CA_INVALID"


def test_optional_missing_ca_file_falls_back_to_system_trust():
    result, _ = request_with(
        {
            "IRONIC_API_URL": "https://ironic.example.test",
            "IRONIC_API_TOKEN": "token",
            "IRONIC_API_CA_FILE": "/does/not/exist.pem",
            "IRONIC_API_CA_OPTIONAL": "true",
        }
    )
    assert result["uuid"] == NODE_ID


def test_url_with_the_standard_v1_suffix_does_not_double_the_prefix():
    _, seen = request_with(
        {
            "IRONIC_API_URL": "https://ironic.example.test:6385/v1/",
            "IRONIC_API_TOKEN": "token",
        }
    )
    assert seen["url"] == (
        f"https://ironic.example.test:6385/v1/nodes/{NODE_ID}"
    )


def test_url_base_path_is_preserved_before_the_v1_suffix():
    _, seen = request_with(
        {
            "IRONIC_API_URL": "https://ironic.example.test/ironic/v1",
            "IRONIC_API_TOKEN": "token",
        }
    )
    assert seen["url"] == (
        f"https://ironic.example.test/ironic/v1/nodes/{NODE_ID}"
    )
