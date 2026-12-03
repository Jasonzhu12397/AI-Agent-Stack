"""KubeVirt VNF lifecycle and Kube-OVN inventory executed with kubectl.

Every operation talks to the target cluster's KubeVirt or Kube-OVN CRDs. If
those CRDs or the cluster are absent the caller receives an explicit error
instead of a synthetic VM or network.
"""

from __future__ import annotations

import json
import os
import re
import tempfile
from typing import Any

from .kubectl_runner import run_kubectl

_NAME = re.compile(r"^[a-z0-9]([-a-z0-9.]*[a-z0-9])?$")
_MEMORY = re.compile(r"^[1-9][0-9]*(Mi|Gi|Ti)$")


class KubeVirtOperationError(ValueError):
    """The request cannot be turned into a safe KubeVirt operation."""


def _text(payload: dict[str, Any], key: str, *, required: bool = False) -> str:
    value = str(payload.get(key) or "").strip()
    if required and not value:
        raise KubeVirtOperationError(f"{key} is required")
    return value


def _name(value: str, field: str) -> str:
    if not _NAME.match(value) or len(value) > 63:
        raise KubeVirtOperationError(f"{field} must be a DNS label")
    return value


def _positive_int(payload: dict[str, Any], key: str, default: int) -> int:
    try:
        value = int(payload.get(key, default))
    except (TypeError, ValueError) as exc:
        raise KubeVirtOperationError(f"{key} must be an integer") from exc
    if value < 1 or value > 128:
        raise KubeVirtOperationError(f"{key} is outside the supported range")
    return value


def _run(arguments: list[str], timeout: int = 60) -> dict[str, Any]:
    result = run_kubectl(arguments, timeout=timeout, max_output_bytes=4 * 1024 * 1024)
    if not result.get("available"):
        return {
            "available": False,
            "error": result.get("error") or result.get("stderr") or "kubectl failed",
        }
    return {"available": True, "output": result.get("stdout", "")}


def _apply(manifest: dict[str, Any]) -> dict[str, Any]:
    descriptor, path = tempfile.mkstemp(prefix="kubevirt-", suffix=".json")
    try:
        with os.fdopen(descriptor, "w", encoding="utf-8") as handle:
            json.dump(manifest, handle)
        return _run(["create", "-f", path], timeout=90)
    finally:
        try:
            os.unlink(path)
        except OSError:
            pass


def _vm_manifest(payload: dict[str, Any]) -> dict[str, Any]:
    name = _name(_text(payload, "name", required=True), "name")
    namespace = _name(_text(payload, "namespace", required=True), "namespace")
    image = _text(payload, "image", required=True)
    memory = _text(payload, "memory") or "4Gi"
    if not _MEMORY.match(memory):
        raise KubeVirtOperationError("memory must use Mi, Gi or Ti")
    cores = _positive_int(payload, "cpu_cores", 2)
    sockets = _positive_int(payload, "cpu_sockets", 1)
    hugepages = _text(payload, "hugepages")
    if hugepages and hugepages not in {"2Mi", "1Gi"}:
        raise KubeVirtOperationError("hugepages must be 2Mi or 1Gi")
    sriov_network = _text(payload, "sriov_network")
    ovn_subnet = _text(payload, "kube_ovn_subnet")
    networks: list[dict[str, Any]] = [{"name": "default", "pod": {}}]
    interfaces: list[dict[str, Any]] = [{"name": "default", "masquerade": {}}]
    if sriov_network:
        _name(sriov_network, "sriov_network")
        networks.append(
            {"name": "sriov", "multus": {"networkName": sriov_network}}
        )
        interfaces.append({"name": "sriov", "sriov": {}})
    if ovn_subnet:
        _name(ovn_subnet, "kube_ovn_subnet")
        networks.append({"name": "ovn", "multus": {"networkName": ovn_subnet}})
        interfaces.append({"name": "ovn", "bridge": {}})
    domain: dict[str, Any] = {
        "cpu": {
            "cores": cores,
            "sockets": sockets,
            "dedicatedCPUPlacement": bool(payload.get("cpu_pinning", True)),
        },
        "devices": {
            "disks": [
                {
                    "name": "containerdisk",
                    "disk": {"bus": "virtio"},
                    "bootOrder": 1,
                }
            ],
            "interfaces": interfaces,
        },
        "resources": {"requests": {"memory": memory}},
    }
    if hugepages:
        domain["memory"] = {"hugepages": {"pageSize": hugepages}}
    strategy = "Always" if payload.get("start", True) else "Halted"
    return {
        "apiVersion": "kubevirt.io/v1",
        "kind": "VirtualMachine",
        "metadata": {"name": name, "namespace": namespace},
        "spec": {
            "runStrategy": strategy,
            "template": {
                "metadata": {"labels": {"kubevirt.io/vm": name}},
                "spec": {
                    "domain": domain,
                    "networks": networks,
                    "volumes": [
                        {
                            "name": "containerdisk",
                            "containerDisk": {"image": image},
                        }
                    ],
                },
            },
        },
    }


