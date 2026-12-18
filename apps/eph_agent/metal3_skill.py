from __future__ import annotations

import ipaddress
import json
import os
import re
import socket
import subprocess
import tempfile
import time
import urllib.error
import urllib.request
from collections.abc import Callable
from pathlib import Path
from typing import Any
from urllib.parse import urlsplit

import yaml


class Metal3SkillError(ValueError):
    def __init__(self, code: str, side_effects: bool = False) -> None:
        super().__init__(code)
        self.code = code
        self.side_effects = side_effects


BMH_API_VERSION = "metal3.io/v1alpha1"
CAPI_KINDS = {
    "Cluster",
    "Metal3Cluster",
    "Metal3MachineTemplate",
    "Metal3DataTemplate",
    "KubeadmControlPlane",
    "KubeadmConfigTemplate",
    "MachineDeployment",
}
CAPI_CONTROLLERS: dict[str, tuple[str, str]] = {
    "Cluster": ("capi-system", "capi-controller-manager"),
    "MachineDeployment": ("capi-system", "capi-controller-manager"),
    "Metal3Cluster": ("capm3-system", "capm3-controller-manager"),
    "Metal3MachineTemplate": ("capm3-system", "capm3-controller-manager"),
    "Metal3DataTemplate": ("metal3-ipam-system", "ipam-controller-manager"),
    "KubeadmControlPlane": (
        "capi-kubeadm-control-plane-system",
        "capi-kubeadm-control-plane-controller-manager",
    ),
    "KubeadmConfigTemplate": (
        "capi-kubeadm-bootstrap-system",
        "capi-kubeadm-bootstrap-controller-manager",
    ),
}
BMH_CONTROLLER = ("baremetal-operator-system", "baremetal-operator-controller-manager")
BMH_CRD = "baremetalhosts.metal3.io"


BMH_KIND = "BareMetalHost"
FIELD_MANAGER = "ai-agent-eph-agent"
MAX_MANIFESTS = 200
MAX_MANIFEST_BYTES = 2 * 1024 * 1024
MAX_CLUSTER_INVENTORY_BYTES = 16 * 1024 * 1024
MAC_PATTERN = re.compile(r"^(?:[0-9a-fA-F]{2}:){5}[0-9a-fA-F]{2}$")


def _namespace(value: Any) -> str:
    configured_namespace = os.environ.get("EPH_CAPI_NAMESPACE", "metal3")
    if (
        not isinstance(value, str)
        or not re.fullmatch(r"[a-z0-9]([-a-z0-9]*[a-z0-9])?", value)
        or len(value) > 63
    ):
        raise Metal3SkillError("METAL3_NAMESPACE_INVALID")
    if value != configured_namespace:
        raise Metal3SkillError("METAL3_NAMESPACE_NOT_ALLOWED")
    return value


def _validate_bundle(
    manifests: Any,
    namespace: str,
    allowed_kinds: set[str],
    expected_api_versions: dict[str, set[str]] | None = None,
) -> list[dict[str, Any]]:
    if not isinstance(manifests, list) or not 1 <= len(manifests) <= MAX_MANIFESTS:
        raise Metal3SkillError("METAL3_MANIFEST_BUNDLE_INVALID")
    validated = []
    seen = set()
    for manifest in manifests:
        if not isinstance(manifest, dict):
            raise Metal3SkillError("METAL3_MANIFEST_INVALID")
        kind = manifest.get("kind")
        api_version = manifest.get("apiVersion")
        metadata = manifest.get("metadata")
        if kind not in allowed_kinds or not isinstance(api_version, str):
            raise Metal3SkillError("METAL3_RESOURCE_KIND_NOT_ALLOWED")
        if expected_api_versions and api_version not in expected_api_versions.get(kind, set()):
            raise Metal3SkillError("METAL3_RESOURCE_API_VERSION_NOT_ALLOWED")
        if not isinstance(metadata, dict):
            raise Metal3SkillError("METAL3_RESOURCE_METADATA_REQUIRED")
        name = metadata.get("name")
        resource_namespace = metadata.get("namespace", namespace)
        if (
            not isinstance(name, str)
            or not re.fullmatch(r"[a-z0-9]([-a-z0-9.]*[a-z0-9])?", name)
            or len(name) > 253
            or resource_namespace != namespace
        ):
            raise Metal3SkillError("METAL3_RESOURCE_IDENTITY_INVALID")
        key = (api_version, kind, resource_namespace, name)
        if key in seen:
            raise Metal3SkillError("METAL3_RESOURCE_DUPLICATE")
        seen.add(key)
        manifest = dict(manifest)
        manifest["metadata"] = {**metadata, "namespace": namespace}
        if "status" in manifest:
            raise Metal3SkillError("METAL3_STATUS_MUST_NOT_BE_APPLIED")
        validated.append(manifest)
    return validated


