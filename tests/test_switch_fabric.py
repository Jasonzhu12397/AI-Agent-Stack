import json

import pytest

from apps.target_agent import switch_fabric
from apps.target_agent.switch_fabric import SwitchFabricError, apply_switch_bgp
from packages.agent_contracts.network_fabric import plan_network_fabric
from tests.test_network_fabric import fabric_payload, fabric_topology_payload


def management_payload():
    payload = fabric_payload()
    payload["spec"]["switch_bgp"]["management"] = {
        "transport": "ssh",
        "host": "10.10.10.1",
        "port": 22,
        "username": "automation",
        "credential_ref": "env:SWITCH_PASSWORD",
        "host_key_sha256": "a" * 64,
        "privilege": "sudo",
        "connect_timeout": 5,
        "command_timeout": 20,
    }
    return payload


class FakeChannel:
    def recv_exit_status(self):
        return 0


class FakeStream:
    def __init__(self, text):
        self._text = text.encode()
        self.channel = FakeChannel()

    def read(self):
        return self._text


class FakeSftp:
    def __init__(self):
        self.files = {}

    def putfo(self, source, path):
        self.files[path] = source.read()

    def close(self):
        pass


class FakeClient:
    def __init__(self):
        self.commands = []
        self.sftp = FakeSftp()
        self.closed = False

    def exec_command(self, command, timeout):
        self.commands.append(command)
        if "show bgp summary json" in command:
            document = {
                "ipv4Unicast": {
                    "peers": {
                        "10.10.10.11": {"state": "Established", "remoteAs": 65000},
                        "10.20.10.11": {"state": "Established", "remoteAs": 65000},
                    }
                }
            }
            return None, FakeStream(json.dumps(document)), FakeStream("")
        return None, FakeStream(""), FakeStream("")

    def open_sftp(self):
        return self.sftp

    def close(self):
        self.closed = True


def fake_factory(client):
    return lambda management, password, private_key: client


def test_switch_apply_uploads_config_and_verifies_sessions(monkeypatch):
    monkeypatch.setenv("SWITCH_PASSWORD", "secret")
    client = FakeClient()
    evidence = apply_switch_bgp(
        management_payload(),
        mode="apply",
        deployment_id="nf-42",
        change_approval_id="CHG-42",
        client_factory=fake_factory(client),
    )
    assert evidence["switch_bgp_mode"] == "apply"
    assert evidence["switch_bgp_vendor"] == "sonic"
    assert evidence["switch_bgp_verified"] is True
    assert evidence["switch_bgp_gate_ready"] is True
    assert evidence["side_effects"] is True
    assert evidence["switch_bgp_management"] == {
        "host": "10.10.10.1",
        "port": 22,
        "username": "automation",
        "transport": "ssh",
    }
    assert any(command.startswith("sudo -n vtysh -f ") for command in client.commands)
    assert 'sudo -n vtysh -c "write"' in client.commands
    assert any(command.startswith("rm -f /tmp/network-fabric-") for command in client.commands)
    assert len(client.sftp.files) == 1


def test_switch_status_has_no_side_effects(monkeypatch):
    monkeypatch.setenv("SWITCH_PASSWORD", "secret")
    client = FakeClient()
    evidence = apply_switch_bgp(
        management_payload(),
        mode="status",
        deployment_id="nf-42",
        client_factory=fake_factory(client),
    )
    assert evidence["side_effects"] is False
    assert evidence["switch_bgp_verified"] is True
    assert not any("vtysh -f" in command for command in client.commands)


def test_switch_apply_requires_approval(monkeypatch):
    monkeypatch.setenv("SWITCH_PASSWORD", "secret")
    with pytest.raises(SwitchFabricError) as error:
        apply_switch_bgp(
            management_payload(),
            mode="apply",
            deployment_id="nf-42",
            client_factory=fake_factory(FakeClient()),
        )
    assert error.value.code == "NETWORK_FABRIC_CHANGE_APPROVAL_REQUIRED"


