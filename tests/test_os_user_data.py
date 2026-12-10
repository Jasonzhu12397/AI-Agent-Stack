from __future__ import annotations

import pytest
import yaml

from packages.agent_contracts.os_user_data import (
    OsUserDataError,
    render_user_data,
)

PROFILE = {
    "networks": [
        {
            "name": "control",
            "role": "control",
            "vlan": 100,
            "mtu": 1500,
            "cidr": "10.0.0.0/24",
            "gateway_ipv4": "10.0.0.1",
            "ip_pools": [{"start": "10.0.0.10", "end": "10.0.0.50"}],
            "bond": {
                "name": "bond_control",
                "interfaces": ["eno1", "eno2"],
                "mode": "active-backup",
            },
            "host_roles": ["control_plane", "worker"],
        },
        {
            "name": "data",
            "role": "data",
            "vlan": 200,
            "mtu": 9000,
            "cidr": "10.10.0.0/24",
            "gateway_ipv4": "10.10.0.1",
            "ip_pools": [{"start": "10.10.0.10", "end": "10.10.0.50"}],
            "bond": {
                "name": "bond_data",
                "interfaces": ["eno3", "eno4"],
                "mode": "802.3ad",
            },
            "host_roles": ["worker", "storage"],
        },
    ]
}

KEY = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAITestKeyForUnitTestsOnly user@test"


def _payload(**overrides):
    payload = {
        "hostname": "target-01",
        "host_role": "worker",
        "admin_user": "aiagent",
        "ssh_authorized_keys": [KEY],
        "ip_family": "dualstack",
        "ntp_sources": ["10.0.0.1"],
    }
    payload.update(overrides)
    return payload


def test_render_emits_cloud_config_without_identity_or_vendor_names():
    result = render_user_data(_payload())
    assert result["content"].startswith("#cloud-config\n")
    document = yaml.safe_load(result["content"].split("\n", 1)[1])
    assert document["hostname"] == "target-01"
    assert document["preserve_hostname"] is False
    assert document["growpart"] == {"mode": "off"}
    user = document["users"][0]
    assert user["name"] == "aiagent"
    assert user["ssh_authorized_keys"] == [KEY]
    assert user["lock_passwd"] is True
    assert "passwd" not in user
    paths = {item["path"] for item in document["write_files"]}
    assert "/etc/ai-agent-studio/node/identity.json" in paths
    assert "/usr/local/sbin/ai-agent-node-first-boot" in paths
    assert "/etc/chrony/conf.d/99-ai-agent-node.conf" in paths
    sysctl = next(
        item["content"]
        for item in document["write_files"]
        if item["path"] == "/etc/sysctl.d/99-ai-agent-node.conf"
    )
    assert "net.ipv4.ip_forward=1" in sysctl
    assert "net.ipv6.conf.all.forwarding=1" in sysctl
    assert document["runcmd"] == [["python3", "/usr/local/sbin/ai-agent-node-first-boot"]]
    assert result["side_effects"] is False
    assert result["sha256"]
    lowered = result["content"].lower()
    for forbidden in ("ericsson", "ccd_om", "sdi_semc", "eccd"):
        assert forbidden not in lowered


def test_network_profile_links_are_merged_into_the_assertion():
    result = render_user_data(_payload(network_profile=PROFILE))
    assert "bond_control" in result["expected_links"]
    assert "bond_data" in result["expected_links"]


def test_plaintext_password_and_missing_keys_are_refused():
    with pytest.raises(OsUserDataError) as raised:
        render_user_data(_payload(password_hash="hunter2"))
    assert raised.value.code == "OS_USER_DATA_PASSWORD_HASH_INVALID"
    with pytest.raises(OsUserDataError) as raised:
        render_user_data(_payload(ssh_authorized_keys=[]))
    assert raised.value.code == "OS_USER_DATA_SSH_KEYS_REQUIRED"


def test_bad_hostname_and_ntp_source_are_refused():
    with pytest.raises(OsUserDataError) as raised:
        render_user_data(_payload(hostname="Target_01"))
    assert raised.value.code == "OS_USER_DATA_HOSTNAME_INVALID"
    with pytest.raises(OsUserDataError) as raised:
        render_user_data(_payload(ntp_sources=["ntp.example.test"]))
    assert raised.value.code == "OS_USER_DATA_NTP_SOURCES_INVALID"


def test_crypt_hash_is_rendered_and_root_is_never_the_admin_user():
    result = render_user_data(
        _payload(password_hash="$6$rounds=4096$salt$hashvalue1234567890")
    )
    document = yaml.safe_load(result["content"].split("\n", 1)[1])
    assert document["users"][0]["lock_passwd"] is False
    assert document["users"][0]["passwd"].startswith("$6$")
    with pytest.raises(OsUserDataError) as raised:
        render_user_data(_payload(admin_user="root"))
    assert raised.value.code == "OS_USER_DATA_ADMIN_USER_INVALID"


def test_target_agent_renders_user_data_without_side_effects():
    from apps.target_agent.main import execute

    result = execute(
        {
            "action": "target.os.user_data.render",
            "payload": _payload(),
        }
    )
    assert result["status"] == "succeeded"
    assert result["side_effects"] is False
    assert result["output"]["content"].startswith("#cloud-config\n")


def test_target_agent_reports_a_stable_error_code():
    from apps.target_agent.main import execute

    result = execute(
        {"action": "target.os.user_data.render", "payload": _payload(hostname="bad_name")}
    )
    assert result["status"] == "blocked"
    assert result["error_code"] == "OS_USER_DATA_HOSTNAME_INVALID"
