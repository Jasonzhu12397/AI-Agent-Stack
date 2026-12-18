from __future__ import annotations

import copy
import ipaddress
import json
import os
import re
import tempfile
import time
from collections.abc import Callable
from pathlib import Path
from typing import Any

import yaml

from packages.agent_contracts.sriov_device_plugin import (
    SriovDevicePluginConfigError,
    render_sriov_device_plugin_configmap,
    validate_sriov_device_plugin_config,
)

from .ntp_policy import (
    NtpPolicyError,
    normalize_ironic_ntp_sources,
    render_worker_chrony_pre_kubeadm_command,
)
from .user_data_binding import UserDataBindingError, bind_user_data

MAX_WORKERS = 2500
FIELD_MANAGER = "ai-agent-target-agent"
MANAGED_BY_LABEL = "ai-agent-stack.io/managed-by"
DEPLOYMENT_ID_LABEL = "ai-agent-stack.io/deployment-id"
TARGET_CLUSTER_UID_ANNOTATION = "ai-agent-stack.io/target-cluster-uid"
CLUSTER_NAME_LABEL = "cluster.x-k8s.io/cluster-name"

RESOURCE_TYPES = {
    "MachineDeployment": {
        "group": "cluster.x-k8s.io",
        "plural": "machinedeployments",
        "crd": "machinedeployments.cluster.x-k8s.io",
    },
    "KubeadmConfigTemplate": {
        "group": "bootstrap.cluster.x-k8s.io",
        "plural": "kubeadmconfigtemplates",
        "crd": "kubeadmconfigtemplates.bootstrap.cluster.x-k8s.io",
    },
    "Metal3MachineTemplate": {
        "group": "infrastructure.cluster.x-k8s.io",
        "plural": "metal3machinetemplates",
        "crd": "metal3machinetemplates.infrastructure.cluster.x-k8s.io",
    },
    "Metal3DataTemplate": {
        "group": "infrastructure.cluster.x-k8s.io",
        "plural": "metal3datatemplates",
        "crd": "metal3datatemplates.infrastructure.cluster.x-k8s.io",
    },
}
RESOURCE_ORDER = (
    "KubeadmConfigTemplate",
    "Metal3DataTemplate",
    "Metal3MachineTemplate",
    "MachineDeployment",
)


class WorkerProvisioningError(ValueError):
    def __init__(self, message: str, side_effects: bool = False) -> None:
        super().__init__(message)
        self.side_effects = side_effects


def _name(value: Any, field: str) -> str:
    if (
        not isinstance(value, str)
        or len(value) > 63
        or not re.fullmatch(r"[a-z0-9]([-a-z0-9]*[a-z0-9])?", value)
    ):
        raise WorkerProvisioningError(f"WORKER_PROVISIONING_{field}_INVALID")
    return value


def _run(
    runner: Callable[..., dict[str, Any]],
    arguments: list[str],
    timeout: int = 60,
    max_output_bytes: int = 8 * 1024 * 1024,
    lease_lost_event: Any = None,
) -> dict[str, Any]:
    if lease_lost_event is not None and lease_lost_event.is_set():
        raise WorkerProvisioningError("WORKER_PROVISIONING_COMMAND_LEASE_LOST")
    runner_arguments = {
        "timeout": timeout,
        "max_output_bytes": max_output_bytes,
    }
    if lease_lost_event is not None:
        runner_arguments["lease_lost_event"] = lease_lost_event
    try:
        result = runner(arguments, **runner_arguments)
    except TypeError as exc:
        if lease_lost_event is not None:
            raise WorkerProvisioningError(
                "WORKER_PROVISIONING_LEASE_AWARE_RUNNER_REQUIRED"
            ) from exc
        raise
    if lease_lost_event is not None and lease_lost_event.is_set():
        raise WorkerProvisioningError("WORKER_PROVISIONING_COMMAND_LEASE_LOST")
    if not isinstance(result, dict) or result.get("available") is not True:
        if isinstance(result, dict) and result.get("error") == "COMMAND_LEASE_LOST":
            raise WorkerProvisioningError("WORKER_PROVISIONING_COMMAND_LEASE_LOST")
        raise WorkerProvisioningError("WORKER_PROVISIONING_KUBERNETES_API_FAILED")
    return result


def _not_found(result: dict[str, Any]) -> bool:
    error = result.get("stderr", "").lower()
    return "notfound" in error or "not found" in error


def _load_manifests(value: Any) -> list[dict[str, Any]]:
    if not isinstance(value, list) or not value:
        raise WorkerProvisioningError("WORKER_PROVISIONING_RESOURCE_PLAN_REQUIRED")
    documents = []
    for item in value:
        if not isinstance(item, dict):
            raise WorkerProvisioningError("WORKER_PROVISIONING_RESOURCE_INVALID")
        documents.append(copy.deepcopy(item))
    return documents


def _crd_version_is_served(
    runner: Callable[..., dict[str, Any]],
    kind: str,
    api_version: str,
) -> None:
    info = RESOURCE_TYPES[kind]
    result = _run(runner, ["get", "crd", info["crd"], "-o", "json"])
    try:
        document = json.loads(result.get("stdout", ""))
    except (TypeError, ValueError) as exc:
        raise WorkerProvisioningError("WORKER_PROVISIONING_CRD_JSON_INVALID") from exc
    spec = document.get("spec", {})
    versions = spec.get("versions", [])
    group, version = api_version.split("/", 1)
    if group != info["group"]:
        raise WorkerProvisioningError("WORKER_PROVISIONING_API_GROUP_MISMATCH")
    served = [
        item for item in versions
        if isinstance(item, dict) and item.get("name") == version and item.get("served") is True
    ]
    if not served:
        raise WorkerProvisioningError(f"WORKER_PROVISIONING_CRD_VERSION_NOT_SERVED:{kind}")
    schema = served[0].get("schema", {}).get("openAPIV3Schema")
    if not isinstance(schema, dict) or schema.get("type") != "object":
        raise WorkerProvisioningError(f"WORKER_PROVISIONING_CRD_SCHEMA_MISSING:{kind}")


def _cluster_uid(
    runner: Callable[..., dict[str, Any]],
    namespace: str,
    cluster_name: str,
    proof: dict[str, Any],
) -> tuple[str, str]:
    result = _run(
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
    )
    try:
        cluster = json.loads(result.get("stdout", ""))
    except (TypeError, ValueError) as exc:
        raise WorkerProvisioningError(
            "WORKER_PROVISIONING_TARGET_CLUSTER_JSON_INVALID"
        ) from exc
    metadata = cluster.get("metadata", {})
    uid = metadata.get("uid")
    annotations = metadata.get("annotations", {})
    if uid != proof.get("target_cluster_uid"):
        raise WorkerProvisioningError("WORKER_PROVISIONING_TARGET_CLUSTER_UID_MISMATCH")
    if annotations.get("ai-agent-stack.io/source-cluster-uid") != proof.get("source_cluster_uid"):
        raise WorkerProvisioningError("WORKER_PROVISIONING_SOURCE_CLUSTER_ANNOTATION_MISMATCH")
    control_plane_ref = cluster.get("spec", {}).get("controlPlaneRef", {})
    if (
        control_plane_ref.get("apiGroup") != "controlplane.cluster.x-k8s.io"
        or control_plane_ref.get("kind") != "KubeadmControlPlane"
    ):
        raise WorkerProvisioningError("WORKER_PROVISIONING_KUBEADM_CONTROL_PLANE_REF_REQUIRED")
    control_plane_name = _name(control_plane_ref.get("name"), "CONTROL_PLANE_NAME")
    control_plane_result = _run(
        runner,
        [
            "get",
            "kubeadmcontrolplanes.controlplane.cluster.x-k8s.io",
            control_plane_name,
            "--namespace",
            namespace,
            "-o",
            "json",
        ],
    )
    try:
        control_plane = json.loads(control_plane_result.get("stdout", ""))
    except (TypeError, ValueError) as exc:
        raise WorkerProvisioningError(
            "WORKER_PROVISIONING_CONTROL_PLANE_JSON_INVALID"
        ) from exc
    version = control_plane.get("spec", {}).get("version")
    if not isinstance(version, str) or not version:
        raise WorkerProvisioningError("WORKER_PROVISIONING_CONTROL_PLANE_VERSION_REQUIRED")
    return uid, version