def _validate_bmh(manifest: dict[str, Any]) -> None:
    spec = manifest.get("spec")
    if not isinstance(spec, dict):
        raise Metal3SkillError("METAL3_BMH_SPEC_REQUIRED")
    boot_mac = spec.get("bootMACAddress")
    bmc = spec.get("bmc")
    if not isinstance(boot_mac, str) or not MAC_PATTERN.fullmatch(boot_mac):
        raise Metal3SkillError("METAL3_BMH_BOOT_MAC_INVALID")
    if not isinstance(bmc, dict):
        raise Metal3SkillError("METAL3_BMH_BMC_CONFIG_REQUIRED")
    address = bmc.get("address")
    secret_name = bmc.get("credentialsName")
    if (
        not isinstance(address, str)
        or "://" not in address
        or "@" in address.split("://", 1)[-1].split("/", 1)[0]
        or not isinstance(secret_name, str)
        or not re.fullmatch(r"[a-z0-9]([-a-z0-9]*[a-z0-9])?", secret_name)
    ):
        raise Metal3SkillError("METAL3_BMH_BMC_CREDENTIAL_REFERENCE_INVALID")
    if not isinstance(spec.get("online", False), bool):
        raise Metal3SkillError("METAL3_BMH_ONLINE_FLAG_INVALID")


def _invoke(
    runner: Callable[..., dict[str, Any]],
    arguments: list[str],
    timeout: int,
    max_output_bytes: int = MAX_MANIFEST_BYTES,
) -> dict[str, Any]:
    result = runner(arguments, timeout=timeout, max_output_bytes=max_output_bytes)
    if not isinstance(result, dict) or result.get("available") is not True:
        raise Metal3SkillError("METAL3_KUBERNETES_API_UNAVAILABLE")
    if result.get("returncode") != 0:
        raise Metal3SkillError("METAL3_KUBERNETES_OPERATION_FAILED")
    return result


def apply_baremetalhosts(
    payload: dict[str, Any],
    runner: Callable[..., dict[str, Any]],
    lease_lost_event: Any = None,
) -> dict[str, Any]:
    if lease_lost_event is not None and lease_lost_event.is_set():
        raise Metal3SkillError("COMMAND_LEASE_LOST_BEFORE_METAL3_APPLY")
    namespace = _namespace(payload.get("namespace", "metal3"))
    manifests = _validate_bundle(
        payload.get("manifests"),
        namespace,
        {BMH_KIND},
        {BMH_KIND: {BMH_API_VERSION}},
    )
    for manifest in manifests:
        _validate_bmh(manifest)
    secret_names = sorted({
        manifest["spec"]["bmc"]["credentialsName"]
        for manifest in manifests
    })
    for secret_name in secret_names:
        try:
            _invoke(
                runner,
                ["get", "secret", secret_name, "--namespace", namespace, "-o", "name"],
                30,
            )
        except Metal3SkillError as exc:
            raise Metal3SkillError(
                "METAL3_BMC_CREDENTIAL_SECRET_MISSING"
            ) from exc
    _require_crd_installed(runner, BMH_CRD)
    _require_ready_deployment(
        runner,
        BMH_CONTROLLER[0],
        BMH_CONTROLLER[1],
        "METAL3_BMO_NOT_READY",
    )
    ironic = _probe_ironic_api()
    links = _check_required_host_links(
        payload.get("required_host_links"),
        required_mtus=payload.get("required_host_link_mtus"),
    )
    provisioning = _check_eph_provisioning_address(payload.get("eph_provisioning"))
    bmc_mode = os.environ.get("METAL3_BMC_PREFLIGHT", "").strip().lower()
    bmc = None
    if bmc_mode in {"1", "true", "report", "strict"}:
        bmc = _probe_bmc_reachability(manifests, strict=bmc_mode == "strict")
    evidence = _apply_bundle(manifests, runner, lease_lost_event, "METAL3_BMH")
    evidence["ironic_api"] = ironic
    evidence["host_links"] = links
    evidence["eph_provisioning"] = provisioning
    evidence["bmc_reachability"] = {
        "checked": bmc is not None,
        "strict": bmc_mode == "strict",
        "hosts": bmc or [],
    }
    return evidence


def _require_crd_installed(
    runner: Callable[..., dict[str, Any]],
    name: str,
) -> None:
    try:
        result = _invoke(
            runner,
            ["get", "crd", name, "-o", "name"],
            30,
        )
    except Metal3SkillError as exc:
        raise Metal3SkillError("METAL3_REQUIRED_CRD_NOT_INSTALLED:" + name) from exc
    if not str(result.get("stdout", "")).strip():
        raise Metal3SkillError("METAL3_REQUIRED_CRD_NOT_INSTALLED:" + name)


def _require_ready_deployment(
    runner: Callable[..., dict[str, Any]],
    namespace: str,
    name: str,
    code: str,
) -> None:
    """Refuse to mutate before the owning controller reports all replicas ready."""

    try:
        result = _invoke(
            runner,
            ["get", "deployment", name, "--namespace", namespace, "-o", "json"],
            60,
        )
        document = yaml.safe_load(result.get("stdout", ""))
    except (Metal3SkillError, TypeError, ValueError, yaml.YAMLError) as exc:
        raise Metal3SkillError(f"{code}:{namespace}/{name}") from exc
    status = document.get("status") if isinstance(document, dict) else None
    if not isinstance(status, dict):
        raise Metal3SkillError(f"{code}:{namespace}/{name}")
    desired = status.get("replicas")
    ready = status.get("readyReplicas", 0)
    if (
        not isinstance(desired, int)
        or isinstance(desired, bool)
        or desired < 1
        or not isinstance(ready, int)
        or isinstance(ready, bool)
        or ready != desired
    ):
        raise Metal3SkillError(f"{code}:{namespace}/{name}")


