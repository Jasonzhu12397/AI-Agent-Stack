from __future__ import annotations

import apps.target_agent.main as target_main


def test_kubeovn_deploy_is_reachable_and_returns_evidence(monkeypatch) -> None:
    calls = []

    def fake_deploy(config, *, runner, lease_lost_event=None):
        calls.append(config)
        return {
            "kubeovn_operator_enabled": True,
            "kubeovn_operator_ready": True,
            "kubeovn_node_ips": "10.0.0.10",
            "side_effects": True,
        }

    monkeypatch.setattr(target_main, "execute_kubeovn_operator", fake_deploy)
    result = target_main.execute(
        {"action": "target.kubeovn.deploy", "payload": {"node_ips": ["10.0.0.10"]}}
    )
    assert result["status"] == "succeeded"
    assert result["output"]["kubeovn_operator_ready"] is True
    assert result["side_effects"] is True
    assert calls == [{"node_ips": ["10.0.0.10"]}]


def test_network_apply_deploys_kubeovn_before_kubevirt(monkeypatch) -> None:
    order = []

    class Plan:
        pass

    monkeypatch.setattr(target_main, "plan_network_stack", lambda spec: Plan())
    monkeypatch.setattr(
        target_main,
        "verify_write_permissions",
        lambda *args, **kwargs: None,
    )
    monkeypatch.setattr(
        target_main,
        "apply_network_stack",
        lambda *args, **kwargs: {"side_effects": True},
    )
    monkeypatch.setattr(
        target_main,
        "wait_for_network_stack_ready",
        lambda *args, **kwargs: {},
    )
    monkeypatch.setattr(
        target_main,
        "_validated_checkpoint_evidence",
        lambda *args, **kwargs: {},
    )
    monkeypatch.setattr(
        target_main,
        "execute_storage_addon",
        lambda *args, **kwargs: {},
    )
    monkeypatch.setattr(
        target_main,
        "execute_sriov_operator",
        lambda *args, **kwargs: {},
    )

    def kubeovn(config, *, runner, lease_lost_event=None):
        order.append("kube-ovn")
        return {"kubeovn_operator_ready": True}

    def kubevirt(config, *, runner, lease_lost_event=None):
        order.append("kubevirt")
        return {"kubevirt_operator_ready": True}

    monkeypatch.setattr(target_main, "execute_kubeovn_operator", kubeovn)
    monkeypatch.setattr(target_main, "execute_kubevirt_operator", kubevirt)
    command = {
        "action": "target.network.apply",
        "deployment_id": "deployment-1",
        "payload": {"namespace": "pool1"},
        "deployment_checkpoint": {"phase": "workers_ready"},
    }
    result = target_main.execute(command)
    assert result["status"] == "succeeded"
    assert order == ["kube-ovn", "kubevirt"]
    assert result["output"]["kubeovn_operator_ready"] is True
    assert result["output"]["kubevirt_operator_ready"] is True
