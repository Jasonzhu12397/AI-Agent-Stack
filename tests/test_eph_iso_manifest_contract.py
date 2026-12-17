from __future__ import annotations

import importlib.util
import os
import subprocess
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parents[1]
MANIFEST_DIR = ROOT / "eph-iso" / "manifests"
IMAGE = "registry.example.test/ai-agent-stack/eph-agent@sha256:" + "a" * 64


def _load_iso_bootstrap():
    path = ROOT / "eph-iso" / "bootstrap.py"
    spec = importlib.util.spec_from_file_location("eph_iso_bootstrap", path)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def _documents(path: Path) -> list[dict]:
    return [item for item in yaml.safe_load_all(path.read_text(encoding="utf-8")) if item]


def test_iso_manifests_have_a_consistent_namespace_and_identity_contract() -> None:
    namespaces = _documents(MANIFEST_DIR / "namespace.yaml")
    rbac = _documents(MANIFEST_DIR / "rbac.yaml")
    deployment_docs = _documents(MANIFEST_DIR / "eph-agent.yaml")

    assert {item["metadata"]["name"] for item in namespaces} == {
        "ai-agent-system",
        "metal3",
        "baremetal-operator-system",
    }
    service_accounts = [
        item for item in rbac if item["kind"] == "ServiceAccount"
    ]
    assert len(service_accounts) == 1
    assert service_accounts[0]["metadata"] == {
        "name": "eph-agent",
        "namespace": "ai-agent-system",
    }

    deployment = deployment_docs[0]
    assert deployment["metadata"]["namespace"] == "ai-agent-system"
    pod_spec = deployment["spec"]["template"]["spec"]
    assert pod_spec["serviceAccountName"] == "eph-agent"
    container = pod_spec["containers"][0]
    assert container["image"].count("REPLACE_WITH_REGISTRY/ai-agent-eph-agent:VERSION") == 1
    env_names = {entry["name"] for entry in container["env"]}
    assert set(_load_iso_bootstrap().REQUIRED_AGENT_ENVIRONMENT) <= env_names
    assert env_names >= {"IRONIC_API_DISCOVERY", "IRONIC_NAMESPACE"}
    ironic_roles = [
        item
        for item in rbac
        if item["kind"] == "Role"
        and item["metadata"]["name"] == "eph-agent-ironic-observer"
    ]
    assert len(ironic_roles) == 1
    assert ironic_roles[0]["metadata"]["namespace"] == "baremetal-operator-system"
    assert ironic_roles[0]["rules"] == [
        {"apiGroups": [""], "resources": ["secrets"], "verbs": ["get"]},
        {"apiGroups": [""], "resources": ["services"], "verbs": ["get", "list"]},
        {"apiGroups": ["ironic.metal3.io"], "resources": ["ironics"], "verbs": ["get"]},
    ]
    ironic_bindings = [
        item
        for item in rbac
        if item["kind"] == "RoleBinding"
        and item["metadata"]["name"] == "eph-agent-ironic-observer"
    ]
    assert len(ironic_bindings) == 1
    binding = ironic_bindings[0]
    assert binding["metadata"]["namespace"] == "baremetal-operator-system"
    assert binding["roleRef"]["name"] == "eph-agent-ironic-observer"
    assert binding["subjects"] == [
        {
            "kind": "ServiceAccount",
            "name": "eph-agent",
            "namespace": "ai-agent-system",
        }
    ]
    assert pod_spec["volumes"][0]["secret"]["secretName"] == "eph-agent-mtls"


def test_iso_bootstrap_replaces_only_a_digest_pinned_image() -> None:
    module = _load_iso_bootstrap()
    template = (MANIFEST_DIR / "eph-agent.yaml").read_text(encoding="utf-8")
    rendered = module.validate_deployment_manifest(template, IMAGE)
    assert IMAGE in rendered
    assert "REPLACE_WITH_REGISTRY/ai-agent-eph-agent:VERSION" not in rendered

    try:
        module.validate_deployment_manifest(template, "registry.example.test/eph-agent:latest")
    except module.BootstrapError as error:
        assert str(error) == "AGENT_IMAGE_NOT_PINNED_BY_DIGEST"
    else:
        raise AssertionError("A mutable image tag must be rejected")


def test_iso_manifest_installer_populates_the_bootstrap_runtime_directory(tmp_path: Path) -> None:
    script = ROOT / "eph-iso" / "install-runtime.sh"
    environment = {**os.environ, "DESTDIR": str(tmp_path)}
    subprocess.run(["sh", str(script)], check=True, env=environment)

    installed = tmp_path / "usr" / "share" / "ai-agent-studio" / "eph-manifests"
    assert {path.name for path in installed.iterdir()} == {
        "namespace.yaml",
        "rbac.yaml",
        "eph-agent.yaml",
    }
    assert (tmp_path / "usr/local/sbin/eph-bootstrap").read_bytes() == (
        ROOT / "eph-iso/bootstrap.py"
    ).read_bytes()
    assert (tmp_path / "usr/local/lib/ai-agent-stack/local_registry.py").read_bytes() == (
        ROOT / "eph-iso/local_registry.py"
    ).read_bytes()
    user_data = (ROOT / "eph-iso/examples/cloud-init/user-data").read_text(
        encoding="utf-8"
    )
    assert "python3 /usr/local/sbin/eph-bootstrap" in user_data


def test_runtime_renderer_uses_the_iso_service_account_and_namespace() -> None:
    from apps.eph_agent.bootstrap_renderer import render_agent_deployment

    spec = {
        "node_name": "eph-bootstrap-01",
        "kubernetes_version": "v1.31.0",
        "node_ip": "192.0.2.10",
        "pod_cidr": "10.244.0.0/16",
        "service_cidr": "10.96.0.0/12",
        "ntp_servers": ["192.0.2.123"],
        "agent": {
            "control_url": "https://control.example.test",
            "image": IMAGE,
            "mtls_secret_ref": "eph-agent-mtls",
            "agent_id": "0b8a5dc2-6f6f-4b4e-9a4c-3f6a1b7c8d90",
            "installation_id": "1f0c2a44-8b1d-4c3e-8f5a-2b6c9d0e1f22",
        },
    }
    deployment = render_agent_deployment(spec)
    assert deployment["metadata"]["namespace"] == "ai-agent-system"
    pod_spec = deployment["spec"]["template"]["spec"]
    assert pod_spec["serviceAccountName"] == "eph-agent"
    assert pod_spec["volumes"][0]["secret"]["secretName"] == "eph-agent-mtls"
