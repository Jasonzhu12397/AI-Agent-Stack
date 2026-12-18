import pytest

from packages.agent_contracts.infra_networks import (
    InfraNetworkError,
    plan_infra_networks,
)


def _flat_profile() -> dict:
    # Nine operator-named segments, mirroring a CNIS/CAF parameter sheet:
    # only three carry platform roles, the rest are plain user-named VLANs.
    return {
        "networks": [
            {
                "name": "my-internal",
                "role": "control",
                "vlan": 3330,
                "interface": "bond-control",
                "ip_pools": [
                    {"start": "10.0.14.71", "end": "10.0.14.232", "prefix": 24}
                ],
            },
            {
                "name": "my-prov",
                "role": "provisioning",
                "interface": "eno1",
                "gateway_ipv4": "172.18.4.254",
                "ip_pools": [{"start": "172.18.4.4", "end": "172.18.4.7", "prefix": 24}],
            },
            {
                "name": "site-a-repl",
                "vlan": 3648,
                "ip_pools": [{"start": "10.0.74.4", "end": "10.0.74.62", "prefix": 26}],
            },
            {
                "name": "site-a-san",
                "vlan": 3649,
                "ip_pools": [
                    {"start": "10.0.65.71", "end": "10.0.65.232", "prefix": 24}
                ],
            },
            {
                "name": "storage-mgmt",
                "vlan": 71,
                "gateway_ipv4": "172.18.41.1",
                "ip_pools": [
                    {"start": "172.18.41.4", "end": "172.18.41.232", "prefix": 24}
                ],
                "allocations": {"node-1": {"ipv4": "172.18.41.4"}},
            },
            {
                "name": "oam",
                "vlan": 3400,
                "gateway_ipv4": "10.130.61.113",
                "ip_pools": [
                    {"start": "10.130.61.120", "end": "10.130.61.124", "prefix": 28}
                ],
            },
            {
                "name": "ecfe-oam",
                "vlan": 3402,
                "gateway_ipv4": "10.130.62.129",
                "ip_pools": [
                    {"start": "10.130.62.132", "end": "10.130.62.254", "prefix": 25}
                ],
            },
            {
                "name": "ecfe-traffic",
                "role": "data",
                "vlan": 3404,
                "interface": "bond-data",
                "gateway_ipv4": "10.130.97.129",
                "ip_pools": [
                    {"start": "10.130.97.132", "end": "10.130.97.254", "prefix": 25}
                ],
            },
            {
                "name": "signalling",
                "vlan": 3405,
                "gateway_ipv4": "10.130.63.1",
                "ip_pools": [
                    {"start": "10.130.63.4", "end": "10.130.63.126", "prefix": 25}
                ],
            },
        ]
    }


def test_plan_accepts_nine_user_named_segments():
    plan = plan_infra_networks(_flat_profile())
    networks = plan["networks"]
    assert [network["name"] for network in networks] == [
        "my-internal",
        "my-prov",
        "site-a-repl",
        "site-a-san",
        "storage-mgmt",
        "oam",
        "ecfe-oam",
        "ecfe-traffic",
        "signalling",
    ]
    assert [network["role"] for network in networks] == [
        "control",
        "provisioning",
        "secondary",
        "secondary",
        "secondary",
        "secondary",
        "secondary",
        "data",
        "secondary",
    ]


def test_cidr_is_derived_from_first_pool_for_every_role():
    plan = plan_infra_networks(_flat_profile())
    by_name = {network["name"]: network for network in plan["networks"]}
    assert by_name["my-internal"]["cidr"] == "10.0.14.0/24"
    assert by_name["my-prov"]["cidr"] == "172.18.4.0/24"
    assert by_name["oam"]["cidr"] == "10.130.61.112/28"
    assert by_name["ecfe-traffic"]["cidr"] == "10.130.97.128/25"
    assert by_name["signalling"]["cidr"] == "10.130.63.0/25"


def test_host_roles_default_per_role():
    plan = plan_infra_networks(_flat_profile())
    by_name = {network["name"]: network for network in plan["networks"]}
    assert by_name["my-internal"]["host_roles"] == ["control_plane"]
    assert by_name["ecfe-traffic"]["host_roles"] == ["worker"]
    assert by_name["my-prov"]["host_roles"] == ["control_plane", "worker"]
    assert by_name["site-a-repl"]["host_roles"] == [
        "control_plane",
        "worker",
        "storage",
    ]


def test_allocations_are_validated_and_recorded():
    plan = plan_infra_networks(_flat_profile())
    by_name = {network["name"]: network for network in plan["networks"]}
    assert by_name["storage-mgmt"]["allocations"] == {"node-1": "172.18.41.4"}


def test_allocation_outside_pool_is_rejected():
    profile = _flat_profile()
    profile["networks"][4]["allocations"] = {"node-1": {"ipv4": "172.18.41.240"}}
    with pytest.raises(InfraNetworkError) as excinfo:
        plan_infra_networks(profile)
    assert excinfo.value.code == "INFRA_NETWORK_ALLOCATION_OUTSIDE_POOL"


def test_allocation_outside_cidr_is_rejected():
    profile = _flat_profile()
    profile["networks"][4]["allocations"] = {"node-1": {"ipv4": "172.19.0.1"}}
    with pytest.raises(InfraNetworkError) as excinfo:
        plan_infra_networks(profile)
    assert excinfo.value.code == "INFRA_NETWORK_ALLOCATION_OUTSIDE_CIDR"


def test_unknown_role_is_still_rejected():
    profile = _flat_profile()
    profile["networks"][0]["role"] = "management"
    with pytest.raises(InfraNetworkError) as excinfo:
        plan_infra_networks(profile)
    assert excinfo.value.code == "INFRA_NETWORK_ROLE_INVALID"


def test_duplicate_secondary_segments_need_distinct_names():
    profile = _flat_profile()
    profile["networks"][2]["name"] = "site-a-san"
    with pytest.raises(InfraNetworkError) as excinfo:
        plan_infra_networks(profile)
    assert excinfo.value.code == "INFRA_NETWORK_NAME_DUPLICATE"
