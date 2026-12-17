"""Observe the PXE provisioning chain without bypassing the Metal3 operator.

The EPH owns Ironic and the Baremetal Operator. BMO is the component that reacts
to a BMH and drives Ironic; writing Ironic's provisioning state directly would
race with BMO and could leave the BMH and the node in different states. This
module therefore reads both sides of the chain and reports where it stopped:
BMH online/boot MAC, Ironic node identity, Ironic provision state, and whether
the node is still transitioning or has failed.

A node reaching ``active`` proves Ironic booted IPA, wrote the image and marked
the node deployed. It does not prove the machine subsequently booted from its
local disk: that requires a vendor-side power/boot observation, so the result
reports ``local_disk_boot`` as ``not_verified`` instead of inventing evidence.
"""

from __future__ import annotations

import collections.abc
import re
from typing import Any

from packages.agent_contracts.ironic_api import (
    IronicObservationError,
    get_ironic_node,
    ironic_api_configured,
)

from .ironic_auth import IronicAuthError, resolve_ironic_api_environment
from .metal3_skill import Metal3SkillError, observe_baremetalhosts

_NAMESPACE = re.compile(r"^[a-z0-9]([-a-z0-9]*[a-z0-9])?$")
_HOST_NAME = re.compile(r"^[a-z0-9]([-a-z0-9.]*[a-z0-9])?$")
_MAC = re.compile(r"^(?:[0-9a-fA-F]{2}:){5}[0-9a-fA-F]{2}$")
_STABLE_STATES = {"available", "active"}
_PROVISIONED_STATES = {"active"}
_TRANSITION_STATES = {
    "deploying",
    "deploy wait",
    "deploying failed",
    "inspecting",
    "inspect wait",
    "cleaning",
    "clean wait",
    "cleaning failed",
}


class PxeChainError(ValueError):
    """Raised when the chain cannot be observed at all."""

    def __init__(self, code: str, detail: str = "") -> None:
        super().__init__(code)
        self.code = code
        self.detail = detail


def _namespace(value: Any) -> str:
    if not isinstance(value, str) or not _NAMESPACE.fullmatch(value):
        raise PxeChainError("PXE_CHAIN_NAMESPACE_INVALID")
    return value


def _host_names(value: Any) -> list[str] | None:
    if value is None:
        return None
    if (
        not isinstance(value, list)
        or not 1 <= len(value) <= 2500
        or any(
            not isinstance(name, str) or not _HOST_NAME.fullmatch(name)
            for name in value
        )
        or len(value) != len(set(value))
    ):
        raise PxeChainError("PXE_CHAIN_HOST_LIST_INVALID")
    return value


def _uuid(value: Any) -> str:
    if not isinstance(value, str) or not re.fullmatch(
        r"^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[1-5][0-9a-fA-F]{3}-"
        r"[89abAB][0-9a-fA-F]{3}-[0-9a-fA-F]{12}$",
        value,
    ):
        raise PxeChainError("PXE_CHAIN_IRONIC_NODE_ID_INVALID")
    return value.lower()


def _phase(
    bmh_state: Any,
    node: collections.abc.Mapping[str, Any],
) -> tuple[str, list[str]]:
    problems: list[str] = []
    if node["maintenance"]:
        problems.append("IRONIC_NODE_IN_MAINTENANCE")
        return "failed", problems
    if node["last_error"]:
        problems.append("IRONIC_NODE_HAS_ERROR")
        return "failed", problems
    ironic_state = str(node["provision_state"])
    if node["target_provision_state"] is not None:
        return "transitioning", problems
    if ironic_state in _PROVISIONED_STATES:
        if bmh_state in {"provisioning", "provisioned", "ready"}:
            return "provisioned", problems
        problems.append("BMH_AND_IRONIC_DISAGREE")
        return "inconsistent", problems
    if ironic_state in _STABLE_STATES:
        if bmh_state not in {"available", "ready", "provisioned", "inspecting"}:
            problems.append("BMH_AND_IRONIC_DISAGREE")
            return "inconsistent", problems
        return "ready", problems
    if ironic_state in _TRANSITION_STATES:
        return "transitioning", problems
    return "pending", problems