def test_switch_requires_management_without_contacting_the_device():
    payload = fabric_payload()
    with pytest.raises(SwitchFabricError) as error:
        apply_switch_bgp(
            payload,
            mode="status",
            deployment_id="nf-42",
            client_factory=fake_factory(FakeClient()),
        )
    assert error.value.code == "NETWORK_FABRIC_SWITCH_MANAGEMENT_REQUIRED"


def test_switch_host_key_is_pinned_by_sha256():
    payload = management_payload()
    payload["spec"]["switch_bgp"]["management"]["host_key_sha256"] = "not-a-fingerprint"
    with pytest.raises(SwitchFabricError) as error:
        apply_switch_bgp(
            payload,
            mode="status",
            deployment_id="nf-42",
            client_factory=fake_factory(FakeClient()),
        )
    assert error.value.code == "NETWORK_FABRIC_SWITCH_MANAGEMENT_HOST_KEY_INVALID"


def test_switch_credentials_are_resolved_from_files(tmp_path, monkeypatch):
    secret = tmp_path / "switch-password"
    secret.write_text("from-file\n", encoding="utf-8")
    payload = management_payload()
    payload["spec"]["switch_bgp"]["management"]["credential_ref"] = f"file:{secret}"
    seen = {}

    def factory(management, password, private_key):
        seen["password"] = password
        return FakeClient()

    apply_switch_bgp(
        payload,
        mode="status",
        deployment_id="nf-42",
        client_factory=factory,
    )
    assert seen["password"] == "from-file"


def test_switch_management_accepts_sealed_credential_reference():
    payload = management_payload()
    payload["spec"]["switch_bgp"]["management"]["credential_ref"] = (
        "plugin://6f3a2b1c9d8e4f70a1b2c3d4e5f60718"
    )
    plan = plan_network_fabric(payload)
    assert plan["switch_bgp"]["management"]["credential_ref"].startswith("plugin://")


def test_switch_password_injected_at_claim_time_is_used_directly(monkeypatch):
    monkeypatch.delenv("SWITCH_PASSWORD", raising=False)
    payload = management_payload()
    payload["spec"]["switch_bgp"]["management"]["password"] = "from-sealed-secret"
    seen = {}

    def factory(management, password, private_key):
        seen["password"] = password
        return FakeClient()

    apply_switch_bgp(
        payload,
        mode="status",
        deployment_id="nf-43",
        client_factory=factory,
    )
    assert seen["password"] == "from-sealed-secret"


def test_cisco_commands_end_with_persistence():
    payload = management_payload()
    payload["spec"]["switch_bgp"]["vendor"] = "cisco_ios"
    plan = switch_fabric.plan_network_fabric(payload)
    commands = switch_fabric.switch_config_commands(plan)
    assert commands[0] == "configure terminal"
    assert commands[-1] == "write memory"
    assert any("neighbor" in command and "activate" in command for command in commands)


def test_cisco_xr_commands_commit():
    payload = management_payload()
    payload["spec"]["switch_bgp"]["vendor"] = "cisco_ios_xr"
    plan = switch_fabric.plan_network_fabric(payload)
    commands = switch_fabric.switch_config_commands(plan)
    assert "commit" in commands
    assert commands[-1] == "end"


def test_private_key_reference_is_a_path_not_file_contents(tmp_path, monkeypatch):
    monkeypatch.setenv("SWITCH_PASSWORD", "secret")
    key = tmp_path / "id_ed25519"
    key.write_text("private-key-material", encoding="utf-8")
    payload = management_payload()
    payload["spec"]["switch_bgp"]["management"]["private_key_ref"] = f"file:{key}"
    seen = {}

    def factory(management, password, private_key):
        seen["path"] = private_key
        return FakeClient()

    apply_switch_bgp(
        payload,
        mode="status",
        deployment_id="nf-42",
        client_factory=factory,
    )
    assert seen["path"] == str(key)


def _protocol_management(transport: str, vendor: str) -> dict:
    payload = management_payload()
    payload["spec"]["switch_bgp"]["vendor"] = vendor
    management = payload["spec"]["switch_bgp"]["management"]
    management["transport"] = transport
    management.pop("privilege", None)
    if transport == "netconf":
        management["port"] = 830
        management["host_key_sha256"] = "b" * 64
    if transport == "rest":
        management.pop("host_key_sha256")
        management["port"] = 443
        management["rest_path"] = "/ins"
        management["verify_tls"] = False
    return payload


