import json

from apps.target_agent.kubevirt_ops import KubeVirtOperationError, _vm_manifest


def test_manifest_carries_pinning_hugepages_and_networks():
    manifest = _vm_manifest(
        {
            "name": "vnf-01",
            "namespace": "pool1",
            "image": "registry.example/vnf:1",
            "cpu_cores": 4,
            "memory": "8Gi",
            "hugepages": "1Gi",
            "cpu_pinning": True,
            "sriov_network": "sriov-net",
            "kube_ovn_subnet": "vnf-subnet",
        }
    )
    spec = manifest["spec"]["template"]["spec"]
    assert spec["domain"]["cpu"]["dedicatedCPUPlacement"] is True
    assert spec["domain"]["memory"]["hugepages"]["pageSize"] == "1Gi"
    assert [network["name"] for network in spec["networks"]] == ["default", "sriov", "ovn"]
    assert spec["networks"][2]["multus"]["networkName"] == "vnf-subnet"
    assert manifest["spec"]["template"]["metadata"]["labels"]["agent-stack.io/pool"] == "pool1"


def test_manifest_rejects_unsafe_names_and_memory():
    for payload in (
        {"name": "Bad_Name", "namespace": "pool1", "image": "x"},
        {"name": "vm", "namespace": "pool1", "image": "x", "memory": "4GB"},
        {"name": "vm", "namespace": "pool1", "image": "x", "hugepages": "4Mi"},
    ):
        try:
            _vm_manifest(payload)
        except KubeVirtOperationError:
            continue
        raise AssertionError(f"payload should have been rejected: {payload}")


def test_pool_inventory_groups_vm_and_pod_namespaces(monkeypatch):
    import apps.target_agent.kubevirt_ops as ops

    def fake_items(kind, _pool_label):
        if kind == "vm":
            return (
                [
                    {
                        "name": "vnf-1",
                        "namespace": "pool1",
                        "phase": "Running",
                        "node": "n1",
                        "memory": "8Gi",
                        "app": "",
                        "pool_label": "",
                    }
                ],
                None,
            )
        return (
            [
                {
                    "name": "cnf-1",
                    "namespace": "pool2",
                    "phase": "Running",
                    "node": "n2",
                    "app": "upf",
                    "pool_label": "",
                }
            ],
            None,
        )

    monkeypatch.setattr(ops, "_workload_items", fake_items)
    result = ops.observe_workload_pools({})
    assert result["available"] is True
    roles = {pool["name"]: pool["role"] for pool in result["pools"]}
    assert roles == {"pool1": "VNF_VM", "pool2": "CNF_POD"}


def test_observe_kube_ovn_reports_the_vxlan_tunnel(monkeypatch):
    import apps.target_agent.kubevirt_ops as ops

    monkeypatch.setattr(
        ops,
        "_run",
        lambda arguments, timeout=60: {
            "available": True,
            "output": json.dumps(
                {
                    "items": [
                        {
                            "kind": "Subnet",
                            "metadata": {"name": "vnf-net-tenant-a"},
                            "spec": {},
                        }
                    ]
                }
            ),
        },
    )
    monkeypatch.setattr(
        ops,
        "_object_json",
        lambda arguments, timeout=30: {
            "spec": {
                "template": {
                    "spec": {
                        "containers": [
                            {"env": [{"name": "TUNNEL_TYPE", "value": "vxlan"}]}
                        ]
                    }
                }
            }
        },
    )
    result = ops.observe_kube_ovn()
    assert result["available"] is True
    assert result["tunnel_type"] == "vxlan"
    assert result["subnets"][0]["name"] == "vnf-net-tenant-a"


def test_delete_vm_uses_idempotent_kubernetes_delete(monkeypatch):
    import apps.target_agent.kubevirt_ops as ops

    calls = []

    def fake_run(arguments, timeout=60):
        calls.append(arguments)
        return {"available": True, "output": "deleted"}

    monkeypatch.setattr(ops, "_run", fake_run)
    result = ops.delete_vm({"name": "vnf-01", "namespace": "pool1"})
    assert result["available"] is True
    assert result["operation"] == "delete"
    assert calls == [
        [
            "delete",
            "virtualmachine",
            "vnf-01",
            "-n",
            "pool1",
            "--ignore-not-found",
        ]
    ]


def test_delete_vm_rejects_unsafe_name():
    import apps.target_agent.kubevirt_ops as ops

    try:
        ops.delete_vm({"name": "Bad_Name", "namespace": "pool1"})
    except ops.KubeVirtOperationError:
        return
    raise AssertionError("delete should reject a non-DNS name")


def test_root_disk_uses_cdi_data_volume_and_cloud_init():
    manifest = _vm_manifest(
        {
            "name": "target-01",
            "namespace": "pool1",
            "root_disk": {
                "source": "registry",
                "url": "docker://registry.example/target-node:1.0",
                "size": "24Gi",
                "storage_class": "ceph-rbd",
            },
            "cloud_init": {"user_data": "#cloud-config\nhostname: target-01\n"},
        }
    )
    spec = manifest["spec"]
    template = spec["dataVolumeTemplates"][0]
    assert template["kind"] == "DataVolume"
    assert template["metadata"]["name"] == "target-01-root"
    assert template["spec"]["source"]["registry"]["url"].endswith("target-node:1.0")
    assert template["spec"]["pvc"]["storageClassName"] == "ceph-rbd"
    assert template["spec"]["pvc"]["volumeMode"] == "Filesystem"
    volumes = spec["template"]["spec"]["volumes"]
    assert volumes[0] == {"name": "root", "dataVolume": {"name": "target-01-root"}}
    assert volumes[1]["cloudInitNoCloud"]["userData"].startswith("#cloud-config")
    disks = spec["template"]["spec"]["domain"]["devices"]["disks"]
    assert disks[0]["name"] == "root"
    assert disks[1]["name"] == "cloudinit"