def _require_ready_controllers(
    runner: Callable[..., dict[str, Any]],
    controllers: set[tuple[str, str]],
    code: str,
) -> None:
    for namespace, name in sorted(controllers):
        _require_ready_deployment(runner, namespace, name, code)


def _probe_http_status(url: str, timeout: float = 5.0) -> int | None:
    request = urllib.request.Request(url, method="GET", headers={"Accept": "application/json"})
    try:
        with urllib.request.urlopen(request, timeout=timeout) as response:  # noqa: S310
            return response.status
    except urllib.error.HTTPError as exc:
        return exc.code
    except (urllib.error.URLError, OSError, ValueError):
        return None


def _probe_ironic_api(
    http_probe: Callable[[str], int | None] | None = None,
) -> dict[str, Any]:
    """Check the configured Ironic API without inventing credentials.

    An unauthenticated request is enough: 401 proves the service is up and
    protected, 200 proves it is exposed, and no response proves it is down.
    """

    from packages.agent_contracts.ironic_api import (
        IronicObservationError,
        ironic_api_configured,
    )

    try:
        configured = ironic_api_configured()
    except IronicObservationError as exc:
        raise Metal3SkillError(
            "METAL3_IRONIC_API_CONFIGURATION_INVALID:" + str(exc)
        ) from exc
    if not configured:
        return {"configured": False, "checked": False}
    base = os.environ.get("IRONIC_API_URL", "").strip().rstrip("/")
    if not base:
        raise Metal3SkillError("METAL3_IRONIC_API_CONFIGURATION_INVALID")
    endpoint = base if base.endswith("/v1") else base + "/v1"
    probe = http_probe or _probe_http_status
    status = probe(endpoint)
    if status is None:
        raise Metal3SkillError("METAL3_IRONIC_API_UNREACHABLE:" + endpoint)
    if status == 200:
        raise Metal3SkillError("METAL3_IRONIC_API_UNAUTHENTICATED:" + endpoint)
    if status != 401:
        raise Metal3SkillError(
            f"METAL3_IRONIC_API_UNEXPECTED_STATUS:{endpoint}:{status}"
        )
    return {
        "configured": True,
        "checked": True,
        "endpoint": endpoint,
        "http_status": status,
        "authenticated": True,
    }


def _bmc_port(scheme: str) -> int:
    return {
        "redfish": 443,
        "redfish+https": 443,
        "https": 443,
        "http": 80,
        "ipmi": 623,
        "ssh": 22,
    }.get(scheme.lower(), 443)


def _probe_bmc_reachability(
    manifests: list[dict[str, Any]],
    probe: Callable[[str, int], bool | None] | None = None,
    *,
    strict: bool = False,
) -> list[dict[str, Any]]:
    results = []
    for manifest in manifests:
        name = manifest["metadata"]["name"]
        address = manifest["spec"]["bmc"]["address"]
        parsed = urlsplit(address)
        host = parsed.hostname or ""
        try:
            port = parsed.port or _bmc_port(parsed.scheme)
        except ValueError:
            port = 0
        if not host or not port:
            reachable = False
        elif probe is not None:
            reachable = probe(host, port)
        else:
            try:
                with socket.create_connection((host, port), timeout=3.0):
                    reachable = True
            except OSError:
                reachable = False
        results.append(
            {
                "host": name,
                "address_scheme": parsed.scheme,
                "hostname": host,
                "port": port,
                "reachable": reachable,
            }
        )
        if strict and reachable is not True:
            raise Metal3SkillError("METAL3_BMC_UNREACHABLE:" + name)
    return results


def _read_host_link_inventory() -> list[dict[str, Any]] | None:
    """Read a host-side inventory when the agent cannot see the host netns."""

    path = os.environ.get("EPH_HOST_LINK_INVENTORY", "").strip()
    if not path:
        return None
    try:
        raw = Path(path).read_text(encoding="utf-8")
    except OSError as exc:
        raise Metal3SkillError("METAL3_HOST_LINK_INVENTORY_UNAVAILABLE") from exc
    try:
        document = json.loads(raw)
    except (TypeError, ValueError) as exc:
        raise Metal3SkillError("METAL3_HOST_LINK_INVENTORY_INVALID") from exc
    if isinstance(document, dict):
        document = document.get("links")
    if not isinstance(document, list):
        raise Metal3SkillError("METAL3_HOST_LINK_INVENTORY_INVALID")
    max_age = os.environ.get("EPH_HOST_LINK_INVENTORY_MAX_AGE", "300").strip()
    try:
        max_age_seconds = int(max_age)
    except ValueError as exc:
        raise Metal3SkillError("METAL3_HOST_LINK_INVENTORY_INVALID") from exc
    if max_age_seconds < 0:
        raise Metal3SkillError("METAL3_HOST_LINK_INVENTORY_INVALID")
    if max_age_seconds:
        try:
            age = time.time() - Path(path).stat().st_mtime
        except OSError as exc:
            raise Metal3SkillError("METAL3_HOST_LINK_INVENTORY_UNAVAILABLE") from exc
        if age > max_age_seconds:
            raise Metal3SkillError("METAL3_HOST_LINK_INVENTORY_STALE")
    return document


