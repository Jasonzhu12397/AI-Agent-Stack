from __future__ import annotations

import base64
import json
from typing import Any

import pytest

from apps.eph_agent.ironic_auth import (
    IronicAuthError,
    resolve_ironic_api_environment,
)


def encoded(value: str) -> str:
    return base64.b64encode(value.encode()).decode()


def runner_for(
    *,
    secret_name: str = "ironic-auth",
    username: str = "ironic-user",
    password: str = "ironic-secret",
    services: list[dict[str, Any]] | None = None,
    tls: bool = False,
):
    services = services if services is not None else [
        {
            "metadata": {"name": "ironic"},
            "spec": {
                "clusterIP": "10.0.0.25",
                "ports": [{"name": "api", "port": 6385, "protocol": "TCP"}],
            },
        }
    ]

    def runner(arguments: list[str], **kwargs):
        resource = arguments[1]
        if resource == "ironics.ironic.metal3.io":
            spec: dict[str, Any] = {"apiCredentialsName": secret_name}
            if tls:
                spec["tls"] = {"certificateName": "ironic-cert"}
            document = {"spec": spec}
        elif resource == "secret" and arguments[2] == "ironic-cacert":
            document = {
                "data": {
                    "tls.crt": encoded(
                        "-----BEGIN CERTIFICATE-----\nTEST\n-----END CERTIFICATE-----\n"
                    )
                }
            }
        elif resource == "secret":
            document = {
                "data": {
                    "username": encoded(username),
                    "password": encoded(password),
                }
            }
        elif resource == "services":
            document = {"items": services}
        else:
            raise AssertionError(resource)
        return {
            "available": True,
            "returncode": 0,
            "stdout": json.dumps(document),
            "stderr": "",
        }

    return runner


def test_resolves_service_and_basic_auth_secret():
    values = resolve_ironic_api_environment(
        runner_for(),
        environ={"IRONIC_API_SCHEME": "http", "IRONIC_API_ALLOW_HTTP": "true"},
        namespace="baremetal-operator-system",
    )
    assert values["IRONIC_API_URL"] == "http://10.0.0.25:6385"
    assert values["IRONIC_API_USERNAME"] == "ironic-user"
    assert values["IRONIC_API_PASSWORD"] == "ironic-secret"


def test_explicit_token_does_not_read_the_secret():
    calls: list[str] = []

    def runner(arguments: list[str], **kwargs):
        calls.append(arguments[1])
        return {
            "available": True,
            "returncode": 0,
            "stdout": "{}",
            "stderr": "",
        }

    values = resolve_ironic_api_environment(
        runner,
        environ={
            "IRONIC_API_URL": "https://ironic.example.test",
            "IRONIC_API_TOKEN": "keystone-token",
        },
    )
    assert values["IRONIC_API_TOKEN"] == "keystone-token"
    assert calls == []


def test_ambiguous_explicit_credentials_are_rejected():
    with pytest.raises(IronicAuthError) as raised:
        resolve_ironic_api_environment(
            runner_for(),
            environ={
                "IRONIC_API_URL": "https://ironic.example.test",
                "IRONIC_API_TOKEN": "token",
                "IRONIC_API_USERNAME": "user",
                "IRONIC_API_PASSWORD": "password",
            },
        )
    assert raised.value.code == "IRONIC_AUTH_AMBIGUOUS"


def test_missing_secret_password_is_reported_without_leaking_values():
    def runner(arguments: list[str], **kwargs):
        if arguments[1] == "ironics.ironic.metal3.io":
            document = {"spec": {"apiCredentialsName": "ironic-auth"}}
        elif arguments[1] == "secret":
            document = {"data": {"username": encoded("user")}}
        else:
            document = {
                "items": [
                    {
                        "metadata": {"name": "ironic"},
                        "spec": {
                            "clusterIP": "10.0.0.25",
                            "ports": [{"port": 6385}],
                        },
                    }
                ]
            }
        return {
            "available": True,
            "returncode": 0,
            "stdout": json.dumps(document),
            "stderr": "",
        }

    with pytest.raises(IronicAuthError) as raised:
        resolve_ironic_api_environment(
            runner,
            environ={},
            namespace="baremetal-operator-system",
        )
    assert raised.value.code == "IRONIC_AUTH_SECRET_PASSWORD_MISSING"
    assert "user" not in str(raised.value)


