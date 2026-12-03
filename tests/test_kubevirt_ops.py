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
