import pytest

from packages.agent_contracts.customer_peering import (
    CustomerPeeringError,
    render_customer_edge_frr,
    validate_customer_edge,
)


def _spec():
    return {
        "border_leaf_id": "bl-01",
        "local_asn": 65010,
        "router_id": "192.0.2.1",
        "vrf": "customer-a",
        "peers": [{
            "name": "customer-pe-01",
            "local_ip": "198.51.100.1",
            "peer_ip": "198.51.100.2",
            "peer_asn": 65100,
            "import_policy": "CUSTOMER-IN",
            "export_policy": "CUSTOMER-OUT",
            "max_prefix": 5000,
            "address_families": ["ipv4"],
            "bfd": True,
        }],
    }


def test_customer_pe_is_terminated_on_border_leaf_only():
    plan = validate_customer_edge(_spec(), {"bl-01": {"role": "border_leaf"}})
    assert plan["target_switch_id"] == "bl-01"
    assert plan["session_class"] == "customer_edge"


@pytest.mark.parametrize("role", ["spine", "leaf", "gateway"])
def test_customer_pe_rejects_non_border_leaf_targets(role):
    with pytest.raises(CustomerPeeringError, match="TARGET_MUST_BE_BORDER_LEAF"):
        validate_customer_edge(_spec(), {"bl-01": {"role": role}})


def test_customer_pe_requires_explicit_route_policies_and_max_prefix():
    spec = _spec()
    del spec["peers"][0]["import_policy"]
    with pytest.raises(CustomerPeeringError, match="IMPORT_POLICY_REQUIRED"):
        validate_customer_edge(spec, {"bl-01": {"role": "border_leaf"}})


def test_customer_pe_renderer_rejects_non_border_leaf_plan():
    with pytest.raises(CustomerPeeringError, match="RENDER_TARGET_MUST_BE_BORDER_LEAF"):
        render_customer_edge_frr({"session_class": "customer_edge", "target_role": "spine"})


def test_customer_pe_render_includes_policy_and_max_prefix():
    plan = validate_customer_edge(_spec(), {"bl-01": {"role": "border_leaf"}})
    config = render_customer_edge_frr(plan)
    assert "neighbor 198.51.100.2 remote-as 65100" in config
    assert "neighbor 198.51.100.2 maximum-prefix 5000" in config
    assert "neighbor 198.51.100.2 route-map CUSTOMER-IN in" in config
    assert "neighbor 198.51.100.2 route-map CUSTOMER-OUT out" in config
