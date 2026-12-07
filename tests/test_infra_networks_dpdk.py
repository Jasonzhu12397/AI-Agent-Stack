import pytest

from packages.agent_contracts.infra_networks import (
    InfraNetworkError,
    _network,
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