def _network_contract(
    contract: Any,
    data_template: dict[str, Any],
) -> set[str]:
    if not isinstance(contract, dict):
        raise WorkerProvisioningError("WORKER_PROVISIONING_NETWORK_CONTRACT_REQUIRED")
    control_interface = contract.get("control_plane_interface")
    data_interface = contract.get("data_plane_interface")
    optional_interfaces: dict[str, str] = {}
    for field in ("dpdk_interface", "roce_interface"):
        interface = contract.get(field)
        if interface is None:
            continue
        if not isinstance(interface, str) or not re.fullmatch(r"[A-Za-z0-9_.:@-]{1,64}", interface):
            raise WorkerProvisioningError("WORKER_PROVISIONING_NETWORK_INTERFACES_INVALID")
        optional_interfaces[field] = interface
    if (
        not isinstance(control_interface, str)
        or not control_interface
        or not isinstance(data_interface, str)
        or not data_interface
        or control_interface == data_interface
    ):
        raise WorkerProvisioningError("WORKER_PROVISIONING_NETWORK_INTERFACES_INVALID")
    all_interfaces = [control_interface, data_interface, *optional_interfaces.values()]
    if len(all_interfaces) != len(set(all_interfaces)):
        raise WorkerProvisioningError("WORKER_PROVISIONING_NETWORK_INTERFACES_INVALID")
    try:
        control_network = ipaddress.ip_network(
            contract.get("control_plane_cidr"),
            strict=False,
        )
        data_network = ipaddress.ip_network(
            contract.get("data_plane_cidr"),
            strict=False,
        )
    except (TypeError, ValueError) as exc:
        raise WorkerProvisioningError("WORKER_PROVISIONING_NETWORK_CIDR_INVALID") from exc
    if control_network.version != data_network.version or control_network.overlaps(data_network):
        raise WorkerProvisioningError("WORKER_PROVISIONING_CONTROL_DATA_NETWORK_OVERLAP")
    mtu = contract.get("data_plane_mtu")
    if not isinstance(mtu, int) or isinstance(mtu, bool) or not 576 <= mtu <= 9216:
        raise WorkerProvisioningError("WORKER_PROVISIONING_DATA_PLANE_MTU_INVALID")
    required_features = (
        "calico_enabled",
        "multus_enabled",
        "ovs_enabled",
    )
    if any(contract.get(feature) is not True for feature in required_features):
        raise WorkerProvisioningError("WORKER_PROVISIONING_DATA_PLANE_FEATURES_INCOMPLETE")
    if contract.get("pod_traffic_network") != "data":
        raise WorkerProvisioningError("WORKER_PROVISIONING_POD_TRAFFIC_MUST_USE_DATA_PLANE")
    required_attachments = contract.get("required_network_attachments")
    if not isinstance(required_attachments, list):
        raise WorkerProvisioningError("WORKER_PROVISIONING_REQUIRED_NETWORK_ATTACHMENTS_INVALID")
    attachment_keys = set()
    required_sriov_resources = set()
    required_ovs_count = 0
    for attachment in required_attachments:
        if not isinstance(attachment, dict):
            raise WorkerProvisioningError("WORKER_PROVISIONING_REQUIRED_NETWORK_ATTACHMENT_INVALID")
        attachment_namespace = attachment.get("namespace")
        attachment_name = attachment.get("name")
        cni_type = attachment.get("cni_type")
        resource_name = attachment.get("resource_name")
        if (
            not isinstance(attachment_namespace, str)
            or not attachment_namespace
            or not isinstance(attachment_name, str)
            or not attachment_name
            or not isinstance(cni_type, str)
            or cni_type not in {"sriov", "ovs"}
            or (cni_type == "sriov" and (not isinstance(resource_name, str) or not resource_name))
            or (cni_type == "ovs" and resource_name is not None)
        ):
            raise WorkerProvisioningError("WORKER_PROVISIONING_REQUIRED_NETWORK_ATTACHMENT_INVALID")
        key = (attachment_namespace, attachment_name)
        if key in attachment_keys:
            raise WorkerProvisioningError(
                "WORKER_PROVISIONING_REQUIRED_NETWORK_ATTACHMENT_DUPLICATE"
            )
        attachment_keys.add(key)
        if cni_type == "sriov":
            required_sriov_resources.add(resource_name)
        else:
            required_ovs_count += 1
    if required_ovs_count < 1:
        raise WorkerProvisioningError("WORKER_PROVISIONING_OVS_NETWORK_ATTACHMENT_REQUIRED")
    if required_sriov_resources and contract.get("sriov_cni_enabled") is not True:
        raise WorkerProvisioningError("WORKER_PROVISIONING_SRIOV_CNI_REQUIRED")
    if "dpdk_interface" in optional_interfaces and contract.get("sriov_dpdk_enabled") is not True:
        raise WorkerProvisioningError("WORKER_PROVISIONING_DPDK_FEATURE_REQUIRED")

    network_data = data_template.get("spec", {}).get("networkData")
    if not isinstance(network_data, dict):
        raise WorkerProvisioningError("WORKER_PROVISIONING_METAL3_NETWORK_DATA_REQUIRED")
    links = network_data.get("links", {})
    ethernets = links.get("ethernets", []) if isinstance(links, dict) else []
    if isinstance(ethernets, dict):
        interface_ids = set(ethernets)
    elif isinstance(ethernets, list):
        interface_ids = {
            item.get("id")
            for item in ethernets
            if isinstance(item, dict) and isinstance(item.get("id"), str)
        }
    else:
        interface_ids = set()
    for link_type in ("bonds", "vlans"):
        definitions = links.get(link_type, []) if isinstance(links, dict) else []
        if isinstance(definitions, dict):
            interface_ids.update(definitions)
        elif isinstance(definitions, list):
            interface_ids.update(
                item.get("id") for item in definitions
                if isinstance(item, dict) and isinstance(item.get("id"), str)
            )
    if not set(all_interfaces).issubset(interface_ids):
        raise WorkerProvisioningError("WORKER_PROVISIONING_NETWORK_INTERFACE_NOT_IN_DATA_TEMPLATE")
    networks = network_data.get("networks")
    if not isinstance(networks, dict) or not networks:
        raise WorkerProvisioningError("WORKER_PROVISIONING_NETWORK_SUBNETS_REQUIRED")
    interface_bindings: dict[str, tuple[str, dict[str, Any]]] = {}
    for network_name, entries in networks.items():
        if not isinstance(network_name, str) or not isinstance(entries, list):
            raise WorkerProvisioningError("WORKER_PROVISIONING_NETWORK_SUBNETS_INVALID")
        for entry in entries:
            if not isinstance(entry, dict):
                raise WorkerProvisioningError("WORKER_PROVISIONING_NETWORK_ENTRY_INVALID")
            link = entry.get("link")
            if not isinstance(link, str) or not link:
                raise WorkerProvisioningError("WORKER_PROVISIONING_NETWORK_LINK_INVALID")
            if link in interface_bindings:
                raise WorkerProvisioningError(
                    "WORKER_PROVISIONING_NETWORK_INTERFACE_MAPPED_MULTIPLE_TIMES"
                )
            interface_bindings[link] = (network_name, entry)
    control_binding = interface_bindings.get(control_interface)
    data_binding = interface_bindings.get(data_interface)
    optional_bindings = {
        field: interface_bindings.get(interface)
        for field, interface in optional_interfaces.items()
    }
    if control_binding is None or data_binding is None:
        raise WorkerProvisioningError("WORKER_PROVISIONING_NETWORK_LINK_MAPPING_INCOMPLETE")
    if control_binding[0] == data_binding[0]:
        raise WorkerProvisioningError("WORKER_PROVISIONING_CONTROL_DATA_NETWORK_NOT_SEPARATED")
    occupied_networks = {control_binding[0], data_binding[0]}
    for field, binding in optional_bindings.items():
        if binding is None:
            raise WorkerProvisioningError("WORKER_PROVISIONING_NETWORK_LINK_MAPPING_INCOMPLETE")
        if binding[0] in occupied_networks:
            raise WorkerProvisioningError("WORKER_PROVISIONING_DATA_PLANE_NETWORK_NOT_SEPARATED")
        occupied_networks.add(binding[0])
    if not isinstance(data_binding[1].get("ipAddressFromIPPool"), str):
        raise WorkerProvisioningError("WORKER_PROVISIONING_DATA_INTERFACE_IP_POOL_REQUIRED")
    return required_sriov_resources


