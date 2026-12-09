"""The overlay choice must survive the deployment payload whitelist."""

import uuid

from packages.agent_contracts.orchestration import build_payload


def test_vxlan_choice_reaches_the_target_network_action() -> None:
    payload = build_payload(
        uuid.uuid4(),
        "target.network.apply",
        {
            "cluster_name": "lab",
            "kube_ovn": {"enabled": True, "tunnel_type": "vxlan"},
        },
    )
    assert payload["kube_ovn"] == {"enabled": True, "tunnel_type": "vxlan"}
