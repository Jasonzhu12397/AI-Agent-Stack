from pathlib import Path

import pytest

import apps.target_agent.control_stack_install as install


def test_vendored_control_stack_includes_kyverno(tmp_path: Path):
    repository = Path(__file__).resolve().parent.parent
    directory = repository / "deploy" / "offline" / "addons" / "control-stack"
    documents = install._load_manifests(directory / "kyverno.yaml")
    deployments = {
        item.get("metadata", {}).get("name")
        for item in documents
        if item.get("kind") == "Deployment"
    }
    assert deployments == {
        "kyverno-admission-controller",
        "kyverno-background-controller",
        "kyverno-cleanup-controller",
        "kyverno-reports-controller",
    }


def test_default_plan_orders_cert_manager_before_capi_and_kyverno():
    plan = install._plan({})
    names = [component.name for component in plan]
    assert names[0] == "cert-manager"
    assert names[-1] == "kyverno"
    assert names.index("capi-core") < names.index("capm3")


def test_plan_rejects_unknown_and_duplicate_components():
    with pytest.raises(install.ControlStackInstallError) as unknown:
        install._plan({"components": ["cert-manager", "not-real"]})
    assert unknown.value.code == "CONTROL_STACK_COMPONENT_UNKNOWN"
    with pytest.raises(install.ControlStackInstallError) as duplicated:
        install._plan({"components": ["cert-manager", "cert-manager"]})
    assert duplicated.value.code == "CONTROL_STACK_COMPONENTS_DUPLICATED"


def test_manifest_loader_expands_kustomize_defaults(tmp_path: Path):
    path = tmp_path / "component.yaml"
    path.write_text(
        "apiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: demo\n"
        "spec:\n  template:\n    spec:\n      containers:\n"
        "        - args:\n            - --diagnostics-address=${CAPI_DIAGNOSTICS_ADDRESS:=:8443}\n",
        encoding="utf-8",
    )
    documents = install._load_manifests(path)
    args = documents[0]["spec"]["template"]["spec"]["containers"][0]["args"]
    assert args == ["--diagnostics-address=:8443"]


def test_install_skips_a_ready_component(monkeypatch):
    component = install.ControlStackComponent("cert-manager", (("cert-manager", "cert-manager"),))
    applied = []
    monkeypatch.setattr(install, "_plan", lambda payload: [component])
    monkeypatch.setattr(
        install,
        "_component_ready",
        lambda item: (True, [{"name": "cert-manager", "ready": True}]),
    )
    monkeypatch.setattr(install, "_apply", lambda path, lease_lost_event: applied.append(path))
    result = install.install_control_stack({})
    assert result["available"] is True
    assert result["components"][0]["action"] == "already_ready"
    assert applied == []


def test_install_applies_and_waits_for_a_component(monkeypatch, tmp_path: Path):
    component = install.ControlStackComponent("cert-manager", (("cert-manager", "cert-manager"),))
    path = tmp_path / "cert-manager.yaml"
    path.write_text("apiVersion: v1\nkind: Namespace\nmetadata:\n  name: cert-manager\n")
    calls = {"count": 0}

    def readiness(item):
        calls["count"] += 1
        ready = calls["count"] >= 3
        return ready, [{"name": "cert-manager", "ready": ready}]

    clock = [0.0]

    def sleep(seconds):
        clock[0] += seconds

    monkeypatch.setattr(install, "_plan", lambda payload: [component])
    monkeypatch.setattr(install, "_component_ready", readiness)
    monkeypatch.setattr(install, "_manifest_path", lambda name, directory: path)
    monkeypatch.setattr(
        install,
        "_apply",
        lambda manifest, lease_lost_event: {"available": True, "output": "namespace/cert-manager"},
    )
    result = install.install_control_stack(
        {},
        directory=tmp_path,
        sleep=sleep,
        monotonic=lambda: clock[0],
    )
    assert result["available"] is True
    assert result["components"][0]["action"] == "applied"


def test_install_reports_an_apply_failure_without_claiming_success(monkeypatch, tmp_path: Path):
    component = install.ControlStackComponent("cert-manager", (("cert-manager", "cert-manager"),))
    path = tmp_path / "cert-manager.yaml"
    path.write_text("apiVersion: v1\nkind: Namespace\nmetadata:\n  name: cert-manager\n")
    monkeypatch.setattr(install, "_plan", lambda payload: [component])
    monkeypatch.setattr(install, "_component_ready", lambda item: (False, []))
    monkeypatch.setattr(install, "_manifest_path", lambda name, directory: path)
    monkeypatch.setattr(
        install,
        "_apply",
        lambda manifest, lease_lost_event: {"available": False, "error": "forbidden"},
    )
    result = install.install_control_stack({}, directory=tmp_path)
    assert result["available"] is False
    assert result["stage"] == "cert-manager"
    assert result["error"] == "forbidden"