def _verify_network_attachment_definitions(
    runner: Callable[..., dict[str, Any]],
    contract: dict[str, Any],
) -> list[dict[str, str]]:
    attachments = contract.get("required_network_attachments")
    if not isinstance(attachments, list) or not attachments:
        raise WorkerProvisioningError("WORKER_PROVISIONING_REQUIRED_NETWORK_ATTACHMENTS_INVALID")
    evidence = []
    for attachment in attachments:
        namespace = attachment["namespace"]
        name = attachment["name"]
        cni_type = attachment["cni_type"]
        result = _run(
            runner,
            [
                "get",
                "network-attachment-definitions.k8s.cni.cncf.io",
                name,
                "--namespace",
                namespace,
                "-o",
                "json",
            ],
            timeout=60,
            max_output_bytes=1024 * 1024,
        )
        if result.get("returncode", 0) != 0:
            if _not_found(result):
                raise WorkerProvisioningError(
                    "WORKER_PROVISIONING_NETWORK_ATTACHMENT_NOT_FOUND"
                )
            raise WorkerProvisioningError(
                "WORKER_PROVISIONING_NETWORK_ATTACHMENT_LOOKUP_FAILED"
            )
        try:
            document = json.loads(result.get("stdout", ""))
        except (TypeError, ValueError) as exc:
            raise WorkerProvisioningError(
                "WORKER_PROVISIONING_NETWORK_ATTACHMENT_JSON_INVALID"
            ) from exc
        if not isinstance(document, dict):
            raise WorkerProvisioningError(
                "WORKER_PROVISIONING_NETWORK_ATTACHMENT_JSON_INVALID"
            )
        metadata = document.get("metadata")
        spec = document.get("spec")
        if (
            not isinstance(metadata, dict)
            or not isinstance(spec, dict)
            or metadata.get("name") != name
            or metadata.get("namespace") != namespace
        ):
            raise WorkerProvisioningError(
                "WORKER_PROVISIONING_NETWORK_ATTACHMENT_IDENTITY_MISMATCH"
            )
        raw_config = spec.get("config")
        try:
            config = json.loads(raw_config) if isinstance(raw_config, str) else raw_config
        except (TypeError, ValueError) as exc:
            raise WorkerProvisioningError(
                "WORKER_PROVISIONING_NETWORK_ATTACHMENT_CONFIG_INVALID"
            ) from exc
        if not isinstance(config, dict):
            raise WorkerProvisioningError(
                "WORKER_PROVISIONING_NETWORK_ATTACHMENT_CONFIG_INVALID"
            )
        plugins = config.get("plugins")
        plugin_configs = plugins if isinstance(plugins, list) else [config]
        matching_plugins = [
            plugin for plugin in plugin_configs
            if isinstance(plugin, dict) and plugin.get("type") == cni_type
        ]
        if not matching_plugins:
            raise WorkerProvisioningError(
                "WORKER_PROVISIONING_NETWORK_ATTACHMENT_CNI_TYPE_MISMATCH"
            )
        if cni_type == "sriov" and not any(
            plugin.get("resourceName") == attachment["resource_name"]
            for plugin in matching_plugins
        ):
            raise WorkerProvisioningError(
                "WORKER_PROVISIONING_NETWORK_ATTACHMENT_SRIOV_RESOURCE_MISMATCH"
            )
        evidence.append({
            "namespace": namespace,
            "name": name,
            "cni_type": cni_type,
            **(
                {"resource_name": attachment["resource_name"]}
                if cni_type == "sriov"
                else {}
            ),
        })
    return evidence


def _toleration_matches(required: dict[str, Any], actual: dict[str, Any]) -> bool:
    for key in ("key", "operator", "value", "effect", "tolerationSeconds"):
        expected = required.get(key)
        observed = actual.get(key)
        if key == "operator":
            expected = expected or "Equal"
            observed = observed or "Equal"
        if expected is not None and observed != expected:
            return False
    return True


def _verify_sriov_device_plugin_daemonsets(
    runner: Callable[..., dict[str, Any]],
    namespace: str,
    value: Any,
    *,
    require_ready: bool = False,
    lease_lost_event: Any = None,
) -> list[dict[str, Any]]:
    try:
        pools = validate_sriov_device_plugin_config(value)
    except SriovDevicePluginConfigError as exc:
        raise WorkerProvisioningError(
            "WORKER_PROVISIONING_SRIOV_DEVICE_PLUGIN_CONFIG_INVALID"
        ) from exc
    if not pools:
        raise WorkerProvisioningError("WORKER_PROVISIONING_SRIOV_DEVICE_PLUGIN_REQUIRED")
    result = _run(
        runner,
        ["get", "daemonsets.apps", "--namespace", namespace, "-o", "json"],
        timeout=60,
        max_output_bytes=4 * 1024 * 1024,
        lease_lost_event=lease_lost_event,
    )
    if result.get("returncode", 0) != 0:
        if _not_found(result):
            raise WorkerProvisioningError(
                "WORKER_PROVISIONING_SRIOV_DEVICE_PLUGIN_DAEMONSET_NOT_FOUND"
            )
        raise WorkerProvisioningError(
            "WORKER_PROVISIONING_SRIOV_DEVICE_PLUGIN_DAEMONSET_LOOKUP_FAILED"
        )
    try:
        document = json.loads(result.get("stdout", ""))
    except (TypeError, ValueError) as exc:
        raise WorkerProvisioningError(
            "WORKER_PROVISIONING_SRIOV_DEVICE_PLUGIN_DAEMONSET_INVENTORY_INVALID"
        ) from exc
    if not isinstance(document, dict) or not isinstance(document.get("items"), list):
        raise WorkerProvisioningError(
            "WORKER_PROVISIONING_SRIOV_DEVICE_PLUGIN_DAEMONSET_INVENTORY_INVALID"
        )
    daemonsets = []
    for item in document["items"]:
        if not isinstance(item, dict):
            continue
        metadata = item.get("metadata")
        spec = item.get("spec")
        if not isinstance(metadata, dict) or metadata.get("namespace") != namespace:
            continue
        if not isinstance(spec, dict):
            continue
        template = spec.get("template")
        if not isinstance(template, dict):
            continue
        pod_spec = template.get("spec")
        if not isinstance(pod_spec, dict):
            continue
        daemonsets.append((item, pod_spec))
    evidence = []
    for pool_name, pool in pools.items():
        configmap_name = pool["sriov_network_device_plugin_configmap_name"]
        candidates = []
        for daemonset, pod_spec in daemonsets:
            volumes = pod_spec.get("volumes", [])
            if isinstance(volumes, list) and any(
                isinstance(volume, dict)
                and isinstance(volume.get("configMap"), dict)
                and volume["configMap"].get("name") == configmap_name
                for volume in volumes
            ):
                candidates.append((daemonset, pod_spec))
        if not candidates:
            raise WorkerProvisioningError(
                "WORKER_PROVISIONING_SRIOV_DEVICE_PLUGIN_DAEMONSET_NOT_FOUND"
            )
        policy_matches = []
        ready_matches = []
        for daemonset, pod_spec in candidates:
            node_selector = pod_spec.get("nodeSelector", {})
            tolerations = pod_spec.get("tolerations", [])
            if not isinstance(node_selector, dict) or not isinstance(tolerations, list):
                continue
            selectors_match = all(
                node_selector.get(key) == value
                for key, value in pool["node_selectors"].items()
            )
            tolerations_match = all(
                any(
                    isinstance(actual, dict) and _toleration_matches(required, actual)
                    for actual in tolerations
                )
                for required in pool["tolerations"]
            )
            if not selectors_match or not tolerations_match:
                continue
            policy_matches.append(daemonset)
            if not require_ready:
                ready_matches.append(daemonset)
                continue
            status = daemonset.get("status", {})
            desired = status.get("desiredNumberScheduled")
            ready = status.get("numberReady")
            if (
                isinstance(desired, int)
                and not isinstance(desired, bool)
                and desired > 0
                and isinstance(ready, int)
                and not isinstance(ready, bool)
                and ready >= desired
            ):
                ready_matches.append(daemonset)
        if not policy_matches:
            raise WorkerProvisioningError(
                "WORKER_PROVISIONING_SRIOV_DEVICE_PLUGIN_SCHEDULING_POLICY_MISMATCH"
            )
        if require_ready and len(ready_matches) != len(policy_matches):
            raise WorkerProvisioningError(
                "WORKER_PROVISIONING_SRIOV_DEVICE_PLUGIN_NOT_READY"
            )
        matching = ready_matches if require_ready else policy_matches
        evidence.append({
            "pool": pool_name,
            "configmap": configmap_name,
            "daemonsets": sorted(
                item["metadata"].get("name", "")
                for item in matching
            ),
            "node_selectors": pool["node_selectors"],
            "tolerations": pool["tolerations"],
        })
    return evidence


