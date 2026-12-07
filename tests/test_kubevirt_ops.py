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
