import pytest

from packages.agent_contracts.infra_networks import (
    InfraNetworkError,
    _network,
    plan_infra_networks,
    render_sriov_node_policies,
)

_PCI = "0000:3b:00.0"


def _network_payload(**overrides):
    payload = {
        "name": "data",
        "role": "sriov",
        "pci_addresses": [_PCI],
        "num_vfs": 8,
        "interface": "ens1f0",
        "cidr": "10.20.0.0/24",
        "ip_pools": [{"start": "10.20.0.10", "end": "10.20.0.30"}],
        "host_roles": ["worker"],
    }
    payload.update(overrides)
    return payload


def test_dpdk_normalizes_to_vfio_pci_policy():
    network = _network(_network_payload(data_plane="dpdk"), 0)
    assert network["data_plane"] == "vfio-pci"
    policy = render_sriov_node_policies({"networks": [network]})[0]
    assert policy["spec"]["deviceType"] == "vfio-pci"
    assert policy["spec"]["nicSelector"]["rootDevices"] == [_PCI]


def test_plain_sriov_stays_on_netdevice():
    network = _network(_network_payload(), 0)
    assert network["data_plane"] == "netdevice"
    policy = render_sriov_node_policies({"networks": [network]})[0]
    assert policy["spec"]["deviceType"] == "netdevice"


def test_dpdk_requires_the_sriov_role():
    with pytest.raises(InfraNetworkError) as error:
        _network(_network_payload(role="control", data_plane="dpdk"), 0)
    assert error.value.args[0] == "INFRA_NETWORK_DATA_PLANE_REQUIRES_SRIOV"


def test_unknown_data_plane_is_rejected():
    with pytest.raises(InfraNetworkError) as error:
        _network(_network_payload(data_plane="userspace"), 0)
    assert error.value.args[0] == "INFRA_NETWORK_DATA_PLANE_INVALID"


def _four_plane_profile(roce_members=None):
    return {
        "networks": [
            {
                "name": "control", "role": "control", "bond": {
                    "name": "bond-control", "interfaces": ["eno1", "eno2"]
                }, "cidr": "10.10.0.0/24",
                "ip_pools": [{"start": "10.10.0.10", "end": "10.10.0.30"}],
                "host_roles": ["control_plane", "worker"],
            },
            {
                "name": "data", "role": "data", "bond": {
                    "name": "bond-data", "interfaces": ["ens1f0", "ens1f1"]
                }, "cidr": "10.20.0.0/24",
                "ip_pools": [{"start": "10.20.0.10", "end": "10.20.0.30"}],
                "host_roles": ["control_plane", "worker"],
            },
            {
                "name": "roce", "role": "roce", "bond": {
                    "name": "bond-roce", "interfaces": roce_members or ["ens5f0", "ens5f1"]
                }, "cidr": "10.30.0.0/24",
                "ip_pools": [{"start": "10.30.0.10", "end": "10.30.0.30"}],
                "host_roles": ["worker"],
            },
        ]
    }


def test_roce_role_uses_a_dedicated_bond():
    plan = plan_infra_networks(_four_plane_profile())
    roce = next(item for item in plan["networks"] if item["role"] == "roce")
    assert roce["bond"]["name"] == "bond-roce"


def test_roce_role_requires_bond_roce():
    profile = _four_plane_profile()
    profile["networks"][2]["bond"]["name"] = "bond-data"
    with pytest.raises(InfraNetworkError) as error:
        plan_infra_networks(profile)
    assert error.value.code == "INFRA_NETWORK_STANDARD_BOND_NAME_MISMATCH"


def test_bond_members_cannot_be_shared_between_network_planes():
    profile = _four_plane_profile(["ens1f0", "ens5f1"])
    with pytest.raises(InfraNetworkError) as error:
        plan_infra_networks(profile)
    assert error.value.code == "INFRA_NETWORK_BOND_MEMBER_REUSED"


def test_roce_role_requires_a_bond_definition():
    profile = _four_plane_profile()
    profile["networks"][2]["bond"] = None
    profile["networks"][2]["interface"] = "ens5f0"
    with pytest.raises(InfraNetworkError) as error:
        plan_infra_networks(profile)
    assert error.value.code == "INFRA_NETWORK_ROCE_BOND_REQUIRED"


def test_vfio_dpdk_requires_its_own_bond():
    profile = _four_plane_profile()
    profile["networks"].append({
        "name": "dpdk",
        "role": "sriov",
        "data_plane": "dpdk",
        "bond": {"name": "bond-dpdk", "interfaces": ["ens7f0", "ens7f1"]},
        "pci_addresses": [_PCI],
        "host_roles": ["worker"],
    })
    plan = plan_infra_networks(profile)
    dpdk = next(item for item in plan["networks"] if item["role"] == "sriov")
    assert dpdk["data_plane"] == "vfio-pci"
    assert dpdk["bond"]["name"] == "bond-dpdk"


def test_vfio_dpdk_without_bond_is_rejected():
    profile = _four_plane_profile()
    profile["networks"].append({
        "name": "dpdk",
        "role": "sriov",
        "data_plane": "dpdk",
        "interface": "ens7f0",
        "pci_addresses": [_PCI],
        "host_roles": ["worker"],
    })
    with pytest.raises(InfraNetworkError) as error:
        plan_infra_networks(profile)
    assert error.value.code == "INFRA_NETWORK_DPDK_BOND_REQUIRED"