def _verify_sriov_node_resources(
    runner: Callable[..., dict[str, Any]],
    value: Any,
    lease_lost_event: Any = None,
) -> list[dict[str, Any]]:
    try:
        pools = validate_sriov_device_plugin_config(value)
    except SriovDevicePluginConfigError as exc:
        raise WorkerProvisioningError(
            "WORKER_PROVISIONING_SRIOV_DEVICE_PLUGIN_CONFIG_INVALID"
        ) from exc
    evidence = []
    for pool_name, pool in pools.items():
        node_selectors = pool["node_selectors"]
        selector = ",".join(
            f"{key}={value}" for key, value in sorted(node_selectors.items())
        )
        result = _run(
            runner,
            ["get", "nodes", "--selector", selector, "-o", "json"],
            timeout=60,
            max_output_bytes=16 * 1024 * 1024,
            lease_lost_event=lease_lost_event,
        )
        if result.get("returncode", 0) != 0:
            raise WorkerProvisioningError(
                "WORKER_PROVISIONING_SRIOV_NODE_INVENTORY_LOOKUP_FAILED"
            )
        try:
            document = json.loads(result.get("stdout", ""))
        except (TypeError, ValueError) as exc:
            raise WorkerProvisioningError(
                "WORKER_PROVISIONING_SRIOV_NODE_INVENTORY_INVALID"
            ) from exc
        if not isinstance(document, dict) or not isinstance(document.get("items"), list):
            raise WorkerProvisioningError(
                "WORKER_PROVISIONING_SRIOV_NODE_INVENTORY_INVALID"
            )
        matching_nodes = []
        for node in document["items"]:
            if not isinstance(node, dict):
                continue
            metadata = node.get("metadata")
            if not isinstance(metadata, dict):
                continue
            labels = metadata.get("labels")
            if not isinstance(labels, dict):
                continue
            if all(labels.get(key) == expected for key, expected in node_selectors.items()):
                matching_nodes.append(node)
        if not matching_nodes:
            raise WorkerProvisioningError(
                "WORKER_PROVISIONING_SRIOV_POOL_NODES_NOT_FOUND"
            )
        resource_list = pool["sriov_network_device_plugin_configmap_data"].get(
            "resourceList"
        )
        if not isinstance(resource_list, list) or not resource_list:
            raise WorkerProvisioningError(
                "WORKER_PROVISIONING_SRIOV_CONFIGMAP_CONTENT_INVALID"
            )
        resource_names = [
            f"{resource['resourcePrefix']}/{resource['resourceName']}"
            for resource in resource_list
        ]
        verified_nodes = []
        for node in matching_nodes:
            metadata = node["metadata"]
            status = node.get("status")
            if not isinstance(status, dict):
                raise WorkerProvisioningError(
                    "WORKER_PROVISIONING_SRIOV_RESOURCE_NOT_ADVERTISED"
                )
            capacity = status.get("capacity")
            allocatable = status.get("allocatable")
            if not isinstance(capacity, dict) or not isinstance(allocatable, dict):
                raise WorkerProvisioningError(
                    "WORKER_PROVISIONING_SRIOV_RESOURCE_NOT_ADVERTISED"
                )
            for resource_name in resource_names:
                try:
                    capacity_count = int(capacity.get(resource_name, "0"))
                    allocatable_count = int(allocatable.get(resource_name, "0"))
                except (TypeError, ValueError):
                    capacity_count = 0
                    allocatable_count = 0
                if capacity_count < 1 or allocatable_count < 1:
                    raise WorkerProvisioningError(
                        "WORKER_PROVISIONING_SRIOV_RESOURCE_NOT_ADVERTISED"
                    )
            verified_nodes.append(metadata.get("name", ""))
        evidence.append({
            "pool": pool_name,
            "node_selector": node_selectors,
            "nodes": sorted(verified_nodes),
            "resources": sorted(resource_names),
        })
    return evidence


def _ip_pool_references(value: Any) -> set[str]:
    references = set()
    if isinstance(value, dict):
        for key, item in value.items():
            if key in {"ipAddressFromIPPool", "gatewayFromIPPool"}:
                if isinstance(item, str) and item:
                    references.add(item)
            references.update(_ip_pool_references(item))
    elif isinstance(value, list):
        for item in value:
            references.update(_ip_pool_references(item))
    return references


def _verify_ip_pools(
    runner: Callable[..., dict[str, Any]],
    namespace: str,
    cluster_name: str,
    data_template: dict[str, Any],
) -> list[str]:
    references = sorted(
        _ip_pool_references(data_template.get("spec", {}).get("networkData", {}))
    )
    if not references:
        return []
    result = _run(
        runner,
        [
            "get",
            "ippools.ipam.metal3.io",
            "--namespace",
            namespace,
            "-o",
            "json",
        ],
    )
    try:
        document = json.loads(result.get("stdout", ""))
    except (TypeError, ValueError) as exc:
        raise WorkerProvisioningError("WORKER_PROVISIONING_IP_POOL_INVENTORY_INVALID") from exc
    items = document.get("items")
    if not isinstance(items, list):
        raise WorkerProvisioningError("WORKER_PROVISIONING_IP_POOL_INVENTORY_INVALID")
    pools = {
        item.get("metadata", {}).get("name"): item
        for item in items
        if isinstance(item, dict)
    }
    for name in references:
        pool = pools.get(name)
        if not pool:
            raise WorkerProvisioningError(f"WORKER_PROVISIONING_IP_POOL_NOT_FOUND:{name}")
        if pool.get("spec", {}).get("clusterName") != cluster_name:
            raise WorkerProvisioningError(
                f"WORKER_PROVISIONING_IP_POOL_CLUSTER_MISMATCH:{name}"
            )
    return references


