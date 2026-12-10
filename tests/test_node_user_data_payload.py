from uuid import uuid4

from packages.agent_contracts.orchestration import build_payload


def test_node_user_data_is_forwarded_from_spec() -> None:
    payload = build_payload(
        uuid4(),
        "target.worker.provision",
        {"node_user_data": {"host_role": "worker", "admin_user": "ops"}},
    )

    assert payload["node_user_data"] == {"host_role": "worker", "admin_user": "ops"}


def test_node_user_data_is_forwarded_from_worker_config() -> None:
    payload = build_payload(
        uuid4(),
        "target.worker.provision",
        {"worker_provisioning": {"node_user_data": {"host_role": "worker"}}},
    )

    assert payload["node_user_data"] == {"host_role": "worker"}


def test_top_level_node_user_data_wins_over_worker_config() -> None:
    payload = build_payload(
        uuid4(),
        "target.worker.provision",
        {
            "node_user_data": {"admin_user": "top"},
            "worker_provisioning": {"node_user_data": {"admin_user": "nested"}},
        },
    )

    assert payload["node_user_data"] == {"admin_user": "top"}