def _observe_host_link_states() -> list[dict[str, Any]]:
    inventory = _read_host_link_inventory()
    if inventory is not None:
        return _normalize_link_states(inventory)
    if (
        os.environ.get("AGENT_RUNTIME", "").strip().lower() == "pod"
        and os.environ.get("EPH_HOST_LINK_NETNS", "").strip().lower() != "host"
    ):
        raise Metal3SkillError("METAL3_HOST_LINK_INVENTORY_ISOLATED_NETNS")
    completed = subprocess.run(
        ["ip", "-j", "link", "show"],
        stdin=subprocess.DEVNULL,
        capture_output=True,
        text=True,
        timeout=10,
        check=False,
    )
    if completed.returncode != 0:
        raise Metal3SkillError("METAL3_HOST_LINK_INVENTORY_UNAVAILABLE")
    try:
        items = json.loads(completed.stdout or "[]")
    except (TypeError, ValueError) as exc:
        raise Metal3SkillError("METAL3_HOST_LINK_INVENTORY_UNAVAILABLE") from exc
    if not isinstance(items, list):
        raise Metal3SkillError("METAL3_HOST_LINK_INVENTORY_UNAVAILABLE")
    return _normalize_link_states(items)


def _normalize_link_states(items: list[Any]) -> list[dict[str, Any]]:
    links = []
    for item in items:
        if not isinstance(item, dict):
            raise Metal3SkillError("METAL3_HOST_LINK_INVENTORY_INVALID")
        name = item.get("name", item.get("ifname"))
        if not isinstance(name, str) or not name:
            raise Metal3SkillError("METAL3_HOST_LINK_INVENTORY_INVALID")
        flags = item.get("flags")
        normalized_flags = (
            [str(flag) for flag in flags if isinstance(flag, str)]
            if isinstance(flags, list)
            else []
        )
        links.append(
            {
                "name": name,
                "flags": normalized_flags,
                "operstate": str(item.get("operstate") or "").lower(),
                "mtu": item.get("mtu") if isinstance(item.get("mtu"), int) else None,
            }
        )
    return links


def _observe_host_link_names() -> list[str]:
    return [link["name"] for link in _observe_host_link_states()]


def _check_required_host_links(
    required: Any,
    link_reader: Callable[[], list[Any]] | None = None,
    required_mtus: Any = None,
) -> dict[str, Any]:
    """Check the EPH's own links before touching Metal3.

    This is deliberately the EPH link set, not the target host set: target
    bonds and VLANs are brought up by cloud-init after provisioning, so
    checking them from the EPH would reject a healthy deployment.
    """

    if required is None:
        return {"checked": False, "required": [], "missing": []}
    if (
        not isinstance(required, list)
        or len(required) > 64
        or any(
            not isinstance(name, str)
            or not re.fullmatch(r"[A-Za-z0-9_.:-]{1,64}", name)
            for name in required
        )
    ):
        raise Metal3SkillError("METAL3_HOST_LINK_LIST_INVALID")
    if not required:
        return {"checked": False, "required": [], "missing": []}
    names = (link_reader or _observe_host_link_states)()
    if not isinstance(names, list):
        raise Metal3SkillError("METAL3_HOST_LINK_INVENTORY_UNAVAILABLE")
    states: list[dict[str, Any]] = []
    for item in names:
        if isinstance(item, str):
            states.append({"name": item, "operstate": "", "flags": [], "mtu": None})
        elif isinstance(item, dict) and isinstance(item.get("name"), str):
            raw_flags = item.get("flags")
            flags = (
                [flag for flag in raw_flags if isinstance(flag, str)]
                if isinstance(raw_flags, list)
                else []
            )
            states.append(
                {
                    "name": item["name"],
                    "operstate": str(item.get("operstate") or "").lower(),
                    "flags": flags,
                    "mtu": item.get("mtu") if isinstance(item.get("mtu"), int) else None,
                }
            )
        else:
            raise Metal3SkillError("METAL3_HOST_LINK_INVENTORY_UNAVAILABLE")
    missing = [name for name in required if name not in {s["name"] for s in states}]
    if missing:
        raise Metal3SkillError(
            "METAL3_HOST_LINK_MISSING:" + ",".join(sorted(missing))
        )
    down = [
        state["name"]
        for state in states
        if state["name"] in required
        and (
            (state["flags"] and "UP" not in state["flags"])
            or state["operstate"] in {"down", "lowerlayerdown", "notpresent"}
        )
    ]
    if down:
        raise Metal3SkillError("METAL3_HOST_LINK_NOT_UP:" + ",".join(sorted(down)))
    if required_mtus is not None:
        if (
            not isinstance(required_mtus, dict)
            or len(required_mtus) > 64
            or any(
                not isinstance(name, str)
                or not re.fullmatch(r"[A-Za-z0-9_.:-]{1,64}", name)
                or not isinstance(mtu, int)
                or isinstance(mtu, bool)
                or not 576 <= mtu <= 9216
                for name, mtu in required_mtus.items()
            )
            or any(name not in required for name in required_mtus)
        ):
            raise Metal3SkillError("METAL3_HOST_LINK_MTU_LIST_INVALID")
        by_name = {state["name"]: state for state in states}
        too_small = []
        unverified = []
        for name, minimum in sorted(required_mtus.items()):
            actual = by_name[name]["mtu"]
            if actual is None:
                unverified.append(name)
            elif actual < minimum:
                too_small.append(f"{name}:{actual}:{minimum}")
        if too_small:
            raise Metal3SkillError(
                "METAL3_HOST_LINK_MTU_TOO_SMALL:" + ",".join(too_small)
            )
        if unverified:
            raise Metal3SkillError(
                "METAL3_HOST_LINK_MTU_UNVERIFIED:" + ",".join(sorted(unverified))
            )
    return {
        "checked": True,
        "required": list(required),
        "missing": [],
        "down": [],
    }