def _ensure_worker_ntp(
    kubeadm_template: dict[str, Any],
    ironic_internal_ntp_ips: tuple[str, ...],
) -> None:
    spec = kubeadm_template.get("spec", {}).get("template", {}).get("spec")
    if not isinstance(spec, dict):
        raise WorkerProvisioningError("WORKER_PROVISIONING_KUBEADM_TEMPLATE_SPEC_INVALID")
    commands = spec.setdefault("preKubeadmCommands", [])
    if not isinstance(commands, list) or not all(isinstance(item, str) for item in commands):
        raise WorkerProvisioningError("WORKER_PROVISIONING_PRE_KUBEADM_COMMANDS_INVALID")
    ntp_commands = [
        command for command in commands
        if "chronyc -n sources" in command or "chronyc tracking" in command
    ]
    if ntp_commands:
        script = "\n".join(ntp_commands)
        sources = re.findall(r"(?m)^\s*server\s+(\S+)", script)
        required = (
            "chronyc -n sources",
            "chronyc tracking",
            "Leap status",
            "systemctl restart",
            "$2 == required[i]",
            "selected = 1",
        )
        if (
            tuple(sources) != ironic_internal_ntp_ips
            or re.search(r"(?m)^\s*pool\s+", script)
            or not all(marker in script for marker in required)
        ):
            raise WorkerProvisioningError("WORKER_PROVISIONING_WORKER_NTP_SCRIPT_INVALID")
        return
    try:
        commands.append(render_worker_chrony_pre_kubeadm_command(ironic_internal_ntp_ips))
    except NtpPolicyError as exc:
        raise WorkerProvisioningError("WORKER_PROVISIONING_WORKER_NTP_IP_INVALID") from exc


def _validate_references(
    documents: list[dict[str, Any]],
    cluster_name: str,
) -> tuple[dict[str, Any], dict[str, Any], dict[str, Any], dict[str, Any]]:
    by_kind: dict[str, dict[str, Any]] = {}
    for document in documents:
        kind = document.get("kind")
        if kind not in RESOURCE_TYPES or kind in by_kind:
            raise WorkerProvisioningError(
                "WORKER_PROVISIONING_RESOURCE_KIND_UNSUPPORTED_OR_DUPLICATE"
            )
        by_kind[kind] = document
    required = (
        "MachineDeployment",
        "KubeadmConfigTemplate",
        "Metal3MachineTemplate",
        "Metal3DataTemplate",
    )
    if any(kind not in by_kind for kind in required):
        raise WorkerProvisioningError("WORKER_PROVISIONING_REQUIRED_RESOURCE_MISSING")

    machine_deployment = by_kind["MachineDeployment"]
    md_spec = machine_deployment.get("spec", {})
    if md_spec.get("clusterName") != cluster_name:
        raise WorkerProvisioningError("WORKER_PROVISIONING_MACHINE_DEPLOYMENT_CLUSTER_MISMATCH")
    template_spec = md_spec.get("template", {}).get("spec", {})
    bootstrap_ref = template_spec.get("bootstrap", {}).get("configRef", {})
    infrastructure_ref = template_spec.get("infrastructureRef", {})
    kubeadm_template = by_kind["KubeadmConfigTemplate"]
    metal3_template = by_kind["Metal3MachineTemplate"]
    data_template = by_kind["Metal3DataTemplate"]

    if (
        bootstrap_ref.get("kind") != "KubeadmConfigTemplate"
        or bootstrap_ref.get("apiGroup") != RESOURCE_TYPES["KubeadmConfigTemplate"]["group"]
        or bootstrap_ref.get("name") != kubeadm_template.get("metadata", {}).get("name")
    ):
        raise WorkerProvisioningError("WORKER_PROVISIONING_BOOTSTRAP_TEMPLATE_REFERENCE_INVALID")
    if (
        infrastructure_ref.get("kind") != "Metal3MachineTemplate"
        or infrastructure_ref.get("apiGroup") != RESOURCE_TYPES["Metal3MachineTemplate"]["group"]
        or infrastructure_ref.get("name") != metal3_template.get("metadata", {}).get("name")
    ):
        raise WorkerProvisioningError(
            "WORKER_PROVISIONING_INFRASTRUCTURE_TEMPLATE_REFERENCE_INVALID"
        )

    data_template_name = (
        metal3_template.get("spec", {}).get("template", {}).get("spec", {})
        .get("dataTemplate", {}).get("name")
    )
    if data_template_name != data_template.get("metadata", {}).get("name"):
        raise WorkerProvisioningError("WORKER_PROVISIONING_DATA_TEMPLATE_REFERENCE_INVALID")
    if data_template.get("spec", {}).get("clusterName") != cluster_name:
        raise WorkerProvisioningError("WORKER_PROVISIONING_DATA_TEMPLATE_CLUSTER_MISMATCH")
    return machine_deployment, kubeadm_template, metal3_template, data_template


def _prepare_manifests(
    documents: list[dict[str, Any]],
    namespace: str,
    cluster_name: str,
    deployment_id: str,
    target_cluster_uid: str,
    ironic_internal_ntp_ips: tuple[str, ...],
    network_contract: dict[str, Any],
) -> list[dict[str, Any]]:
    ordered = []
    by_kind = {item["kind"]: item for item in documents}
    for kind in RESOURCE_ORDER:
        document = by_kind[kind]
        api_version = document.get("apiVersion")
        if not isinstance(api_version, str) or "/" not in api_version:
            raise WorkerProvisioningError("WORKER_PROVISIONING_API_VERSION_INVALID")
        metadata = document.get("metadata")
        if not isinstance(metadata, dict):
            raise WorkerProvisioningError("WORKER_PROVISIONING_METADATA_REQUIRED")
        if metadata.get("namespace") != namespace:
            raise WorkerProvisioningError("WORKER_PROVISIONING_NAMESPACE_MISMATCH")
        _name(metadata.get("name"), "RESOURCE_NAME")
        labels = metadata.setdefault("labels", {})
        annotations = metadata.setdefault("annotations", {})
        if not isinstance(labels, dict) or not isinstance(annotations, dict):
            raise WorkerProvisioningError("WORKER_PROVISIONING_METADATA_LABELS_INVALID")
        if labels.get(MANAGED_BY_LABEL) not in (None, "target-agent"):
            raise WorkerProvisioningError("WORKER_PROVISIONING_RESOURCE_OWNER_CONFLICT")
        if labels.get(DEPLOYMENT_ID_LABEL) not in (None, deployment_id):
            raise WorkerProvisioningError("WORKER_PROVISIONING_DEPLOYMENT_OWNER_CONFLICT")
        if annotations.get(TARGET_CLUSTER_UID_ANNOTATION) not in (None, target_cluster_uid):
            raise WorkerProvisioningError("WORKER_PROVISIONING_TARGET_UID_OWNER_CONFLICT")
        labels[MANAGED_BY_LABEL] = "target-agent"
        labels[DEPLOYMENT_ID_LABEL] = deployment_id
        labels[CLUSTER_NAME_LABEL] = cluster_name
        annotations[TARGET_CLUSTER_UID_ANNOTATION] = target_cluster_uid
        ordered.append(document)

    md = by_kind["MachineDeployment"]
    md_spec = md.get("spec", {})
    replicas = md_spec.get("replicas")
    if (
        not isinstance(replicas, int)
        or isinstance(replicas, bool)
        or not 1 <= replicas <= MAX_WORKERS
    ):
        raise WorkerProvisioningError("WORKER_PROVISIONING_REPLICA_COUNT_INVALID")
    selector = md_spec.get("selector", {}).get("matchLabels")
    template_metadata = md_spec.get("template", {}).get("metadata", {})
    template_labels = template_metadata.get("labels")
    if not isinstance(selector, dict) or not selector or not isinstance(template_labels, dict):
        raise WorkerProvisioningError("WORKER_PROVISIONING_MACHINE_SELECTOR_INVALID")
    if selector.get(CLUSTER_NAME_LABEL) != cluster_name:
        raise WorkerProvisioningError("WORKER_PROVISIONING_MACHINE_SELECTOR_CLUSTER_LABEL_REQUIRED")
    if any(template_labels.get(key) != value for key, value in selector.items()):
        raise WorkerProvisioningError("WORKER_PROVISIONING_MACHINE_SELECTOR_TEMPLATE_MISMATCH")
    if template_labels.get(CLUSTER_NAME_LABEL) != cluster_name:
        raise WorkerProvisioningError("WORKER_PROVISIONING_MACHINE_TEMPLATE_CLUSTER_LABEL_REQUIRED")
    _ensure_worker_ntp(by_kind["KubeadmConfigTemplate"], ironic_internal_ntp_ips)
    _network_contract(network_contract, by_kind["Metal3DataTemplate"])
    return ordered