CISCO_SUMMARY = """
Neighbor        V           AS   MsgRcvd   MsgSent   TblVer  InQ OutQ  Up/Down State/PfxRcd
10.10.10.11     4        65000        12        10        0    0    0 00:00:12           5
10.20.10.11     4        65000         8         9        0    0    0 00:00:08           7
"""


class FakeNetconfClient:
    def __init__(self):
        self.config = ""
        self.saved = False
        self.execs = []
        self.closed = False

    def edit_config(self, block):
        self.config = block
        return "<ok/>"

    def save_config(self):
        self.saved = True
        return "<ok/>"

    def exec_text(self, command):
        self.execs.append(command)
        return CISCO_SUMMARY

    def close(self):
        self.closed = True


def test_netconf_applies_cli_block_saves_and_reads_operational_state(monkeypatch):
    monkeypatch.setenv("SWITCH_PASSWORD", "secret")
    client = FakeNetconfClient()
    payload = _protocol_management("netconf", "cisco_ios")
    evidence = apply_switch_bgp(
        payload,
        mode="apply",
        deployment_id="nf-netconf",
        change_approval_id="CHG-NETCONF",
        netconf_factory=lambda management, password, private_key: client,
    )
    assert evidence["switch_bgp_transport"] == "netconf"
    assert evidence["switch_bgp_vendor"] == "cisco_ios"
    assert evidence["switch_bgp_verified"] is True
    assert evidence["side_effects"] is True
    assert client.saved is True
    assert client.execs == ["show bgp ipv4 unicast summary"]
    assert "router bgp 65000" in client.config
    assert "configure terminal" not in client.config
    assert "write memory" not in client.config
    assert client.closed is True


class FakeRestClient:
    def __init__(self):
        self.applied = []
        self.closed = False

    def apply(self, commands):
        self.applied = commands

    def summary(self):
        return CISCO_SUMMARY

    def close(self):
        self.closed = True


def test_nxapi_rest_applies_commands_and_reads_operational_state(monkeypatch):
    monkeypatch.setenv("SWITCH_PASSWORD", "secret")
    client = FakeRestClient()
    payload = _protocol_management("rest", "cisco_nxos")
    evidence = apply_switch_bgp(
        payload,
        mode="apply",
        deployment_id="nf-rest",
        change_approval_id="CHG-REST",
        rest_factory=lambda management, password, ca_path: client,
    )
    assert evidence["switch_bgp_transport"] == "rest"
    assert evidence["switch_bgp_vendor"] == "cisco_nxos"
    assert evidence["switch_bgp_verified"] is True
    assert evidence["side_effects"] is True
    assert client.applied[0] == "configure terminal"
    assert client.applied[-1] == "write memory"
    assert client.closed is True


def test_protocol_transport_rejects_an_unsupported_vendor(monkeypatch):
    monkeypatch.setenv("SWITCH_PASSWORD", "secret")
    payload = _protocol_management("netconf", "sonic")
    with pytest.raises(SwitchFabricError) as error:
        apply_switch_bgp(
            payload,
            mode="status",
            deployment_id="nf-netconf",
            netconf_factory=lambda management, password, private_key: FakeNetconfClient(),
        )
    assert error.value.code == "NETWORK_FABRIC_SWITCH_NETCONF_VENDOR_UNSUPPORTED"


def test_text_summary_treats_numeric_prefix_count_as_established():
    sessions, error = switch_fabric._parse_text_summary(CISCO_SUMMARY)
    assert error == ""
    assert sessions == [
        {"peer": "10.10.10.11", "state": "established"},
        {"peer": "10.20.10.11", "state": "established"},
    ]


def test_text_summary_reports_active_sessions():
    output = "10.10.10.11 4 65000 1 1 0 0 0 00:00:03 Active\n"
    sessions, error = switch_fabric._parse_text_summary(output)
    assert error == ""
    assert sessions == [{"peer": "10.10.10.11", "state": "active"}]


