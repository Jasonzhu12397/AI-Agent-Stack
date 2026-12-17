from __future__ import annotations

from packages.agent_contracts.bmc_network import bmc_network_findings
from packages.agent_contracts.eph_network import eph_network_state
from packages.agent_contracts.infra_networks import plan_infra_networks, render_role_network_data


def _profile():
    return plan_infra_networks({"networks": [
        {
            "name": "control", "role": "control", "interface": "eno1",
            "cidr": "10.0.0.0/24", "ip_pools": [{"start": "10.0.0.100", "end": "10.0.0.120"}],
            "host_roles": ["control_plane", "worker", "storage"],
        },
        {
            "name": "data", "role": "data", "interface": "eno2",
            "cidr": "10.20.0.0/24", "ip_pools": [{"start": "10.20.0.100", "end": "10.20.0.120"}],
            "host_roles": ["control_plane", "worker", "storage"],
        },
        {
            "name": "bmc-oob", "role": "bmc", "interface": "eno3",
            "cidr": "192.168.50.0/24",
            "ip_pools": [{"start": "192.168.50.100", "end": "192.168.50.120"}],
            "host_roles": [],
        },
    ]})


def test_bmc_oob_is_not_in_target_cloud_init_network_data():
    plan = _profile()

    worker = render_role_network_data(plan, "worker")
    eph = eph_network_state(
        plan,
        addresses={"control": "10.0.0.10/24", "bmc": "192.168.50.10/24"},
    )

    assert "eno3" not in str(worker)
    assert "eno3" in str(eph)


def test_bmc_endpoints_are_checked_against_oob_not_control_or_pxe():
    plan = _profile()
    fleet = [
        {"name": "worker-1", "bmc_address": "redfish+https://192.168.50.11/redfish/v1"},
        {"name": "worker-2", "bmc_address": "redfish+https://10.0.0.11/redfish/v1"},
    ]

    result = bmc_network_findings(fleet, plan)

    assert result["machines"][0]["code"] == ""
    assert result["machines"][1]["code"] == "BMC_OFF_OOB_NETWORK"