def observe_pxe_chain(
    payload: dict[str, Any],
    runner: Any,
    environ: collections.abc.Mapping[str, str] | None = None,
    opener: Any = None,
) -> dict[str, Any]:
    """Return a read-only snapshot of the BMO/Ironic PXE chain.

    ``host_names`` is optional; when omitted every BMH in the namespace is
    observed. The function fails when Ironic cannot be reached because a
    snapshot that silently omits the Ironic side would look healthy while the
    provisioning chain is actually unobservable.
    """

    if not isinstance(payload, dict):
        raise PxeChainError("PXE_CHAIN_PAYLOAD_INVALID")
    namespace = _namespace(payload.get("namespace", "metal3"))
    host_names = _host_names(payload.get("host_names"))
    try:
        resolved = resolve_ironic_api_environment(
            runner,
            environ=environ,
            namespace=environ.get("IRONIC_NAMESPACE", "baremetal-operator-system"),
        )
        if not ironic_api_configured(resolved):
            raise PxeChainError("PXE_CHAIN_IRONIC_API_NOT_CONFIGURED")
    except IronicAuthError as exc:
        raise PxeChainError(
            "PXE_CHAIN_IRONIC_AUTH_UNAVAILABLE",
            f"{exc.code}:{exc.detail}" if exc.detail else exc.code,
        ) from exc
    except IronicObservationError as exc:
        raise PxeChainError("PXE_CHAIN_IRONIC_API_CONFIGURATION_INVALID", str(exc)) from exc
    try:
        inventory = observe_baremetalhosts({"namespace": namespace}, runner)
    except Metal3SkillError as exc:
        raise PxeChainError("PXE_CHAIN_BMH_INVENTORY_FAILED", str(exc)) from exc
    by_name = {host["name"]: host for host in inventory["hosts"]}
    if host_names is None:
        selected = list(by_name.values())
    else:
        missing = sorted(set(host_names) - set(by_name))
        if missing:
            raise PxeChainError(
                "PXE_CHAIN_BMH_NOT_FOUND",
                ",".join(missing),
            )
        selected = [by_name[name] for name in host_names]
    if not selected:
        raise PxeChainError("PXE_CHAIN_NO_BMH")

    hosts: list[dict[str, Any]] = []
    blockers: list[dict[str, str]] = []
    for host in selected:
        name = host["name"]
        boot_mac = host.get("boot_mac_address")
        if not isinstance(boot_mac, str) or not _MAC.fullmatch(boot_mac):
            blockers.append({"host": name, "code": "PXE_CHAIN_BOOT_MAC_INVALID"})
        provisioning_id = host.get("provisioning_id")
        if provisioning_id is None:
            blockers.append({"host": name, "code": "PXE_CHAIN_IRONIC_NODE_ID_MISSING"})
            hosts.append({
                "name": name,
                "bmh_state": host.get("provisioning_state"),
                "ironic_state": None,
                "phase": "failed",
                "local_disk_boot": "not_verified",
            })
            continue
        try:
            node_uuid = _uuid(provisioning_id)
            node = get_ironic_node(node_uuid, environ=resolved, opener=opener)
        except IronicObservationError as exc:
            blockers.append({"host": name, "code": f"PXE_CHAIN_IRONIC_OBSERVATION_FAILED:{exc}"})
            hosts.append({
                "name": name,
                "bmh_state": host.get("provisioning_state"),
                "ironic_state": None,
                "phase": "failed",
                "local_disk_boot": "not_verified",
            })
            continue
        phase, problems = _phase(host.get("provisioning_state"), node)
        for problem in problems:
            blockers.append({"host": name, "code": problem})
        hosts.append({
            "name": name,
            "namespace": host.get("namespace", namespace),
            "boot_mac_address": boot_mac,
            "online": host.get("online"),
            "bmh_state": host.get("provisioning_state"),
            "operational_status": host.get("operational_status"),
            "ironic_uuid": node_uuid,
            "ironic_state": node["provision_state"],
            "ironic_target_state": node["target_provision_state"],
            "maintenance": node["maintenance"],
            "last_error": node["last_error"],
            "phase": phase,
            "local_disk_boot": "not_verified",
        })

    ready_hosts = [host for host in hosts if host["phase"] == "ready"]
    provisioned = [host for host in hosts if host["phase"] == "provisioned"]
    transitioning = [host for host in hosts if host["phase"] == "transitioning"]
    failed = [host for host in hosts if host["phase"] == "failed"]
    inconsistent = [host for host in hosts if host["phase"] == "inconsistent"]
    chain_ready = (
        not blockers
        and not failed
        and not inconsistent
        and all(host["phase"] in {"ready", "provisioned"} for host in hosts)
    )
    return {
        "namespace": namespace,
        "host_count": len(hosts),
        "ready_host_count": len(ready_hosts),
        "provisioned_host_count": len(provisioned),
        "transitioning_host_count": len(transitioning),
        "failed_host_count": len(failed),
        "inconsistent_host_count": len(inconsistent),
        "chain_ready": chain_ready,
        "blockers": blockers,
        "hosts": hosts,
        "local_disk_boot_verified": False,
        "local_disk_boot_note": (
            "Ironic active proves image deployment, not the subsequent local-disk "
            "boot. Confirm that with a BMC boot observation."
        ),
        "side_effects": False,
    }