def _observe_host_addresses(link: str) -> list[str]:
    inventory = _read_host_link_inventory()
    if inventory is not None:
        for item in inventory:
            if not isinstance(item, dict):
                continue
            if item.get("name") == link:
                addresses = item.get("addresses")
                if isinstance(addresses, list) and all(
                    isinstance(address, str) for address in addresses
                ):
                    return list(addresses)
                break
        raise Metal3SkillError("METAL3_EPH_ADDRESS_INVENTORY_UNAVAILABLE")
    if (
        os.environ.get("AGENT_RUNTIME", "").strip().lower() == "pod"
        and os.environ.get("EPH_HOST_LINK_NETNS", "").strip().lower() != "host"
    ):
        raise Metal3SkillError("METAL3_HOST_LINK_INVENTORY_ISOLATED_NETNS")
    completed = subprocess.run(
        ["ip", "-j", "addr", "show", link],
        stdin=subprocess.DEVNULL,
        capture_output=True,
        text=True,
        timeout=10,
        check=False,
    )
    if completed.returncode != 0:
        raise Metal3SkillError("METAL3_EPH_ADDRESS_INVENTORY_UNAVAILABLE")
    try:
        items = json.loads(completed.stdout or "[]")
    except (TypeError, ValueError) as exc:
        raise Metal3SkillError("METAL3_EPH_ADDRESS_INVENTORY_UNAVAILABLE") from exc
    if not isinstance(items, list):
        raise Metal3SkillError("METAL3_EPH_ADDRESS_INVENTORY_UNAVAILABLE")
    addresses = []
    for item in items:
        if not isinstance(item, dict):
            raise Metal3SkillError("METAL3_EPH_ADDRESS_INVENTORY_UNAVAILABLE")
        for entry in item.get("addr_info") or []:
            local = entry.get("local") if isinstance(entry, dict) else None
            family = entry.get("family") if isinstance(entry, dict) else None
            if family == "inet" and isinstance(local, str):
                addresses.append(local)
    return addresses


def _check_eph_provisioning_address(
    provisioning: Any,
    address_reader: Callable[[str], list[str]] | None = None,
) -> dict[str, Any]:
    """The EPH must already own an address on the provisioning segment.

    PXE/DHCP traffic is served from this interface; if the EPH has no address
    in the provisioning CIDR, machines cannot boot even though every Kubernetes
    object is Ready.
    """

    if provisioning is None:
        return {"checked": False}
    if (
        not isinstance(provisioning, dict)
        or not isinstance(provisioning.get("link"), str)
        or not re.fullmatch(r"[A-Za-z0-9_.:-]{1,64}", provisioning["link"])
        or not isinstance(provisioning.get("cidr"), str)
    ):
        raise Metal3SkillError("METAL3_EPH_PROVISIONING_CONFIG_INVALID")
    link = provisioning["link"]
    try:
        network = ipaddress.ip_network(provisioning["cidr"], strict=False)
    except ValueError as exc:
        raise Metal3SkillError("METAL3_EPH_PROVISIONING_CONFIG_INVALID") from exc
    addresses = (address_reader or _observe_host_addresses)(link)
    if not isinstance(addresses, list) or any(not isinstance(ip, str) for ip in addresses):
        raise Metal3SkillError("METAL3_EPH_ADDRESS_INVENTORY_UNAVAILABLE")
    matched = []
    for address in addresses:
        try:
            if ipaddress.ip_address(address) in network:
                matched.append(address)
        except ValueError:
            continue
    if not matched:
        raise Metal3SkillError(
            f"METAL3_EPH_PROVISIONING_ADDRESS_MISSING:{link}:{provisioning['cidr']}"
        )
    return {"checked": True, "link": link, "cidr": provisioning["cidr"], "addresses": matched}