def test_cisco_cli_renders_peer_group_before_members():
    payload = management_payload()
    payload["spec"]["switch_bgp"]["vendor"] = "cisco_ios"
    payload["spec"]["switch_bgp"]["peer_groups"] = [
        {
            "name": "leaf-to-spine",
            "peer_asn": 65010,
            "keepalive_seconds": 3,
            "hold_seconds": 9,
            "bfd_enabled": True,
            "address_families": ["ipv4"],
        }
    ]
    payload["spec"]["switch_bgp"]["neighbors"][0]["peer_group"] = "leaf-to-spine"
    plan = switch_fabric.plan_network_fabric(payload)
    commands = switch_fabric.switch_config_commands(plan)
    group_index = commands.index(" neighbor leaf-to-spine peer-group")
    member_index = commands.index(" neighbor 10.10.10.11 peer-group leaf-to-spine")
    assert group_index < member_index
    assert " neighbor leaf-to-spine timers 3 9" in commands
    assert " neighbor leaf-to-spine fall-over bfd" in commands


def _fleet_payload():
    return {
        "apiVersion": "infrastructure.ai/v1",
        "kind": "NetworkFabric",
        "spec": {
            "routing": {"bgp": {"peers": [{"name": "leaf-01"}, {"name": "spine-01"}]}},
            "switch_bgp": {
                "enabled": True,
                "vendor": "frr",
                "local_asn": 65000,
                "peer_groups": [{"name": "leaf-to-spine", "peer_asn": 65010}],
                "devices": [
                    {
                        "id": "leaf-01",
                        "role": "leaf",
                        "vendor": "frr",
                        "local_asn": 65000,
                        "router_id": "10.0.0.2",
                        "management": {
                            "transport": "ssh",
                            "host": "192.0.2.2",
                            "credential_ref": "env:SWITCH_PASSWORD",
                        },
                        "neighbors": [{"name": "spine-01", "peer_ip": "10.0.0.1"}],
                    },
                    {
                        "id": "spine-01",
                        "role": "spine",
                        "vendor": "frr",
                        "local_asn": 65000,
                        "router_id": "10.0.0.1",
                        "management": {
                            "transport": "ssh",
                            "host": "192.0.2.1",
                            "credential_ref": "env:SWITCH_PASSWORD",
                        },
                        "neighbors": [{"name": "leaf-01", "peer_ip": "10.0.0.2"}],
                    },
                ],
            }
        },
    }


def test_switch_fleet_orders_spines_before_leafs_and_verifies_all(monkeypatch):
    calls = []

    def fake_apply(value, **kwargs):
        switch = value["spec"]["switch_bgp"]
        calls.append((switch["management"]["host"], kwargs["mode"]))
        return {
            "switch_bgp_verified": True,
            "switch_bgp_gate_ready": True,
            "switch_bgp_sessions": [
                {"peer": switch["neighbors"][0]["peer_ip"], "state": "established"}
            ],
            "side_effects": kwargs["mode"] == "apply",
        }

    monkeypatch.setattr(switch_fabric, "apply_switch_bgp", fake_apply)
    evidence = switch_fabric.apply_switch_bgp_fleet(
        _fleet_payload(), mode="apply", deployment_id="nf-fleet", change_approval_id="CHG-1"
    )
    assert calls == [
        ("192.0.2.1", "apply"),
        ("192.0.2.2", "apply"),
        ("192.0.2.1", "status"),
        ("192.0.2.2", "status"),
    ]
    assert evidence["switch_fabric_verified"] is True
    assert evidence["switch_fabric_gate_ready"] is True
    assert evidence["switch_fabric_device_count"] == 2
    assert evidence["side_effects"] is True


