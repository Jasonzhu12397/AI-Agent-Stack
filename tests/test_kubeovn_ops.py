import json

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


def test_attachment_pairs_a_namespaced_nad_with_a_matching_subnet(monkeypatch):
    calls = []

    def fake_apply(manifest, timeout=90):
        calls.append(manifest)
        return {"available": True, "output": "configured"}

    monkeypatch.setattr(ops, "_apply", fake_apply)
    result = ops.create_attachment(
        {
            "name": "vnf-net",
            "namespace": "tenant-a",
            "cidr": "10.66.0.0/24",
            "gateway": "10.66.0.1",
        }
    )
    assert result["available"] is True
    assert result["provider"] == "vnf-net.tenant-a.ovn"
    attachment, subnet = calls
    assert attachment["kind"] == "NetworkAttachmentDefinition"
    assert attachment["metadata"] == {"name": "vnf-net", "namespace": "tenant-a"}
    assert '"provider":"vnf-net.tenant-a.ovn"' in attachment["spec"]["config"]
    assert subnet["kind"] == "Subnet"
    assert subnet["metadata"]["name"] == "vnf-net-tenant-a"
    assert subnet["spec"]["provider"] == "vnf-net.tenant-a.ovn"
    assert subnet["spec"]["cidrBlock"] == "10.66.0.0/24"


def test_attachment_stops_before_the_subnet_when_the_nad_is_rejected(monkeypatch):
    calls = []

    def fake_apply(manifest, timeout=90):
        calls.append(manifest)
        return {"available": False, "error": "no CRD"}

    monkeypatch.setattr(ops, "_apply", fake_apply)
    result = ops.create_attachment(
        {"name": "vnf-net", "namespace": "tenant-a", "cidr": "10.66.0.0/24"}
    )
    assert result["available"] is False
    assert result["stage"] == "network_attachment"
    assert len(calls) == 1


def test_delete_vpc_refuses_the_default_and_an_in_use_vpc(monkeypatch):
    with pytest.raises(ops.KubeOvnOperationError) as protected:
        ops.delete_vpc({"name": "ovn-cluster"})
    assert str(protected.value) == "KUBE_OVN_DEFAULT_VPC_PROTECTED"

    monkeypatch.setattr(
        ops,
        "run_kubectl",
        lambda arguments, timeout=60, max_output_bytes=0: {
            "available": True,
            "stdout": json.dumps(
                {"items": [{"spec": {"vpc": "vnf-vpc"}}]}
            ),
        },
    )
    with pytest.raises(ops.KubeOvnOperationError) as in_use:
        ops.delete_vpc({"name": "vnf-vpc"})
    assert str(in_use.value) == "KUBE_OVN_VPC_IN_USE"


def test_delete_vpc_deletes_an_unused_vpc(monkeypatch):
    calls = []
    monkeypatch.setattr(
        ops,
        "run_kubectl",
        lambda arguments, timeout=60, max_output_bytes=0: {
            "available": True,
            "stdout": json.dumps({"items": []}),
        },
    )
    monkeypatch.setattr(
        ops,
        "_delete",
        lambda arguments, timeout=60: calls.append(arguments)
        or {"available": True, "output": "deleted"},
    )
    result = ops.delete_vpc({"name": "vnf-vpc"})
    assert result["available"] is True
    assert result["operation"] == "delete_vpc"
    assert calls == [["vpc", "vnf-vpc"]]


def test_delete_vpc_reports_an_unreadable_subnet_inventory(monkeypatch):
    monkeypatch.setattr(
        ops,
        "run_kubectl",
        lambda arguments, timeout=60, max_output_bytes=0: {
            "available": False,
            "error": "forbidden",
        },
    )
    result = ops.delete_vpc({"name": "vnf-vpc"})
    assert result["available"] is False
    assert result["stage"] == "subnet_check"


def test_delete_attachment_removes_the_nad_before_the_subnet(monkeypatch):
    calls = []

    def fake_delete(arguments, timeout=60):
        calls.append(arguments)
        return {"available": True, "output": "deleted"}

    monkeypatch.setattr(ops, "_delete", fake_delete)
    result = ops.delete_attachment({"name": "vnf-net", "namespace": "tenant-a"})
    assert result["available"] is True
    assert result["operation"] == "delete_attachment"
    assert result["subnet"] == "vnf-net-tenant-a"
    assert calls == [
        ["networkattachmentdefinition", "vnf-net", "-n", "tenant-a"],
        ["subnet", "vnf-net-tenant-a"],
    ]


def test_delete_attachment_stops_when_the_nad_cannot_be_deleted(monkeypatch):
    calls = []

    def fake_delete(arguments, timeout=60):
        calls.append(arguments)
        return {"available": False, "error": "forbidden"}

    monkeypatch.setattr(ops, "_delete", fake_delete)
    result = ops.delete_attachment({"name": "vnf-net", "namespace": "tenant-a"})
    assert result["available"] is False
    assert result["stage"] == "network_attachment"
    assert len(calls) == 1


def test_attachment_requires_a_namespace_and_a_dns_label():
    with pytest.raises(ops.KubeOvnOperationError):
        ops.attachment_manifests(
            {"name": "vnf-net", "namespace": "Tenant_A", "cidr": "10.66.0.0/24"}
        )
    with pytest.raises(ops.KubeOvnOperationError):
        ops.attachment_manifests({"name": "vnf-net", "cidr": "10.66.0.0/24"})


def test_attachment_subnet_names_do_not_collide_across_namespaces():
    first, _ = ops.attachment_manifests(
        {"name": "vnf-net", "namespace": "tenant-a", "cidr": "10.66.0.0/24"}
    )
    second, subnet = ops.attachment_manifests(
        {"name": "vnf-net", "namespace": "tenant-b", "cidr": "10.67.0.0/24"}
    )
    assert first["metadata"]["name"] == second["metadata"]["name"] == "vnf-net"
    assert subnet["metadata"]["name"] == "vnf-net-tenant-b"
    assert subnet["spec"]["provider"] == "vnf-net.tenant-b.ovn"


def test_attachment_rejects_a_subnet_name_that_cannot_be_unique():
    with pytest.raises(ops.KubeOvnOperationError):
        ops.attachment_manifests({"name": "n" * 40, "namespace": "t" * 30, "cidr": "10.66.0.0/24"})
