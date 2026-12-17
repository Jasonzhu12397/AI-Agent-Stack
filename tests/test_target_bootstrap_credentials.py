from __future__ import annotations

import pytest

from apps.eph_agent.target_bootstrap import (
    TargetBootstrapError,
    _validate_credentials,
)

BASE = {
    "control-url": "https://control.example.test",
    "agent-id": "agent-1",
    "installation-id": "installation-1",
    "cluster-id": "cluster-1",
    "ironic-api-url": "https://ironic.example.test",
    "ironic-internal-ntp-ip": "192.0.2.10",
    "approved-external-ntp-sources": "ntp.example.test",
    "worker-network-cidrs": "192.0.2.0/24",
    "required-controller-deployments": "coredns",
}


def test_static_token_is_still_a_valid_auth_bundle():
    _validate_credentials({**BASE, "ironic-api-token": "token"})


def test_basic_auth_is_a_valid_auth_bundle():
    _validate_credentials(
        {
            **BASE,
            "ironic-api-username": "ironic",
            "ironic-api-password": "secret",
        }
    )


def test_both_auth_modes_are_rejected():
    with pytest.raises(TargetBootstrapError) as raised:
        _validate_credentials(
            {
                **BASE,
                "ironic-api-token": "token",
                "ironic-api-username": "ironic",
                "ironic-api-password": "secret",
            }
        )
    assert str(raised.value) == "TARGET_AGENT_BOOTSTRAP_IRONIC_AUTH_AMBIGUOUS"


def test_half_of_basic_auth_is_rejected():
    with pytest.raises(TargetBootstrapError) as raised:
        _validate_credentials({**BASE, "ironic-api-username": "ironic"})
    assert "ironic-api-auth" in str(raised.value)


def test_token_with_half_of_basic_auth_is_rejected_as_ambiguous():
    with pytest.raises(TargetBootstrapError) as raised:
        _validate_credentials(
            {**BASE, "ironic-api-token": "token", "ironic-api-username": "ironic"}
        )
    assert str(raised.value) == "TARGET_AGENT_BOOTSTRAP_IRONIC_AUTH_AMBIGUOUS"


def test_missing_non_auth_key_is_reported_first():
    broken = dict(BASE)
    broken.pop("cluster-id")
    with pytest.raises(TargetBootstrapError) as raised:
        _validate_credentials({**broken, "ironic-api-token": "token"})
    assert "cluster-id" in str(raised.value)