def test_switch_fleet_halts_after_first_failed_device_and_returns_evidence(monkeypatch):
    calls = []

    def fake_apply(value, **kwargs):
        switch = value["spec"]["switch_bgp"]
        host = switch["management"]["host"]
        calls.append(host)
        if host == "192.0.2.1":
            return {"switch_bgp_verified": True, "side_effects": True}
        raise switch_fabric.SwitchFabricError("DEVICE_AUTH_FAILED", side_effects=False)

    monkeypatch.setattr(switch_fabric, "apply_switch_bgp", fake_apply)
    with pytest.raises(switch_fabric.SwitchFabricFleetError) as error:
        switch_fabric.apply_switch_bgp_fleet(
            _fleet_payload(), mode="apply", deployment_id="nf-fleet", change_approval_id="CHG-1"
        )
    assert calls == ["192.0.2.1", "192.0.2.2"]
    assert error.value.side_effects is True
    assert error.value.evidence["switch_fabric_failed_device"] == "leaf-01"
    assert len(error.value.evidence["switch_fabric_devices"]) == 1


def test_switch_fleet_rejects_duplicate_device_ids_before_side_effects():
    payload = _fleet_payload()
    payload["spec"]["switch_bgp"]["devices"][1]["id"] = "leaf-01"
    with pytest.raises(switch_fabric.SwitchFabricFleetError) as error:
        switch_fabric.apply_switch_bgp_fleet(payload, mode="plan", deployment_id="nf-fleet")
    assert error.value.code == "NETWORK_FABRIC_SWITCH_FLEET_DEVICE_ID_INVALID"
    assert error.value.side_effects is False


def test_switch_fleet_gate_requires_every_device_gate_to_be_ready(monkeypatch):
    def fake_apply(value, **kwargs):
        switch = value["spec"]["switch_bgp"]
        return {
            "switch_bgp_verified": True,
            "switch_bgp_gate_ready": switch["management"]["host"] != "192.0.2.2",
            "side_effects": False,
        }

    monkeypatch.setattr(switch_fabric, "apply_switch_bgp", fake_apply)
    evidence = switch_fabric.apply_switch_bgp_fleet(
        _fleet_payload(), mode="status", deployment_id="nf-fleet"
    )
    assert evidence["switch_fabric_verified"] is True
    assert evidence["switch_fabric_gate_ready"] is False


def test_switch_fleet_rejects_empty_device_inventory_before_side_effects():
    payload = _fleet_payload()
    payload["spec"]["switch_bgp"]["devices"] = []
    with pytest.raises(switch_fabric.SwitchFabricFleetError) as error:
        switch_fabric.apply_switch_bgp_fleet(
            payload, mode="apply", deployment_id="nf-fleet", change_approval_id="CHG-1"
        )
    assert error.value.code == "NETWORK_FABRIC_SWITCH_FLEET_DEVICES_REQUIRED"
    assert error.value.side_effects is False


def test_switch_commands_render_reserved_underlay_and_spine_rr_peering():
    payload = management_payload()
    payload["spec"]["switch_bgp"].update({
        "vendor": "cisco_ios",
        "device_id": "spine-01",
    })
    payload["spec"]["fabric_topology"] = {
        "enabled": True,
        "underlay_cidr": "10.254.0.0/16",
        "loopback_cidr": "10.255.0.0/16",
        "ibgp_mode": "spine_route_reflector",
        "devices": [
            {"id": "spine-01", "role": "spine", "loopback": "10.255.0.1/32"},
            {"id": "leaf-01", "role": "leaf", "loopback": "10.255.0.11/32"},
            {"id": "border-leaf-01", "role": "border_leaf", "loopback": "10.255.0.21/32"},
        ],
        "links": [
            {"id": "spine-leaf-01", "cidr": "10.254.0.0/31", "endpoints": [
                {"device_id": "spine-01", "ip": "10.254.0.0", "interface": "Ethernet1/1"},
                {"device_id": "leaf-01", "ip": "10.254.0.1", "interface": "Ethernet1/1"}]},
            {"id": "spine-border-01", "cidr": "10.254.0.2/31", "endpoints": [
                {"device_id": "spine-01", "ip": "10.254.0.2", "interface": "Ethernet1/2"},
                {"device_id": "border-leaf-01", "ip": "10.254.0.3", "interface": "Ethernet1/1"}]},
        ],
    }
    plan = plan_network_fabric(payload)
    commands = switch_fabric.switch_config_commands(plan)
    assert "interface Ethernet1/1" in commands
    assert " ip address 10.254.0.0 255.255.255.254" in commands
    assert "interface Loopback0" in commands
    assert " ip address 10.255.0.1 255.255.255.255" in commands
    assert "ip route 10.255.0.11 255.255.255.255 10.254.0.1" in commands
    assert "ip route 10.255.0.21 255.255.255.255 10.254.0.3" in commands
    assert " neighbor 10.255.0.11 route-reflector-client" in commands
    assert " neighbor 10.255.0.21 route-reflector-client" in commands


