"""Declarative Kube-OVN VPC and subnet creation.

Observing Kube-OVN inventory is not enough to build a tenant network. These
operations create the two CRDs Kube-OVN needs before a KubeVirt VM can attach
an OVN subnet: a ``Vpc`` and a ``Subnet``. Every manifest is applied with
server-side apply so a retry after a lost API response converges on the same
object instead of failing with ``AlreadyExists``.
"""

from __future__ import annotations

import ipaddress
import json
import os
import re
import tempfile
from typing import Any

from .kubectl_runner import run_kubectl

_NAME = re.compile(r"^[a-z0-9]([-a-z0-9]*[a-z0-9])?$")
_DEFAULT_VPC = "ovn-cluster"
FIELD_MANAGER = "ai-agent-target-agent-kubeovn"


class KubeOvnOperationError(ValueError):
    """The request cannot be turned into a safe Kube-OVN operation."""


def _text(payload: dict[str, Any], key: str, *, required: bool = False) -> str:
    value = str(payload.get(key) or "").strip()
    if required and not value:
        raise KubeOvnOperationError(f"{key} is required")
    return value


def _name(value: str, field: str) -> str:
    if not _NAME.fullmatch(value) or len(value) > 63:
        raise KubeOvnOperationError(f"{field} must be a DNS label")
    return value


def _cidr(value: str) -> str:
    try:
        network = ipaddress.ip_network(value, strict=False)
    except ValueError as exc:
        raise KubeOvnOperationError("cidr must be a valid IPv4 or IPv6 CIDR") from exc
    if network.prefixlen == 0:
        raise KubeOvnOperationError("cidr must not cover the entire address space")
    return str(network)


def _apply(manifest: dict[str, Any], timeout: int = 90) -> dict[str, Any]:
    descriptor, path = tempfile.mkstemp(prefix="kubeovn-", suffix=".json")
    try:
        with os.fdopen(descriptor, "w", encoding="utf-8") as handle:
            json.dump(manifest, handle)
        result = run_kubectl(
            [
                "apply",
                "--server-side",
                f"--field-manager={FIELD_MANAGER}",
                "-f",
                path,
            ],
            timeout=timeout,
            max_output_bytes=4 * 1024 * 1024,
        )
    finally:
        try:
            os.unlink(path)
        except OSError:
            pass
    if not result.get("available"):
        return {
            "available": False,
            "error": result.get("error") or result.get("stderr") or "kubectl failed",
        }
    if result.get("returncode") not in (None, 0):
        return {
            "available": False,
            "error": result.get("stderr") or result.get("stdout") or "kubectl apply failed",
        }
    return {"available": True, "output": result.get("stdout", "")}


def vpc_manifest(payload: dict[str, Any]) -> dict[str, Any]:
    name = _name(_text(payload, "name", required=True), "name")
    return {
        "apiVersion": "kubeovn.io/v1",
        "kind": "Vpc",
        "metadata": {"name": name},
        "spec": {},
    }


def subnet_manifest(payload: dict[str, Any]) -> dict[str, Any]:
    name = _name(_text(payload, "name", required=True), "name")
    cidr = _cidr(_text(payload, "cidr", required=True))
    vpc = _text(payload, "vpc") or _DEFAULT_VPC
    _name(vpc, "vpc")
    protocol = "IPv6" if ipaddress.ip_network(cidr).version == 6 else "IPv4"
    spec: dict[str, Any] = {
        "vpc": vpc,
        "cidrBlock": cidr,
        "protocol": protocol,
    }
    gateway = _text(payload, "gateway")
    if gateway:
        try:
            address = ipaddress.ip_address(gateway)
        except ValueError as exc:
            raise KubeOvnOperationError("gateway must be an IP address") from exc
        if address.version != ipaddress.ip_network(cidr).version:
            raise KubeOvnOperationError("gateway address family must match cidr")
        if address not in ipaddress.ip_network(cidr):
            raise KubeOvnOperationError("gateway must be inside cidr")
        spec["gateway"] = str(address)
    provider = _text(payload, "provider")
    if provider:
        if provider not in {"ovn", "multus"}:
            raise KubeOvnOperationError("provider must be ovn or multus")
        spec["provider"] = provider
    return {
        "apiVersion": "kubeovn.io/v1",
        "kind": "Subnet",
        "metadata": {"name": name},
        "spec": spec,
    }


def create_vpc(payload: dict[str, Any]) -> dict[str, Any]:
    manifest = vpc_manifest(payload)
    result = _apply(manifest)
    return {
        "available": result["available"],
        "operation": "create_vpc",
        "name": manifest["metadata"]["name"],
        "error": None if result["available"] else result.get("error"),
        "output": result.get("output", ""),
    }


def create_subnet(payload: dict[str, Any]) -> dict[str, Any]:
    manifest = subnet_manifest(payload)
    result = _apply(manifest)
    return {
        "available": result["available"],
        "operation": "create_subnet",
        "name": manifest["metadata"]["name"],
        "vpc": manifest["spec"]["vpc"],
        "cidr": manifest["spec"]["cidrBlock"],
        "error": None if result["available"] else result.get("error"),
        "output": result.get("output", ""),
    }