def _discover_capi_api_versions(
    manifests: list[dict[str, Any]],
    runner: Callable[..., dict[str, Any]],
) -> dict[str, list[str]]:
    """Read served CAPI API versions from the cluster instead of a pinned table."""

    required_kinds = {item["kind"] for item in manifests}
    result = _invoke(
        runner,
        ["get", "crds", "-o", "json"],
        60,
        MAX_CLUSTER_INVENTORY_BYTES,
    )
    try:
        document = yaml.safe_load(result.get("stdout", ""))
    except (TypeError, ValueError, yaml.YAMLError) as exc:
        raise Metal3SkillError("METAL3_CAPI_CRD_INVENTORY_INVALID") from exc
    items = document.get("items") if isinstance(document, dict) else None
    if not isinstance(items, list) or len(items) > 2500:
        raise Metal3SkillError("METAL3_CAPI_CRD_INVENTORY_INVALID")

    served: dict[str, set[str]] = {}
    for item in items:
        if not isinstance(item, dict):
            continue
        spec = item.get("spec")
        if not isinstance(spec, dict):
            continue
        names = spec.get("names")
        group = spec.get("group")
        if not isinstance(names, dict) or not isinstance(group, str):
            continue
        kind = names.get("kind")
        if kind not in required_kinds:
            continue
        versions = spec.get("versions")
        if not isinstance(versions, list):
            continue
        for version in versions:
            if not isinstance(version, dict) or version.get("served") is not True:
                continue
            name = version.get("name")
            if isinstance(name, str):
                served.setdefault(kind, set()).add(f"{group}/{name}")

    missing = required_kinds - set(served)
    if missing:
        raise Metal3SkillError(
            "METAL3_CAPI_CRD_NOT_INSTALLED:" + ",".join(sorted(missing))
        )
    for manifest in manifests:
        allowed = served[manifest["kind"]]
        if manifest["apiVersion"] not in allowed:
            raise Metal3SkillError(
                "METAL3_RESOURCE_API_VERSION_NOT_ALLOWED:"
                + manifest["kind"]
                + ":"
                + manifest["apiVersion"]
            )
    return {kind: sorted(values) for kind, values in served.items()}


def apply_capi_cluster_resources(
    payload: dict[str, Any],
    runner: Callable[..., dict[str, Any]],
    lease_lost_event: Any = None,
) -> dict[str, Any]:
    namespace = _namespace(payload.get("namespace", "metal3"))
    manifests = _validate_bundle(
        payload.get("manifests"),
        namespace,
        CAPI_KINDS,
    )
    api_versions = _discover_capi_api_versions(manifests, runner)
    controllers = {CAPI_CONTROLLERS[manifest["kind"]] for manifest in manifests}
    _require_ready_controllers(
        runner,
        controllers,
        "METAL3_CAPI_CONTROLLER_NOT_READY",
    )
    evidence = _apply_bundle(manifests, runner, lease_lost_event, "CAPI_CLUSTER")
    evidence["capi_api_versions"] = api_versions
    return evidence


def _apply_bundle(
    manifests: list[dict[str, Any]],
    runner: Callable[..., dict[str, Any]],
    lease_lost_event: Any,
    resource_prefix: str,
) -> dict[str, Any]:
    if lease_lost_event is not None and lease_lost_event.is_set():
        raise Metal3SkillError("COMMAND_LEASE_LOST_BEFORE_METAL3_APPLY")
    serialized = yaml.safe_dump_all(manifests, sort_keys=False)
    encoded = serialized.encode("utf-8")
    if len(encoded) > MAX_MANIFEST_BYTES:
        raise Metal3SkillError("METAL3_MANIFEST_BUNDLE_TOO_LARGE")
    path = None
    try:
        with tempfile.NamedTemporaryFile(
            mode="w",
            suffix=".yaml",
            encoding="utf-8",
            delete=False,
        ) as handle:
            handle.write(serialized)
            path = Path(handle.name)
        dry_run = _invoke(
            runner,
            [
                "apply",
                "--server-side",
                f"--field-manager={FIELD_MANAGER}",
                "--dry-run=server",
                "-f",
                str(path),
            ],
            120,
        )
        if lease_lost_event is not None and lease_lost_event.is_set():
            raise Metal3SkillError("COMMAND_LEASE_LOST_AFTER_METAL3_DRY_RUN")
        try:
            applied = _invoke(
                runner,
                [
                    "apply",
                    "--server-side",
                    f"--field-manager={FIELD_MANAGER}",
                    "-f",
                    str(path),
                ],
                300,
            )
        except Metal3SkillError as exc:
            exc.side_effects = True
            raise
        evidence = {
            "resource_type": resource_prefix,
            "resource_count": len(manifests),
            "resource_names": [item["metadata"]["name"] for item in manifests],
            "server_side_dry_run_passed": True,
            "server_side_apply_succeeded": True,
            "dry_run_output": str(dry_run.get("stdout", ""))[-2000:],
            "apply_output": str(applied.get("stdout", ""))[-4000:],
            "side_effects": True,
        }
        if resource_prefix == "METAL3_BMH":
            evidence["bmc_secret_references_verified"] = True
            evidence["bmc_secret_reference_count"] = len({
                item["spec"]["bmc"]["credentialsName"] for item in manifests
            })
        return evidence
    finally:
        if path is not None:
            path.unlink(missing_ok=True)


