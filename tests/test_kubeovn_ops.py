import pytest

import apps.target_agent.kubeovn_ops as ops


def test_subnet_manifest_carries_vpc_cidr_and_family():
    manifest = ops.subnet_manifest(
        {
            "name": "vnf-subnet",
            "vpc": "vnf-vpc",
            "cidr": "10.20.0.0/24",
            "gateway": "10.20.0.1",
            "provider": "ovn",
        }
    )
    assert manifest["kind"] == "Subnet"
    assert manifest["spec"] == {
        "vpc": "vnf-vpc",
        "cidrBlock": "10.20.0.0/24",
        "protocol": "IPv4",
        "gateway": "10.20.0.1",
        "provider": "ovn",
    }


def test_subnet_rejects_gateway_outside_cidr_and_bad_provider():
    for payload in (
        {"name": "s", "cidr": "10.20.0.0/24", "gateway": "10.21.0.1"},
        {"name": "s", "cidr": "10.20.0.0/24", "provider": "calico"},
        {"name": "s", "cidr": "not-a-cidr"},
    ):
        with pytest.raises(ops.KubeOvnOperationError):
            ops.subnet_manifest(payload)


def test_create_subnet_applies_the_manifest(monkeypatch):
    calls = []

    def fake_apply(manifest, timeout=90):
        calls.append(manifest)
        return {"available": True, "output": "configured"}

    monkeypatch.setattr(ops, "_apply", fake_apply)
    result = ops.create_subnet({"name": "vnf-subnet", "cidr": "10.20.0.0/24"})
    assert result["available"] is True
    assert result["operation"] == "create_subnet"
    assert calls[0]["apiVersion"] == "kubeovn.io/v1"
    assert calls[0]["metadata"]["name"] == "vnf-subnet"


def test_create_vpc_is_a_noop_spec_object(monkeypatch):
    calls = []

    def fake_apply(manifest, timeout=90):
        calls.append(manifest)
        return {"available": True, "output": "configured"}

    monkeypatch.setattr(ops, "_apply", fake_apply)
    result = ops.create_vpc({"name": "vnf-vpc"})
    assert result["available"] is True
    assert calls[0]["spec"] == {}
