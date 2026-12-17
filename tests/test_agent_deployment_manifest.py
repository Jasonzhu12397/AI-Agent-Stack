from __future__ import annotations

from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parents[1]
AGENTS = ROOT / "deploy" / "agents"


def documents(name: str) -> list[dict]:
    return [
        item
        for item in yaml.safe_load_all((AGENTS / name).read_text(encoding="utf-8"))
        if item
    ]


def by_kind(docs: list[dict], kind: str, name: str) -> dict:
    matches = [
        item
        for item in docs
        if item.get("kind") == kind and item.get("metadata", {}).get("name") == name
    ]
    assert len(matches) == 1
    return matches[0]


def test_eph_agent_can_read_ironic_cr_secret_service_and_ca() -> None:
    docs = documents("eph-agent.yaml")
    role = by_kind(docs, "Role", "eph-agent-ironic-observer")
    assert role["metadata"]["namespace"] == "baremetal-operator-system"
    rules = role["rules"]
    assert any(
        rule.get("resources") == ["secrets"] and "get" in rule.get("verbs", [])
        for rule in rules
    )
    assert any(
        rule.get("resources") == ["services"]
        and {"get", "list"} <= set(rule.get("verbs", []))
        for rule in rules
    )
    assert any(
        rule.get("resources") == ["ironics"] and "get" in rule.get("verbs", [])
        for rule in rules
    )

    binding = by_kind(docs, "RoleBinding", "eph-agent-ironic-observer")
    assert binding["metadata"]["namespace"] == "baremetal-operator-system"
    assert binding["roleRef"]["name"] == "eph-agent-ironic-observer"
    assert binding["subjects"] == [
        {
            "kind": "ServiceAccount",
            "name": "eph-agent",
            "namespace": "ai-agent-system",
        }
    ]


def test_eph_agent_discovers_ironic_and_does_not_hardcode_the_scheme() -> None:
    docs = documents("eph-agent.yaml")
    deployment = by_kind(docs, "Deployment", "eph-agent")
    container = deployment["spec"]["template"]["spec"]["containers"][0]
    env = {entry["name"]: entry for entry in container["env"]}
    assert env["IRONIC_API_DISCOVERY"]["value"] == "true"
    assert env["IRONIC_NAMESPACE"]["value"] == "baremetal-operator-system"
    assert "IRONIC_API_SCHEME" not in env


def test_target_agent_accepts_either_token_or_basic_auth_keys() -> None:
    docs = documents("target-cluster-agent.yaml")
    deployment = by_kind(docs, "Deployment", "target-agent")
    container = deployment["spec"]["template"]["spec"]["containers"][0]
    env = {entry["name"]: entry for entry in container["env"]}
    for name in (
        "IRONIC_API_TOKEN",
        "IRONIC_API_USERNAME",
        "IRONIC_API_PASSWORD",
    ):
        source = env[name]["valueFrom"]["secretKeyRef"]
        assert source["name"] == "target-agent-credentials"
        assert source["optional"] is True


def test_ironic_namespace_exists_before_the_eph_role_is_applied() -> None:
    eph_docs = documents("eph-agent.yaml")
    first = eph_docs[0]
    assert first["kind"] == "Namespace"
    assert first["metadata"]["name"] == "baremetal-operator-system"
    base_docs = documents("namespace.yaml")
    assert {
        item["metadata"]["name"]
        for item in base_docs
        if item.get("kind") == "Namespace"
    } == {"ai-agent-system", "ai-agent-inventory"}


def test_target_agent_mounts_an_optional_ironic_ca_bundle() -> None:
    docs = documents("target-cluster-agent.yaml")
    pod_spec = by_kind(docs, "Deployment", "target-agent")["spec"]["template"]["spec"]
    volumes = {volume["name"]: volume for volume in pod_spec["volumes"]}
    ca_volume = volumes["target-ironic-ca"]
    assert ca_volume["secret"]["secretName"] == "target-agent-ironic-ca"
    assert ca_volume["secret"]["optional"] is True
    container = pod_spec["containers"][0]
    env = {entry["name"]: entry for entry in container["env"]}
    assert env["IRONIC_API_CA_FILE"]["value"] == "/etc/agent/ironic-ca/ca.crt"
    assert env["IRONIC_API_CA_OPTIONAL"]["value"] == "true"
    mounts = {mount["name"]: mount for mount in container["volumeMounts"]}
    assert mounts["target-ironic-ca"]["mountPath"] == "/etc/agent/ironic-ca"
    assert mounts["target-ironic-ca"]["readOnly"] is True