def observe_baremetalhosts(
    payload: dict[str, Any],
    runner: Callable[..., dict[str, Any]],
) -> dict[str, Any]:
    namespace = _namespace(payload.get("namespace", "metal3"))
    result = _invoke(
        runner,
        ["get", "baremetalhosts.metal3.io", "--namespace", namespace, "-o", "json"],
        60,
    )
    try:
        document = yaml.safe_load(result.get("stdout", ""))
    except (TypeError, ValueError, yaml.YAMLError) as exc:
        raise Metal3SkillError("METAL3_BMH_INVENTORY_INVALID") from exc
    items = document.get("items") if isinstance(document, dict) else None
    if not isinstance(items, list) or len(items) > 2500:
        raise Metal3SkillError("METAL3_BMH_INVENTORY_INVALID")
    hosts = []
    for item in items:
        metadata = item.get("metadata", {})
        spec = item.get("spec", {})
        status = item.get("status", {})
        provisioning = status.get("provisioning", {})
        hardware = status.get("hardware", {})
        hosts.append({
            "name": metadata.get("name"),
            "namespace": metadata.get("namespace", namespace),
            "boot_mac_address": spec.get("bootMACAddress"),
            "online": spec.get("online", False),
            "provisioning_state": provisioning.get("state"),
            "provisioning_id": provisioning.get("ID"),
            "boot_mode": spec.get("bootMode", "UEFI"),
            "operational_status": status.get("operationalStatus"),
            "error_type": status.get("errorType"),
            "error_message": str(status.get("errorMessage", ""))[:1000],
            "hardware": {
                "system_uuid": hardware.get("systemUUID"),
                "serial_number": hardware.get("systemSerialNumber"),
                "cpu": hardware.get("cpu"),
                "ram_mib": hardware.get("ramMebibytes"),
                "nics": hardware.get("nics", []),
                "storage": hardware.get("storage", []),
            },
        })
    return {
        "namespace": namespace,
        "host_count": len(hosts),
        "available_count": sum(
            host["provisioning_state"] in {"available", "provisioned", "ready"}
            and host["operational_status"] == "OK"
            and not host["error_message"]
            for host in hosts
        ),
        "hosts": hosts,
        "side_effects": False,
    }


def wait_for_baremetalhosts_ready(
    payload: dict[str, Any],
    runner: Callable[..., dict[str, Any]],
    lease_lost_event: Any = None,
    sleep: Callable[[float], None] = time.sleep,
    monotonic: Callable[[], float] = time.monotonic,
) -> dict[str, Any]:
    namespace = _namespace(payload.get("namespace", "metal3"))
    host_names = payload.get("host_names")
    timeout_seconds = payload.get("timeout_seconds", 1800)
    if (
        not isinstance(host_names, list)
        or not 1 <= len(host_names) <= 2500
        or any(
            not isinstance(name, str)
            or not re.fullmatch(r"[a-z0-9]([-a-z0-9.]*[a-z0-9])?", name)
            for name in host_names
        )
        or len(host_names) != len(set(host_names))
    ):
        raise Metal3SkillError("METAL3_BMH_WAIT_HOST_LIST_INVALID")
    if (
        not isinstance(timeout_seconds, int)
        or isinstance(timeout_seconds, bool)
        or not 30 <= timeout_seconds <= 3600
    ):
        raise Metal3SkillError("METAL3_BMH_WAIT_TIMEOUT_INVALID")
    deadline = monotonic() + timeout_seconds
    pending = set(host_names)
    delay = 3.0
    observed = {}
    while pending and monotonic() < deadline:
        if lease_lost_event is not None and lease_lost_event.is_set():
            raise Metal3SkillError("COMMAND_LEASE_LOST_DURING_METAL3_WAIT")
        inventory = observe_baremetalhosts({"namespace": namespace}, runner)
        by_name = {host["name"]: host for host in inventory["hosts"]}
        missing = pending - set(by_name)
        if missing:
            raise Metal3SkillError("METAL3_BMH_NOT_FOUND:" + ",".join(sorted(missing)))
        for name in tuple(pending):
            host = by_name[name]
            if host.get("error_message") or host.get("error_type"):
                raise Metal3SkillError("METAL3_BMH_PROVISIONING_FAILED:" + name)
            if (
                host.get("provisioning_state") in {"available", "provisioned", "ready"}
                and host.get("operational_status") == "OK"
            ):
                pending.remove(name)
                observed[name] = host
        if pending:
            remaining = max(0.0, deadline - monotonic())
            sleep(min(delay, remaining))
            delay = min(delay * 1.5, 30.0)
    if pending:
        raise Metal3SkillError("METAL3_BMH_READY_TIMEOUT:" + ",".join(sorted(pending)))
    inventory_verified = all(
        (
            host.get("hardware", {}).get("system_uuid")
            or host.get("hardware", {}).get("serial_number")
        )
        and isinstance(host.get("hardware", {}).get("nics"), list)
        and bool(host.get("hardware", {}).get("nics"))
        and isinstance(host.get("hardware", {}).get("cpu"), dict)
        and isinstance(host.get("hardware", {}).get("ram_mib"), int)
        for host in observed.values()
    )
    if not inventory_verified:
        raise Metal3SkillError("METAL3_BMH_IRONIC_HARDWARE_INVENTORY_INCOMPLETE")
    evidence = {
        "namespace": namespace,
        "ready_host_names": sorted(observed),
        "ready_host_count": len(observed),
        "expected_bmh_count": len(host_names),
        "bmh_ready_count": len(observed),
        "bmh_all_operational": True,
        "ironic_inventory_verified": True,
        "host_evidence": observed,
        "side_effects": False,
    }
    # The BMH status is BMO's view. When Ironic credentials are present, also
    # read the node itself so a BMH that says ``available`` while its Ironic
    # node is failed or in maintenance cannot silently pass the gate.
    from packages.agent_contracts.ironic_api import (
        IronicObservationError,
        ironic_api_configured,
    )

    from .pxe_chain import PxeChainError, observe_pxe_chain

    discovery = str(os.environ.get("IRONIC_API_DISCOVERY", "")).lower() in {
        "1",
        "true",
        "yes",
    }
    should_verify = discovery
    if not should_verify:
        try:
            should_verify = ironic_api_configured()
        except IronicObservationError as exc:
            raise Metal3SkillError(
                "METAL3_BMH_IRONIC_API_CONFIGURATION_INVALID:" + str(exc)
            ) from exc
    if should_verify:
        try:
            chain = observe_pxe_chain(
                {"namespace": namespace, "host_names": sorted(observed)},
                runner,
            )
        except PxeChainError as exc:
            raise Metal3SkillError(
                "METAL3_BMH_PXE_CHAIN_OBSERVATION_FAILED:" + exc.code
            ) from exc
        if chain["chain_ready"] is not True:
            raise Metal3SkillError("METAL3_BMH_PXE_CHAIN_NOT_READY")
        evidence["pxe_chain"] = chain
    else:
        evidence["pxe_chain"] = {
            "verified": False,
            "reason": "IRONIC_API_NOT_CONFIGURED",
        }
    return evidence