def _verify_existing_ownership(
    runner: Callable[..., dict[str, Any]],
    documents: list[dict[str, Any]],
    namespace: str,
    deployment_id: str,
    target_cluster_uid: str,
) -> dict[str, dict[str, Any]]:
    existing_resources = {}
    for document in documents:
        kind = document["kind"]
        info = RESOURCE_TYPES[kind]
        name = document["metadata"]["name"]
        result = runner(
            [
                "get",
                info["plural"],
                name,
                "--namespace",
                namespace,
                "-o",
                "json",
            ],
            timeout=30,
            max_output_bytes=2 * 1024 * 1024,
        )
        if result.get("available") is not True:
            if _not_found(result):
                continue
            raise WorkerProvisioningError("WORKER_PROVISIONING_EXISTING_RESOURCE_LOOKUP_FAILED")
        try:
            existing = json.loads(result.get("stdout", ""))
        except (TypeError, ValueError) as exc:
            raise WorkerProvisioningError(
                "WORKER_PROVISIONING_EXISTING_RESOURCE_JSON_INVALID"
            ) from exc
        metadata = existing.get("metadata", {})
        labels = metadata.get("labels", {})
        annotations = metadata.get("annotations", {})
        if (
            labels.get(MANAGED_BY_LABEL) != "target-agent"
            or labels.get(DEPLOYMENT_ID_LABEL) != deployment_id
            or annotations.get(TARGET_CLUSTER_UID_ANNOTATION) != target_cluster_uid
        ):
            raise WorkerProvisioningError("WORKER_PROVISIONING_EXISTING_RESOURCE_NOT_OWNED")
        existing_resources[kind] = existing
    return existing_resources


def _available_bmh_count(
    runner: Callable[..., dict[str, Any]],
    namespace: str,
) -> int:
    result = _run(
        runner,
        [
            "get",
            "baremetalhosts.metal3.io",
            "--namespace",
            namespace,
            "-o",
            "json",
        ],
    )
    try:
        document = json.loads(result.get("stdout", ""))
    except (TypeError, ValueError) as exc:
        raise WorkerProvisioningError("WORKER_PROVISIONING_BMH_INVENTORY_INVALID") from exc
    hosts = document.get("items")
    if not isinstance(hosts, list):
        raise WorkerProvisioningError("WORKER_PROVISIONING_BMH_INVENTORY_INVALID")
    available = 0
    for host in hosts:
        spec = host.get("spec", {})
        status = host.get("status", {})
        provisioning = status.get("provisioning", {})
        if (
            spec.get("online") is not False
            and spec.get("consumerRef") is None
            and provisioning.get("state") in ("ready", "available")
            and status.get("operationalStatus") == "OK"
            and not status.get("errorMessage")
        ):
            available += 1
    return available


def _prepare_sriov_device_plugin_configmaps(
    value: Any,
    namespace: str,
    deployment_id: str,
    cluster_name: str,
    target_cluster_uid: str,
) -> list[dict[str, Any]]:
    if value is None:
        return []
    try:
        pools = validate_sriov_device_plugin_config(value)
    except SriovDevicePluginConfigError as exc:
        raise WorkerProvisioningError(str(exc)) from exc
    configmaps = {}
    for pool in pools.values():
        try:
            configmap = render_sriov_device_plugin_configmap(
                pool,
                namespace=namespace,
                deployment_id=deployment_id,
                cluster_name=cluster_name,
                target_cluster_uid=target_cluster_uid,
            )
        except SriovDevicePluginConfigError as exc:
            raise WorkerProvisioningError(str(exc)) from exc
        name = configmap["metadata"]["name"]
        existing = configmaps.get(name)
        if existing is not None and existing != configmap:
            raise WorkerProvisioningError("SRIOV_DEVICE_PLUGIN_CONFIGMAP_CONTENT_CONFLICT")
        configmaps[name] = configmap
    return list(configmaps.values())


def _verify_sriov_configmap_ownership(
    runner: Callable[..., dict[str, Any]],
    configmaps: list[dict[str, Any]],
    namespace: str,
    deployment_id: str,
    cluster_name: str,
) -> None:
    for configmap in configmaps:
        name = configmap["metadata"]["name"]
        result = runner(
            ["get", "configmaps", name, "--namespace", namespace, "-o", "json"],
            timeout=60,
            max_output_bytes=4 * 1024 * 1024,
        )
        if not result.get("available"):
            error_text = result.get("stderr", "")
            if isinstance(error_text, str) and re.search(
                r"\bnot\s*found\b|\bnotfound\b",
                error_text,
                flags=re.IGNORECASE,
            ):
                continue
            raise WorkerProvisioningError("SRIOV_DEVICE_PLUGIN_CONFIGMAP_LOOKUP_FAILED")
        try:
            existing = json.loads(result.get("stdout", ""))
        except (TypeError, ValueError) as exc:
            raise WorkerProvisioningError("SRIOV_DEVICE_PLUGIN_CONFIGMAP_JSON_INVALID") from exc
        if not isinstance(existing, dict):
            raise WorkerProvisioningError("SRIOV_DEVICE_PLUGIN_CONFIGMAP_JSON_INVALID")
        metadata = existing.get("metadata", {})
        if not isinstance(metadata, dict):
            raise WorkerProvisioningError("SRIOV_DEVICE_PLUGIN_CONFIGMAP_METADATA_INVALID")
        labels = metadata.get("labels", {})
        annotations = metadata.get("annotations", {})
        if not isinstance(annotations, dict):
            raise WorkerProvisioningError("SRIOV_DEVICE_PLUGIN_CONFIGMAP_METADATA_INVALID")
        if (
            not isinstance(labels, dict)
            or labels.get(MANAGED_BY_LABEL) != "target-agent"
            or labels.get(DEPLOYMENT_ID_LABEL) != deployment_id
            or labels.get(CLUSTER_NAME_LABEL) != cluster_name
            or annotations.get("ai-agent-stack.io/target-cluster-uid")
            != configmap["metadata"]["annotations"]["ai-agent-stack.io/target-cluster-uid"]
        ):
            raise WorkerProvisioningError("SRIOV_DEVICE_PLUGIN_CONFIGMAP_OWNERSHIP_CONFLICT")