def test_root_disk_rejects_an_insecure_http_url():
    try:
        _vm_manifest(
            {
                "name": "vm",
                "namespace": "pool1",
                "root_disk": {"source": "http", "url": "http://example.test/disk.qcow2"},
            }
        )
    except KubeVirtOperationError as exc:
        assert "HTTPS" in str(exc)
        return
    raise AssertionError("plain HTTP must be rejected")


def test_create_vm_refuses_a_missing_kube_ovn_network_attachment(monkeypatch):
    import apps.target_agent.kubevirt_ops as ops

    applied = []
    monkeypatch.setattr(ops, "_apply", lambda manifest: applied.append(manifest))
    monkeypatch.setattr(ops, "_attachment_probe", lambda name, namespace: False)
    result = ops.create_vm(
        {
            "name": "vnf-01",
            "namespace": "tenant-a",
            "image": "registry.example/vnf:1",
            "kube_ovn_subnet": "vnf-net",
        }
    )
    assert result["available"] is False
    assert result["error"] == "kube_ovn_network_attachment_not_found"
    assert applied == []


def test_create_vm_applies_once_the_network_attachment_exists(monkeypatch):
    import apps.target_agent.kubevirt_ops as ops

    applied = []
    monkeypatch.setattr(
        ops,
        "_apply",
        lambda manifest: applied.append(manifest) or {"available": True, "output": "applied"},
    )
    monkeypatch.setattr(ops, "_attachment_probe", lambda name, namespace: True)
    result = ops.create_vm(
        {
            "name": "vnf-01",
            "namespace": "tenant-a",
            "image": "registry.example/vnf:1",
            "kube_ovn_subnet": "vnf-net",
        }
    )
    assert result["available"] is True
    assert len(applied) == 1
    networks = applied[0]["spec"]["template"]["spec"]["networks"]
    assert networks[1]["multus"]["networkName"] == "vnf-net"


def test_create_vm_waits_for_data_volume_and_guest_agent(monkeypatch):
    import apps.target_agent.kubevirt_ops as ops

    states = {"dv": 0, "vmi": 0}
    monkeypatch.setattr(ops, "_apply", lambda manifest: {"available": True, "output": "applied"})

    def fake_object(arguments, timeout=30):
        if arguments[0] != "get":
            return None
        if arguments[1] == "datavolume":
            states["dv"] += 1
            return {"status": {"phase": "Succeeded" if states["dv"] > 1 else "Importing"}}
        states["vmi"] += 1
        conditions = []
        if states["vmi"] > 2:
            conditions = [{"type": "AgentConnected", "status": "True"}]
        return {"status": {"phase": "Running", "conditions": conditions}}

    monkeypatch.setattr(ops, "_object_json", fake_object)
    clock = [0.0]

    def monotonic():
        return clock[0]

    def sleep(seconds):
        clock[0] += seconds

    result = ops.create_vm(
        {
            "name": "target-01",
            "namespace": "pool1",
            "root_disk": {"source": "blank", "size": "20Gi"},
            "cloud_init": {"user_data": "#cloud-config\n"},
        },
        sleep=sleep,
        monotonic=monotonic,
    )
    assert result["available"] is True
    assert result["data_volume_ready"] is True
    assert result["guest_agent_connected"] is True


def test_create_vm_reports_timeout_without_claiming_readiness(monkeypatch):
    import apps.target_agent.kubevirt_ops as ops

    monkeypatch.setattr(ops, "_apply", lambda manifest: {"available": True, "output": "applied"})
    monkeypatch.setattr(ops, "_object_json", lambda arguments, timeout=30: None)
    clock = [0.0]

    result = ops.create_vm(
        {
            "name": "target-01",
            "namespace": "pool1",
            "root_disk": {"source": "blank", "size": "20Gi"},
            "cloud_init": {"user_data": "#cloud-config\n"},
            "readiness_timeout_seconds": 30,
        },
        sleep=lambda seconds: clock.__setitem__(0, clock[0] + seconds),
        monotonic=lambda: clock[0],
    )
    assert result["available"] is False
    assert result["ready"] is False
    assert result["error"] == "vm_readiness_timeout"


def test_create_vm_without_readiness_wait_is_successful_after_apply(monkeypatch):
    from apps.target_agent import kubevirt_ops as ops

    monkeypatch.setattr(ops, "_apply", lambda manifest: {"available": True, "output": "applied"})
    monkeypatch.setattr(
        ops,
        "_wait_for_vm",
        lambda *args, **kwargs: (_ for _ in ()).throw(AssertionError("must not wait")),
    )
    result = ops.create_vm(
        {
            "name": "legacy-01",
            "namespace": "pool1",
            "image": "quay.io/example/vm:1.0",
            "start": False,
        }
    )
    assert result["available"] is True
    assert result["ready"] is False
    assert result["error"] is None