def create_vm(payload: dict[str, Any]) -> dict[str, Any]:
    manifest = _vm_manifest(payload)
    result = _apply(manifest)
    return {
        "available": result["available"],
        "operation": "create",
        "name": manifest["metadata"]["name"],
        "namespace": manifest["metadata"]["namespace"],
        "started": manifest["spec"]["runStrategy"] == "Always",
        "error": None if result["available"] else result.get("error"),
        "output": result.get("output", ""),
    }


def set_vm_power(payload: dict[str, Any], running: bool) -> dict[str, Any]:
    name = _name(_text(payload, "name", required=True), "name")
    namespace = _name(_text(payload, "namespace", required=True), "namespace")
    patch = json.dumps({"spec": {"runStrategy": "Always" if running else "Halted"}})
    result = _run(
        [
            "patch",
            "virtualmachine",
            name,
            "-n",
            namespace,
            "--type",
            "merge",
            "-p",
            patch,
        ]
    )
    return {
        "available": result["available"],
        "operation": "start" if running else "stop",
        "name": name,
        "namespace": namespace,
        "error": None if result["available"] else result.get("error"),
        "output": result.get("output", ""),
    }


def migrate_vm(payload: dict[str, Any]) -> dict[str, Any]:
    name = _name(_text(payload, "name", required=True), "name")
    namespace = _name(_text(payload, "namespace", required=True), "namespace")
    migration_name = _name(
        _text(payload, "migration_name") or f"{name}-migration", "migration_name"
    )
    manifest = {
        "apiVersion": "kubevirt.io/v1",
        "kind": "VirtualMachineInstanceMigration",
        "metadata": {"name": migration_name, "namespace": namespace},
        "spec": {"vmiName": name},
    }
    result = _apply(manifest)
    return {
        "available": result["available"],
        "operation": "migrate",
        "name": name,
        "namespace": namespace,
        "migration_name": migration_name,
        "error": None if result["available"] else result.get("error"),
        "output": result.get("output", ""),
    }


def observe_kube_ovn() -> dict[str, Any]:
    result = _run(["get", "vpcs,subnets", "-A", "-o", "json"], timeout=30)
    if not result["available"]:
        return {"available": False, "error": result.get("error"), "vpcs": [], "subnets": []}
    try:
        document = json.loads(result["output"] or "{}")
    except ValueError:
        return {
            "available": True,
            "vpcs": [],
            "subnets": [],
            "error": "Kube-OVN inventory is not valid JSON",
        }
    vpcs: list[dict[str, Any]] = []
    subnets: list[dict[str, Any]] = []
    for item in document.get("items", []) if isinstance(document, dict) else []:
        kind = str(item.get("kind") or "").lower()
        metadata = item.get("metadata") or {}
        spec = item.get("spec") or {}
        entry = {
            "name": metadata.get("name", ""),
            "namespace": metadata.get("namespace", ""),
            "cidr": spec.get("cidrBlock") or spec.get("cidr") or "",
            "vpc": spec.get("vpc") or "",
            "protocol": spec.get("protocol") or "",
        }
        if kind == "vpc":
            vpcs.append(entry)
        elif kind == "subnet":
            subnets.append(entry)
    return {"available": True, "vpcs": vpcs, "subnets": subnets, "error": None}