def _bind_worker_node_user_data(
    node_user_data: Any,
    namespace: str,
    runner: Callable[..., dict[str, Any]],
    lease_lost_event: Any,
) -> dict[str, Any] | None:
    if node_user_data is None:
        return None
    if not isinstance(node_user_data, dict):
        raise WorkerProvisioningError("WORKER_PROVISIONING_NODE_USER_DATA_INVALID")
    # Worker BMHs are only claimed and labelled after the MachineDeployment is
    # applied, so a cluster label lookup here would miss every future worker.
    # The caller must name the hosts it reserved for this rollout.
    if not node_user_data.get("bmh_names"):
        raise WorkerProvisioningError(
            "WORKER_PROVISIONING_NODE_USER_DATA_BMH_NAMES_REQUIRED"
        )
    try:
        return bind_user_data(
            {
                "namespace": namespace,
                "bmh_names": node_user_data["bmh_names"],
                "user_data": node_user_data,
            },
            runner,
            lease_lost_event,
        )
    except UserDataBindingError as exc:
        raise WorkerProvisioningError(
            f"WORKER_PROVISIONING_NODE_USER_DATA_BIND_FAILED:{exc.code}",
            side_effects=getattr(exc, "side_effects", False),
        ) from exc


def execute_worker_provisioning(
    payload: dict[str, Any],
    deployment_context: dict[str, Any] | None,
    runner: Callable[..., dict[str, Any]],
    lease_lost_event: Any = None,
    environ: Any = None,
) -> dict[str, Any]:
    if not isinstance(payload, dict) or not isinstance(deployment_context, dict):
        raise WorkerProvisioningError("WORKER_PROVISIONING_TRUSTED_CONTEXT_REQUIRED")
    proof = deployment_context.get("eph_pivot_attestation")
    if not isinstance(proof, dict):
        raise WorkerProvisioningError("WORKER_PROVISIONING_PIVOT_ATTESTATION_REQUIRED")
    namespace = _name(payload.get("target_namespace"), "NAMESPACE")
    cluster_name = _name(payload.get("target_cluster_name"), "CLUSTER_NAME")
    deployment_id = _name(payload.get("deployment_id"), "DEPLOYMENT_ID")
    environment = os.environ if environ is None else environ
    configured_sriov_namespace = environment.get("SRIOV_DEVICE_PLUGIN_NAMESPACE")
    requested_sriov_namespace = payload.get("sriov_device_plugin_namespace")
    if (
        configured_sriov_namespace
        and requested_sriov_namespace
        and configured_sriov_namespace != requested_sriov_namespace
    ):
        raise WorkerProvisioningError(
            "WORKER_PROVISIONING_SRIOV_NAMESPACE_MISMATCH"
        )
    sriov_namespace = _name(
        requested_sriov_namespace or configured_sriov_namespace or namespace,
        "SRIOV_DEVICE_PLUGIN_NAMESPACE",
    )
    try:
        ironic_ntp_ips = normalize_ironic_ntp_sources(
            environment.get("IRONIC_INTERNAL_NTP_IPS")
            or environment.get("IRONIC_INTERNAL_NTP_IP", "")
        )
    except (NtpPolicyError, TypeError, ValueError) as exc:
        raise WorkerProvisioningError(
            "WORKER_PROVISIONING_IRONIC_INTERNAL_NTP_IP_REQUIRED"
        ) from exc

    target_uid, control_plane_version = _cluster_uid(
        runner,
        namespace,
        cluster_name,
        proof,
    )
    documents = _load_manifests(payload.get("worker_resources"))
    machine_deployment, _kubeadm, _metal3, _data = _validate_references(
        documents,
        cluster_name,
    )
    worker_version = (
        machine_deployment.get("spec", {})
        .get("template", {})
        .get("spec", {})
        .get("version")
    )
    if worker_version != control_plane_version:
        raise WorkerProvisioningError("WORKER_PROVISIONING_KUBERNETES_VERSION_MISMATCH")
    worker_network_contract = payload.get("worker_network_contract")
    required_sriov_resources = _network_contract(worker_network_contract, _data)
    network_attachment_evidence = _verify_network_attachment_definitions(
        runner,
        worker_network_contract,
    )
    ordered = _prepare_manifests(
        documents,
        namespace,
        cluster_name,
        deployment_id,
        target_uid,
        ironic_ntp_ips,
        worker_network_contract,
    )
    sriov_configmaps = _prepare_sriov_device_plugin_configmaps(
        payload.get("sriov_device_plugin"),
        sriov_namespace,
        deployment_id,
        cluster_name,
        target_uid,
    )
    configured_sriov_resources = set()
    for configmap in sriov_configmaps:
        try:
            config = json.loads(configmap["data"]["config.json"])
        except (KeyError, TypeError, ValueError) as exc:
            raise WorkerProvisioningError(
                "WORKER_PROVISIONING_SRIOV_CONFIGMAP_CONTENT_INVALID"
            ) from exc
        resources = config.get("resourceList") if isinstance(config, dict) else None
        if not isinstance(resources, list):
            raise WorkerProvisioningError(
                "WORKER_PROVISIONING_SRIOV_CONFIGMAP_CONTENT_INVALID"
            )
        for resource in resources:
            if not isinstance(resource, dict):
                raise WorkerProvisioningError(
                    "WORKER_PROVISIONING_SRIOV_CONFIGMAP_CONTENT_INVALID"
                )
            configured_sriov_resources.add(
                f"{resource.get('resourcePrefix')}/{resource.get('resourceName')}"
            )
    if not required_sriov_resources.issubset(configured_sriov_resources):
        raise WorkerProvisioningError(
            "WORKER_PROVISIONING_SRIOV_RESOURCE_NOT_CONFIGURED"
        )
    sriov_device_plugin_pool_evidence = _verify_sriov_device_plugin_daemonsets(
        runner,
        sriov_namespace,
        payload.get("sriov_device_plugin"),
        lease_lost_event=lease_lost_event,
    )
    for document in ordered:
        _crd_version_is_served(runner, document["kind"], document["apiVersion"])
    ip_pool_references = _verify_ip_pools(
        runner,
        namespace,
        cluster_name,
        _data,
    )
    existing_resources = _verify_existing_ownership(
        runner,
        ordered,
        namespace,
        deployment_id,
        target_uid,
    )
    _verify_sriov_configmap_ownership(
        runner,
        sriov_configmaps,
        sriov_namespace,
        deployment_id,
        cluster_name,
    )
    md_name = machine_deployment["metadata"]["name"]
    desired_replicas = machine_deployment["spec"]["replicas"]
    existing_machine_deployment = existing_resources.get("MachineDeployment")
    existing_replicas = (
        existing_machine_deployment.get("spec", {}).get("replicas", 0)
        if existing_machine_deployment
        else 0
    )
    if desired_replicas < existing_replicas:
        raise WorkerProvisioningError("WORKER_PROVISIONING_SCALE_DOWN_REQUIRES_DRAIN_EXECUTOR")
    additional_workers = desired_replicas - existing_replicas
    available_bmh_count = (
        _available_bmh_count(runner, namespace) if additional_workers else 0
    )
    if available_bmh_count < additional_workers:
        raise WorkerProvisioningError("WORKER_PROVISIONING_AVAILABLE_BMH_CAPACITY_INSUFFICIENT")

    node_user_data_evidence = _bind_worker_node_user_data(
        payload.get("node_user_data"),
        namespace,
        runner,
        lease_lost_event,
    )

    node_user_data_side_effects = bool(
        node_user_data_evidence and node_user_data_evidence.get("side_effects")
    )
    applied_output = []
    with tempfile.TemporaryDirectory(prefix="target-worker-plan-", dir="/tmp") as workdir:
        manifest_path = Path(workdir) / "worker-plan.yaml"
        dry_run_documents = [*sriov_configmaps, *ordered]
        manifest_path.write_text(
            yaml.safe_dump_all(dry_run_documents, sort_keys=False),
            encoding="utf-8",
        )
        os.chmod(manifest_path, 0o600)
        dry_run = _run(
            runner,
            [
                "apply",
                "--server-side",
                f"--field-manager={FIELD_MANAGER}",
                "--dry-run=server",
                "-f",
                str(manifest_path),
            ],
            timeout=180,
            lease_lost_event=lease_lost_event,
        )
        if lease_lost_event is not None and lease_lost_event.is_set():
            raise WorkerProvisioningError("WORKER_PROVISIONING_COMMAND_LEASE_LOST")
        for index, document in enumerate(dry_run_documents):
            if lease_lost_event is not None and lease_lost_event.is_set():
                raise WorkerProvisioningError(
                    "WORKER_PROVISIONING_COMMAND_LEASE_LOST",
                    side_effects=(bool(applied_output) or node_user_data_side_effects),
                )
            resource_path = Path(workdir) / f"resource-{index}.yaml"
            resource_path.write_text(
                yaml.safe_dump(document, sort_keys=False),
                encoding="utf-8",
            )
            os.chmod(resource_path, 0o600)
            try:
                applied = _run(
                    runner,
                    [
                        "apply",
                        "--server-side",
                        f"--field-manager={FIELD_MANAGER}",
                        "-f",
                        str(resource_path),
                    ],
                    timeout=180,
                    lease_lost_event=lease_lost_event,
                )
            except WorkerProvisioningError as exc:
                exc.side_effects = True
                raise
            applied_output.append(applied.get("stdout", ""))
        if lease_lost_event is not None and lease_lost_event.is_set():
            raise WorkerProvisioningError(
                "WORKER_PROVISIONING_COMMAND_LEASE_LOST",
                side_effects=(bool(applied_output) or node_user_data_side_effects),
            )

    md_name = machine_deployment["metadata"]["name"]
    observed = None
    for _attempt in range(20):
        if lease_lost_event is not None and lease_lost_event.is_set():
            raise WorkerProvisioningError(
                "WORKER_PROVISIONING_COMMAND_LEASE_LOST",
                side_effects=(bool(applied_output) or node_user_data_side_effects),
            )
        try:
            md_result = _run(
                runner,
                [
                    "get",
                    "machinedeployments",
                    md_name,
                    "--namespace",
                    namespace,
                    "-o",
                    "json",
                ],
                timeout=60,
                max_output_bytes=4 * 1024 * 1024,
            )
        except WorkerProvisioningError as exc:
            exc.side_effects = (bool(applied_output) or node_user_data_side_effects)
            raise
        try:
            observed = json.loads(md_result.get("stdout", ""))
        except (TypeError, ValueError) as exc:
            raise WorkerProvisioningError(
                "WORKER_PROVISIONING_MACHINE_DEPLOYMENT_JSON_INVALID",
                side_effects=(bool(applied_output) or node_user_data_side_effects),
            ) from exc
        observed_metadata = observed.get("metadata", {})
        generation = observed_metadata.get("generation", 0)
        status = observed.get("status", {})
        observed_generation = status.get("observedGeneration")
        updated_replicas = status.get("updatedReplicas")
        current_replicas = status.get("replicas")
        if (
            isinstance(generation, int)
            and not isinstance(generation, bool)
            and generation > 0
            and isinstance(observed_generation, int)
            and not isinstance(observed_generation, bool)
            and observed_generation >= generation
            and isinstance(updated_replicas, int)
            and not isinstance(updated_replicas, bool)
            and isinstance(current_replicas, int)
            and not isinstance(current_replicas, bool)
            and updated_replicas >= desired_replicas
            and current_replicas >= desired_replicas
        ):
            break
        time.sleep(3)
    else:
        raise WorkerProvisioningError(
            "WORKER_PROVISIONING_MACHINE_DEPLOYMENT_REPLICAS_NOT_RECONCILED",
            side_effects=(bool(applied_output) or node_user_data_side_effects),
        )
    observed_spec = observed.get("spec", {})
    desired = observed_spec.get("replicas")
    if (
        not isinstance(desired, int)
        or isinstance(desired, bool)
        or desired < 1
        or desired != desired_replicas
    ):
        raise WorkerProvisioningError(
            "WORKER_PROVISIONING_MACHINE_DEPLOYMENT_SPEC_INVALID",
            side_effects=(bool(applied_output) or node_user_data_side_effects),
        )
    try:
        daemonset_names = sorted({
            name
            for pool in sriov_device_plugin_pool_evidence
            for name in pool["daemonsets"]
        })
        for daemonset_name in daemonset_names:
            if lease_lost_event is not None and lease_lost_event.is_set():
                raise WorkerProvisioningError(
                    "WORKER_PROVISIONING_COMMAND_LEASE_LOST",
                    side_effects=(bool(applied_output) or node_user_data_side_effects),
                )
            try:
                rollout_result = _run(
                    runner,
                    [
                        "rollout",
                        "status",
                        "daemonset",
                        daemonset_name,
                        "--namespace",
                        sriov_namespace,
                        "--timeout=120s",
                    ],
                    timeout=130,
                    lease_lost_event=lease_lost_event,
                )
                if rollout_result.get("returncode", 0) != 0:
                    raise WorkerProvisioningError(
                        "WORKER_PROVISIONING_SRIOV_DEVICE_PLUGIN_ROLLOUT_FAILED"
                    )
            except WorkerProvisioningError as exc:
                if str(exc) == "WORKER_PROVISIONING_COMMAND_LEASE_LOST":
                    raise
                raise WorkerProvisioningError(
                    "WORKER_PROVISIONING_SRIOV_DEVICE_PLUGIN_ROLLOUT_FAILED"
                ) from exc
        sriov_device_plugin_ready_evidence = _verify_sriov_device_plugin_daemonsets(
            runner,
            sriov_namespace,
            payload.get("sriov_device_plugin"),
            require_ready=True,
            lease_lost_event=lease_lost_event,
        )
        sriov_node_resource_evidence = _verify_sriov_node_resources(
            runner,
            payload.get("sriov_device_plugin"),
            lease_lost_event,
        )
    except WorkerProvisioningError as exc:
        exc.side_effects = (bool(applied_output) or node_user_data_side_effects)
        raise
    return {
        "worker_provisioning_resources_applied": True,
        "worker_provisioning_server_dry_run_passed": True,
        "worker_provisioning_controller_observed": True,
        "machine_deployment": md_name,
        "available_bmh_count_before_provisioning": available_bmh_count,
        "preprovision_bmh_capacity_verified": available_bmh_count >= additional_workers,
        "preprovision_available_bmh_count": available_bmh_count,
        "controller_updated_replicas": observed.get("status", {}).get("updatedReplicas"),
        "controller_observed_generation": observed.get("status", {}).get("observedGeneration"),
        "machine_deployment_namespace": namespace,
        "desired_worker_count": desired,
        "worker_template_resources": [
            {
                "kind": item["kind"],
                "name": item["metadata"]["name"],
                "api_version": item["apiVersion"],
            }
            for item in ordered
        ],
        "ironic_internal_ntp_ips": list(ironic_ntp_ips),
        "worker_network_contract_validated": True,
        "verified_network_attachments": network_attachment_evidence,
        "required_sriov_resources": sorted(required_sriov_resources),
        "configured_sriov_resources": sorted(configured_sriov_resources),
        "sriov_device_plugin_namespace": sriov_namespace,
        "sriov_device_plugin_pools_verified": sriov_device_plugin_pool_evidence,
        "sriov_device_plugin_pools_ready": sriov_device_plugin_ready_evidence,
        "sriov_node_resources_verified": sriov_node_resource_evidence,
        "worker_ip_pools_verified": ip_pool_references,
        "node_user_data_binding": node_user_data_evidence,
        "target_cluster_uid": target_uid,
        "deployment_id": deployment_id,
        "target_cluster_name": cluster_name,
        "target_namespace": namespace,
        "worker_network_contract": copy.deepcopy(payload["worker_network_contract"]),
        "applied_stdout": "\n".join(applied_output)[-4000:],
        "dry_run_stdout": dry_run.get("stdout", "")[-4000:],
        "side_effects": True,
    }