def test_frr_switch_config_renders_loopback_ibgp_and_underlay_interfaces():
    payload = management_payload()
    payload["spec"]["switch_bgp"].update({
        "vendor": "sonic",
        "device_id": "leaf-01",
    })
    payload["spec"]["fabric_topology"] = {
        "enabled": True,
        "underlay_cidr": "10.254.0.0/16",
        "loopback_cidr": "10.255.0.0/16",
        "ibgp_mode": "spine_route_reflector",
        "devices": [
            {"id": "spine-01", "role": "spine", "loopback": "10.255.0.1/32"},
            {"id": "leaf-01", "role": "leaf", "loopback": "10.255.0.11/32"},
        ],
        "links": [{"id": "spine-leaf-01", "cidr": "10.254.0.0/31", "endpoints": [
            {"device_id": "spine-01", "ip": "10.254.0.0", "interface": "Ethernet1/1"},
            {"device_id": "leaf-01", "ip": "10.254.0.1", "interface": "Ethernet1/1"}]}],
    }
    plan = plan_network_fabric(payload)
    config = switch_fabric.render_switch_bgp_config(plan) + switch_fabric._fabric_frr_config(plan)
    assert "interface Ethernet1/1" in config
    assert "ip address 10.254.0.1/31" in config
    assert "interface lo" in config
    assert "ip address 10.255.0.11/32" in config
    assert "ip route 10.255.0.1/32 10.254.0.0" in config
    assert "neighbor 10.255.0.1 remote-as 65000" in config
    assert "neighbor 10.255.0.1 update-source lo" in config


def test_switch_fleet_accepts_fabric_only_spine_and_leaf_devices(monkeypatch):
    payload = _fleet_payload()
    payload["spec"]["routing"]["bgp"]["peers"] = []
    for device in payload["spec"]["switch_bgp"]["devices"]:
        device["neighbors"] = []
    payload["spec"]["fabric_topology"] = {
        "enabled": True,
        "underlay_cidr": "10.254.0.0/16",
        "loopback_cidr": "10.255.0.0/16",
        "ibgp_mode": "spine_route_reflector",
        "devices": [
            {"id": "spine-01", "role": "spine", "loopback": "10.255.0.1/32"},
            {"id": "leaf-01", "role": "leaf", "loopback": "10.255.0.11/32"},
        ],
        "links": [{"id": "spine-leaf", "cidr": "10.254.0.0/31", "endpoints": [
            {"device_id": "spine-01", "ip": "10.254.0.0", "interface": "Ethernet1/1"},
            {"device_id": "leaf-01", "ip": "10.254.0.1", "interface": "Ethernet1/1"}]}],
    }
    observed = []

    def fake_apply(value, **kwargs):
        switch = value["spec"]["switch_bgp"]
        observed.append((switch["device_id"], switch["router_id"], switch["neighbors"]))
        return {"switch_bgp_verified": True, "switch_bgp_gate_ready": True, "side_effects": False}

    monkeypatch.setattr(switch_fabric, "apply_switch_bgp", fake_apply)
    result = switch_fabric.apply_switch_bgp_fleet(
        payload, mode="status", deployment_id="nf-fabric-only"
    )
    assert observed == [
        ("spine-01", "10.255.0.1", []),
        ("leaf-01", "10.255.0.11", []),
    ]
    assert result["switch_fabric_verified"] is True


def test_direct_switch_apply_fails_closed_without_fabric_device_identity():
    plan = plan_network_fabric(fabric_topology_payload())
    with pytest.raises(SwitchFabricError) as error:
        switch_fabric._fabric_device(plan)
    assert error.value.code == "NETWORK_FABRIC_SWITCH_TOPOLOGY_DEVICE_REQUIRED"