def wait_for_capi_control_plane_ready(
    payload: dict[str, Any],
    runner: Callable[..., dict[str, Any]],
    lease_lost_event: Any = None,
    sleep: Callable[[float], None] = time.sleep,
    monotonic: Callable[[], float] = time.monotonic,
) -> dict[str, Any]:
    timeout_seconds = payload.get("timeout_seconds", 1800)
    if (
        not isinstance(timeout_seconds, int)
        or isinstance(timeout_seconds, bool)
        or not 60 <= timeout_seconds <= 3600
    ):
        raise Metal3SkillError("CAPI_READY_TIMEOUT_INVALID")
    deadline = monotonic() + timeout_seconds
    delay = 20.0
    latest = {}
    while monotonic() < deadline:
        if lease_lost_event is not None and lease_lost_event.is_set():
            raise Metal3SkillError("COMMAND_LEASE_LOST_DURING_CAPI_WAIT")
        latest = observe_capi_cluster(payload, runner)
        if latest.get("control_plane_ready") is True:
            latest["control_plane_ready_wait_seconds"] = timeout_seconds - max(
                0, int(deadline - monotonic())
            )
            return latest
        if latest.get("failure_reason"):
            raise Metal3SkillError("CAPI_CONTROL_PLANE_FAILED")
        remaining = max(0.0, deadline - monotonic())
        sleep(min(delay, remaining))
        delay = min(delay * 1.5, 60.0)
    raise Metal3SkillError("CAPI_CONTROL_PLANE_READY_TIMEOUT")


def observe_capi_cluster(
    payload: dict[str, Any],
    runner: Callable[..., dict[str, Any]],
) -> dict[str, Any]:
    namespace = _namespace(payload.get("namespace", "metal3"))
    cluster_name = payload.get("cluster_name")
    if (
        not isinstance(cluster_name, str)
        or not re.fullmatch(r"[a-z0-9]([-a-z0-9]*[a-z0-9])?", cluster_name)
    ):
        raise Metal3SkillError("CAPI_CLUSTER_NAME_INVALID")
    cluster_result = _invoke(
        runner,
        [
            "get",
            "clusters.cluster.x-k8s.io",
            cluster_name,
            "--namespace",
            namespace,
            "-o",
            "json",
        ],
        60,
    )
    try:
        cluster = yaml.safe_load(cluster_result.get("stdout", ""))
    except (TypeError, ValueError, yaml.YAMLError) as exc:
        raise Metal3SkillError("CAPI_CLUSTER_STATUS_INVALID") from exc
    if not isinstance(cluster, dict):
        raise Metal3SkillError("CAPI_CLUSTER_STATUS_INVALID")
    metadata = cluster.get("metadata", {})
    status = cluster.get("status", {})
    if not isinstance(metadata, dict) or not isinstance(status, dict):
        raise Metal3SkillError("CAPI_CLUSTER_STATUS_INVALID")
    generation = metadata.get("generation")
    observed_generation = status.get("observedGeneration")
    if (
        not isinstance(generation, int)
        or isinstance(generation, bool)
        or generation < 1
        or not isinstance(observed_generation, int)
        or isinstance(observed_generation, bool)
        or observed_generation < 0
    ):
        raise Metal3SkillError("CAPI_CLUSTER_GENERATION_INVALID")
    condition_items = status.get("conditions", [])
    if not isinstance(condition_items, list):
        raise Metal3SkillError("CAPI_CLUSTER_CONDITIONS_INVALID")
    conditions = {
        item.get("type"): item.get("status")
        for item in condition_items
        if isinstance(item, dict)
    }
    control_plane_ready = (
        conditions.get("ControlPlaneReady") == "True"
        and observed_generation >= generation
    )
    return {
        "cluster_name": cluster_name,
        "namespace": namespace,
        "cluster_uid": metadata.get("uid"),
        "generation": generation,
        "observed_generation": observed_generation,
        "control_plane_ready": control_plane_ready,
        "conditions": conditions,
        "failure_reason": status.get("failureReason"),
        "failure_message": str(status.get("failureMessage", ""))[:2000],
        "side_effects": False,
    }