def test_ambiguous_services_are_rejected():
    services = [
        {
            "metadata": {"name": f"api-{index}"},
            "spec": {
                "clusterIP": f"10.0.0.2{index}",
                "ports": [{"port": 6385}],
            },
        }
        for index in range(2)
    ]
    with pytest.raises(IronicAuthError) as raised:
        resolve_ironic_api_environment(
            runner_for(services=services),
            environ={},
            namespace="baremetal-operator-system",
        )
    assert raised.value.code == "IRONIC_AUTH_SERVICE_AMBIGUOUS"


def test_discovered_tls_endpoint_uses_the_cluster_ca_bundle():
    values = resolve_ironic_api_environment(
        runner_for(tls=True),
        environ={},
        namespace="baremetal-operator-system",
    )
    assert values["IRONIC_API_URL"] == "https://10.0.0.25:6385"
    assert values["IRONIC_API_CA_FILE"].endswith(".pem")
    assert "BEGIN CERTIFICATE" in open(values["IRONIC_API_CA_FILE"], encoding="utf-8").read()


def test_plain_http_discovery_allows_http_only_for_the_cluster_service():
    values = resolve_ironic_api_environment(
        runner_for(),
        environ={},
        namespace="baremetal-operator-system",
    )
    assert values["IRONIC_API_URL"] == "http://10.0.0.25:6385"
    assert values["IRONIC_API_ALLOW_HTTP"] == "true"


def test_custom_api_port_is_discovered_from_the_service():
    services = [
        {
            "metadata": {"name": "ironic"},
            "spec": {
                "clusterIP": "10.0.0.25",
                "ports": [
                    {"name": "api", "port": 8635, "protocol": "TCP"},
                    {"name": "metrics", "port": 8080, "protocol": "TCP"},
                ],
            },
        }
    ]
    values = resolve_ironic_api_environment(
        runner_for(services=services),
        environ={},
        namespace="baremetal-operator-system",
    )
    assert values["IRONIC_API_URL"] == "http://10.0.0.25:8635"


def test_standard_6385_wins_when_no_port_is_named_api():
    services = [
        {
            "metadata": {"name": "ironic"},
            "spec": {
                "clusterIP": "10.0.0.25",
                "ports": [
                    {"name": "metrics", "port": 8080},
                    {"port": 6385},
                ],
            },
        }
    ]
    values = resolve_ironic_api_environment(
        runner_for(services=services),
        environ={},
        namespace="baremetal-operator-system",
    )
    assert values["IRONIC_API_URL"] == "http://10.0.0.25:6385"


def test_explicit_scheme_overrides_the_ironic_cr_tls_setting():
    values = resolve_ironic_api_environment(
        runner_for(tls=True),
        environ={"IRONIC_API_SCHEME": "http"},
        namespace="baremetal-operator-system",
    )
    assert values["IRONIC_API_URL"] == "http://10.0.0.25:6385"
    assert values["IRONIC_API_ALLOW_HTTP"] == "true"


def test_invalid_namespace_is_rejected_before_kubectl():
    with pytest.raises(IronicAuthError) as raised:
        resolve_ironic_api_environment(
            runner_for(),
            environ={},
            namespace="../metal3",
        )
    assert raised.value.code == "IRONIC_AUTH_NAMESPACE_INVALID"


def test_half_of_explicit_basic_auth_is_rejected():
    with pytest.raises(IronicAuthError) as raised:
        resolve_ironic_api_environment(
            runner_for(),
            environ={
                "IRONIC_API_URL": "https://ironic.example.test",
                "IRONIC_API_USERNAME": "ironic",
            },
        )
    assert raised.value.code == "IRONIC_AUTH_CONFIGURATION_INCOMPLETE"
