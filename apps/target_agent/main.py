from __future__ import annotations

import argparse
import hashlib
import json
import logging
import os
import re
import signal
import subprocess
import tempfile
import time
from datetime import UTC, datetime, timedelta
from typing import Any
from uuid import UUID

from packages.agent_contracts.etcd_backup import (
    ACTION as BACKUP_ACTION,
)
from packages.agent_contracts.etcd_backup import (
    STATUS_ACTION as BACKUP_STATUS_ACTION,
)
from packages.agent_contracts.etcd_backup import (
    EtcdBackupError,
)
from packages.agent_contracts.etcd_backup import (
    validate_request as validate_etcd_backup,
)
from packages.agent_contracts.host_network_observe import HostNetworkObserveError
from packages.agent_contracts.host_network_probe import collect_local_host_networks
from packages.agent_contracts.kubernetes_rollback import (
    ACTION as ROLLBACK_ACTION,
)
from packages.agent_contracts.kubernetes_rollback import (
    KubernetesRollbackError,
)
from packages.agent_contracts.kubernetes_rollback import (
    simulation_plan as rollback_simulation_plan,
)
from packages.agent_contracts.kubernetes_rollback import (
    validate_request as validate_kubernetes_rollback,
)
from packages.agent_contracts.kubernetes_upgrade import (
    READINESS_ACTION,
    RECOVERY_ACTION,
    KubernetesUpgradeError,
    readiness_report,
    simulation_plan,
    validate_recovery_request,
)
from packages.agent_contracts.kubernetes_upgrade import (
    validate_request as validate_kubernetes_upgrade,
)
from packages.agent_contracts.ntp_topology import NtpTopologyError, validate_worker_ntp_lists
from packages.agent_contracts.orchestration import TARGET_CHECKPOINT_PHASES
from packages.agent_contracts.os_image_build import (
    OsImageBuildError,
    execute_os_image_build,
)
from packages.agent_contracts.os_user_data import (
    OsUserDataError,
    render_user_data,
)
from packages.agent_contracts.outcomes import is_retryable_outcome
from packages.agent_contracts.pod_image_build import (
    PodImageBuildError,
    execute_pod_image_build,
)
from packages.agent_contracts.readonly_commands import (
    READONLY_ACTIONS,
    execute_readonly,
)
from packages.agent_memory_actions import handle as handle_agent_memory
from packages.agent_transport import (
    AgentControlClient,
    AgentSettings,
    AgentTransportError,
    CommandLeaseGuard,
    ConfigurationError,
)

from .capi_pivot import execute_capi_pivot
from .cluster_repair import ClusterRepairExecutionError, execute_cluster_repair
from .cluster_scale import ClusterScaleError, ClusterScaleExecutionError, execute_cluster_scale
from .control_stack_install import ControlStackInstallError, install_control_stack
from .eph_cleanup import EphCleanupError, execute_eph_cleanup
from .etcd_backup_exec import EtcdBackupExecutor
from .handoff import (
    HandoffError,
    HandoffPhase,
    evaluate_transition,
    validate_phase_evidence,
)
from .ironic_client import (
    IronicObservationError,
    get_ironic_node,
    ironic_api_configured,
)
from .kubectl_runner import run_kubectl as _kubectl
from .kubeovn_operator import KubeOvnOperatorError, execute_kubeovn_operator
from .kubeovn_ops import (
    KubeOvnOperationError,
    create_attachment,
    create_subnet,
    create_vpc,
    delete_attachment,
    delete_vpc,
)
from .kubernetes_rollback_exec import RollbackExecutionError, RollbackExecutor
from .kubernetes_upgrade_exec import UpgradeExecutionError, UpgradeExecutor
from .kubevirt_operator import KubeVirtOperatorError, execute_kubevirt_operator
from .kubevirt_ops import (
    KubeVirtOperationError,
    create_vm,
    delete_vm,
    migrate_vm,
    observe_kube_ovn,
    observe_workload_pools,
    set_vm_power,
)
from .leader_election import (
    KubernetesLeaseElector,
    LeaderLeaseGuard,
    LeaseElectionError,
)
from .metal3_ownership import Metal3OwnershipError, verify_metal3_ownership
from .network_fabric import NetworkFabricInstallError, execute_network_fabric
from .network_plugins import NetworkStackError, plan_network_stack
from .network_stack_adapter import (
    NetworkStackAdapterError,
    apply_network_stack,
    wait_for_network_stack_ready,
)
from .network_upgrade import (
    NetworkUpgradeExecutionError,
    execute_network_revisions,
    execute_network_rollback,
    execute_network_upgrade,
)
from .node_files import NodeFilesError
from .node_files import execute as execute_node_files
from .node_files import inspect_bundle as inspect_node_files
from .node_files import preflight as preflight_node_files
from .ntp_attestation import NtpAttestationError, verify_control_plane_ntp_bootstrap
from .ntp_policy import (
    NtpPolicyError,
    normalize_ironic_ntp_sources,
    probe_ironic_internal_ntp_endpoint,
    render_control_plane_chrony_config,
    render_control_plane_chrony_pre_kubeadm_command,
    render_worker_chrony_config,
    render_worker_chrony_pre_kubeadm_command,
    validate_control_plane_ntp_profile,
    validate_worker_ntp_sources,
)
from .post_pivot_lifecycle import (
    ClusterLifecycleError,
    observe_cluster_pools,
    recycle_cluster,
    scale_cluster_pools,
)
from .postflight import verify_target_postflight
from .sriov_operator import SriovOperatorError, execute_sriov_operator
from .storage_addon import StorageAddonInstallError, execute_storage_addon
from .switch_fabric import (\n    SwitchFabricError,\n    SwitchFabricFleetError,\n    apply_switch_bgp,\n    apply_switch_bgp_fleet,\n)
from .user_data_binding import (
    UserDataBindingError,
    bind_user_data,
    unbind_user_data,
    verify_user_data,
)
from .worker_attestation import WorkerAttestationError, verify_worker_readiness
from .worker_provisioning import WorkerProvisioningError, execute_worker_provisioning
from .write_permissions import WritePermissionError, verify_write_permissions

LOG = logging.getLogger("target-agent")
CAPABILITIES = [
    "target.cluster.observe",
    "target.control_stack.apply",
    "target.capi.observe",
    "target.capi.pivot.dry_run",
    "target.capi.pivot",
    "target.cluster.recycle",
    "target.cluster.pools.observe",
    "target.cluster.scale_pools",
    "target.metal3.observe",
    "target.kubevirt.observe",
    "target.kubevirt.deploy",
    "target.kubevirt.create",
    "target.kubevirt.start",
    "target.kubevirt.stop",
    "target.kubevirt.migrate",
    "target.kubevirt.delete",
    "target.kubeovn.observe",
    "target.kubeovn.deploy",
    "target.kubeovn.create_vpc",
    "target.kubeovn.delete_vpc",
    "target.kubeovn.create_subnet",
    "target.kubeovn.create_attachment",
    "target.kubeovn.delete_attachment",
    "target.workload.observe",
    "target.metal3.verify_ownership",
    "target.metal3.user_data.bind",
    "target.metal3.user_data.verify",
    "target.metal3.user_data.unbind",
    "target.worker.ntp.validate",
    "target.ntp.control_plane.render",
    "target.ntp.control_plane.verify_bootstrap",
    "target.ntp.internal.probe",
    "target.handoff.evaluate",
    "target.eph.cleanup",
    "target.worker.provision",
    "target.network.apply",
    "target.network.fabric.plan",
    "target.network.fabric.apply",
    "target.network.fabric.status",
    "target.network.fabric.switch.apply",
    "target.network.fabric.switch.status",
    "target.os_image.build",
    "target.os.user_data.render",
    "target.pod_image.build",
    "target.network.upgrade",
    "target.network.rollback",
    "target.network.revisions",
    "cluster.scale",
    "cluster.worker.repair",
]


MEMORY_ACTIONS = frozenset(
    {
        "target.node_files.diagnose",
        "target.memory.recall",
        "target.memory.stats",
        "target.memory.export",
        "target.memory.import",
        "target.memory.forget",
        "target.memory.prune",
    }
)

def _configure_in_cluster_kubeconfig() -> None:
    host = os.environ.get("KUBERNETES_SERVICE_HOST", "")
    port = os.environ.get("KUBERNETES_SERVICE_PORT_HTTPS", "443")
    token_file = "/var/run/secrets/kubernetes.io/serviceaccount/token"
    ca_file = "/var/run/secrets/kubernetes.io/serviceaccount/ca.crt"
    if not host or not os.path.isfile(token_file) or not os.path.isfile(ca_file):
        raise RuntimeError("In-cluster Kubernetes credentials are unavailable")
    config = {
        "apiVersion": "v1",
        "kind": "Config",
        "clusters": [{
            "name": "target",
            "cluster": {
                "server": f"https://{host}:{port}",
                "certificate-authority": ca_file,
            },
        }],
        "users": [{"name": "target-agent", "user": {"tokenFile": token_file}}],
        "contexts": [{
            "name": "target",
            "context": {"cluster": "target", "user": "target-agent"},
        }],
        "current-context": "target",
    }
    descriptor, path = tempfile.mkstemp(prefix="target-agent-", suffix=".kubeconfig", dir="/tmp")
    os.fchmod(descriptor, 0o600)
    with os.fdopen(descriptor, "w", encoding="utf-8") as stream:
        json.dump(config, stream)
    os.environ["KUBECONFIG"] = path


def _run_read_only(
    command: list[str],
    timeout: int = 20,
    stdin: str | None = None,
) -> dict[str, Any]:
    try:
        completed = subprocess.run(
            command,
            check=False,
            capture_output=True,
            text=True,
            timeout=timeout,
            env=dict(os.environ),
            input=stdin,
        )
    except (OSError, subprocess.TimeoutExpired) as exc:
        return {"available": False, "error": type(exc).__name__}
    return {
        "available": completed.returncode == 0,
        "returncode": completed.returncode,
        "stdout": completed.stdout[-4000:],
        "stderr": completed.stderr[-2000:],
    }


def _configured_ironic_ntp_ips() -> tuple[str, ...]:
    configured = (
        os.environ.get("IRONIC_INTERNAL_NTP_IPS")
        or os.environ.get("IRONIC_INTERNAL_NTP_IP", "")
    )
    if not configured:
        raise NtpPolicyError("IRONIC_INTERNAL_NTP_IP_CONFIGURATION_REQUIRED")
    return normalize_ironic_ntp_sources(configured)


def _require_configured_ironic_ntp_ips(requested: Any) -> tuple[str, ...]:
    expected = _configured_ironic_ntp_ips()
    supplied = normalize_ironic_ntp_sources(requested or "")
    if supplied != expected:
        raise NtpPolicyError("IRONIC_INTERNAL_NTP_IP_CONFIGURATION_MISMATCH")
    return expected


def _require_configured_ironic_internal_ntp_ip(requested: Any) -> str:
    return _require_configured_ironic_ntp_ips(requested)[0]


def _observe_target_metal3_ownership(
    payload: dict[str, Any],
    deployment_context: dict[str, Any] | None = None,
) -> dict[str, Any]:
    namespace = payload.get("namespace")
    cluster_name = payload.get("cluster_name")
    if (
        not isinstance(namespace, str)
        or not re.fullmatch(r"[a-z0-9]([-a-z0-9]*[a-z0-9])?", namespace)
        or not isinstance(cluster_name, str)
        or not re.fullmatch(r"[a-z0-9]([-a-z0-9]*[a-z0-9])?", cluster_name)
    ):
        raise Metal3OwnershipError("TARGET_METAL3_NAMESPACE_OR_CLUSTER_INVALID")
    resources = (
        (
            "cluster",
            [
                "get",
                "cluster.cluster.x-k8s.io",
                cluster_name,
                "--namespace",
                namespace,
                "-o",
                "json",
            ],
        ),
        (
            "machines",
            ["get", "machines.cluster.x-k8s.io", "--namespace", namespace, "-o", "json"],
        ),
        (
            "metal3machines",
            [
                "get",
                "metal3machines.infrastructure.cluster.x-k8s.io",
                "--namespace",
                namespace,
                "-o",
                "json",
            ],
        ),
        (
            "bmhs",
            ["get", "baremetalhosts.metal3.io", "--namespace", namespace, "-o", "json"],
        ),
    )
    documents = {}
    for name, arguments in resources:
        result = _kubectl(arguments, timeout=60, max_output_bytes=32 * 1024 * 1024)
        if not result["available"]:
            raise Metal3OwnershipError(f"TARGET_METAL3_OBSERVATION_FAILED:{name}")
        try:
            documents[name] = json.loads(result["stdout"])
        except ValueError as exc:
            raise Metal3OwnershipError(f"TARGET_METAL3_JSON_INVALID:{name}") from exc
    trusted_context = deployment_context if isinstance(deployment_context, dict) else {}
    attestation = trusted_context.get("eph_pivot_attestation")
    if not isinstance(attestation, dict):
        raise Metal3OwnershipError("SOURCE_BMH_PIVOT_ATTESTATION_REQUIRED")
    source_identities = attestation.get("source_bmh_identities")
    source_digest = attestation.get("source_bmh_digest")
    source_cluster_uid = attestation.get("source_cluster_uid")
    target_cluster_uid = attestation.get("target_cluster_uid")
    if (
        not isinstance(source_identities, list)
        or not source_identities
        or not isinstance(source_digest, str)
        or not re.fullmatch(r"[a-f0-9]{64}", source_digest)
        or not isinstance(source_cluster_uid, str)
        or not source_cluster_uid
        or not isinstance(target_cluster_uid, str)
        or not target_cluster_uid
        or not isinstance(attestation.get("source_agent_id"), str)
        or not attestation.get("source_agent_id")
        or not isinstance(attestation.get("command_id"), str)
        or not attestation.get("command_id")
        or not isinstance(attestation.get("attested_at"), str)
        or not attestation.get("attested_at")
    ):
        raise Metal3OwnershipError("SOURCE_BMH_PIVOT_ATTESTATION_INVALID")
    calculated_digest = hashlib.sha256(
        json.dumps(
            source_identities,
            sort_keys=True,
            separators=(",", ":"),
        ).encode("utf-8")
    ).hexdigest()
    cluster_document = documents["cluster"]
    cluster_metadata = (
        cluster_document.get("metadata")
        if isinstance(cluster_document, dict)
        else None
    )
    cluster_annotations = (
        cluster_metadata.get("annotations", {})
        if isinstance(cluster_metadata, dict)
        else None
    )
    if not isinstance(cluster_annotations, dict):
        raise Metal3OwnershipError("TARGET_CLUSTER_ANNOTATIONS_INVALID")
    if (
        calculated_digest != source_digest
        or attestation.get("target_bmh_digest") != source_digest
        or cluster_annotations.get("ai-agent-stack.io/source-cluster-uid")
        != source_cluster_uid
    ):
        raise Metal3OwnershipError("SOURCE_BMH_PIVOT_ATTESTATION_DIGEST_OR_CLUSTER_UID_MISMATCH")
    ownership = verify_metal3_ownership(
        documents["cluster"],
        documents["machines"],
        documents["metal3machines"],
        documents["bmhs"],
        source_identities,
    )
    if ownership.get("target_cluster_uid") != target_cluster_uid:
        raise Metal3OwnershipError("TARGET_CLUSTER_UID_DIFFERS_FROM_EPH_PIVOT_ATTESTATION")
    if not ironic_api_configured():
        raise Metal3OwnershipError("TARGET_IRONIC_API_CONFIGURATION_REQUIRED")
    ironic_nodes = []
    for host in documents["bmhs"].get("items", []):
        host_name = host.get("metadata", {}).get("name", "unknown")
        ironic_uuid = host.get("status", {}).get("provisioning", {}).get("ID")
        if not isinstance(ironic_uuid, str) or not ironic_uuid:
            raise Metal3OwnershipError(f"TARGET_BMH_IRONIC_UUID_MISSING:{host_name}")
        try:
            ironic_node = get_ironic_node(ironic_uuid)
        except IronicObservationError as exc:
            raise Metal3OwnershipError(
                f"TARGET_IRONIC_NODE_OBSERVATION_FAILED:{host_name}:{exc}"
            ) from exc
        if ironic_node["maintenance"]:
            raise Metal3OwnershipError(f"TARGET_IRONIC_NODE_IN_MAINTENANCE:{host_name}")
        if ironic_node["target_provision_state"] is not None:
            raise Metal3OwnershipError(f"TARGET_IRONIC_NODE_TRANSITIONING:{host_name}")
        if ironic_node["provision_state"] not in {"active", "available"}:
            raise Metal3OwnershipError(f"TARGET_IRONIC_NODE_NOT_STABLE:{host_name}")
        if ironic_node["last_error"]:
            raise Metal3OwnershipError(f"TARGET_IRONIC_NODE_HAS_ERROR:{host_name}")
        ironic_nodes.append({
            "uuid": ironic_node["uuid"],
            "provision_state": ironic_node["provision_state"],
            "maintenance": ironic_node["maintenance"],
        })
    ownership["target_ironic_inventory_verified"] = True
    ownership["ironic_node_count"] = len(ironic_nodes)
    ownership["ironic_nodes"] = ironic_nodes
    return ownership


def _observe_ready_master_count(cluster_name: str) -> int:
    if not isinstance(cluster_name, str) or not re.fullmatch(
        r"[a-z0-9]([-a-z0-9]*[a-z0-9])?",
        cluster_name,
    ):
        raise HandoffError("TARGET_CONTROL_PLANE_CLUSTER_NAME_INVALID")
    result = _kubectl(["get", "nodes", "-o", "json"])
    if not result["available"]:
        raise HandoffError("TARGET_CONTROL_PLANE_NODE_OBSERVATION_FAILED")
    try:
        document = json.loads(result["stdout"])
    except ValueError as exc:
        raise HandoffError("TARGET_CONTROL_PLANE_NODE_JSON_INVALID") from exc
    ready_masters = 0
    for node in document.get("items", []):
        labels = node.get("metadata", {}).get("labels", {})
        is_master = (
            labels.get("cluster.x-k8s.io/cluster-name") == cluster_name
            and (
                "node-role.kubernetes.io/control-plane" in labels
                or "node-role.kubernetes.io/master" in labels
            )
        )
        is_ready = any(
            condition.get("type") == "Ready" and condition.get("status") == "True"
            for condition in node.get("status", {}).get("conditions", [])
        )
        if is_master and is_ready:
            ready_masters += 1
    return ready_masters


def _observe_target_agent_readiness() -> dict[str, Any]:
    namespace = os.environ.get("AGENT_LEASE_NAMESPACE", "ai-agent-system")
    deployment_name = os.environ.get("TARGET_AGENT_DEPLOYMENT_NAME", "target-agent")
    lease_name = os.environ.get("AGENT_LEASE_NAME", "target-agent-leader")
    instance_id = os.environ.get("AGENT_INSTANCE_ID", "")
    if not instance_id:
        raise HandoffError("TARGET_AGENT_INSTANCE_ID_CONFIGURATION_REQUIRED")
    for value in (namespace, deployment_name, lease_name):
        if not re.fullmatch(r"[a-z0-9]([-a-z0-9]*[a-z0-9])?", value):
            raise HandoffError("TARGET_AGENT_READINESS_RESOURCE_NAME_INVALID")

    deployment_result = _kubectl([
        "get",
        "deployment",
        deployment_name,
        "--namespace",
        namespace,
        "-o",
        "json",
    ])
    if not deployment_result["available"]:
        raise HandoffError("TARGET_AGENT_DEPLOYMENT_OBSERVATION_FAILED")
    try:
        deployment = json.loads(deployment_result["stdout"])
    except ValueError as exc:
        raise HandoffError("TARGET_AGENT_DEPLOYMENT_JSON_INVALID") from exc
    deployment_spec = deployment.get("spec", {})
    deployment_status = deployment.get("status", {})
    desired = deployment_spec.get("replicas")
    if (
        desired != 3
        or deployment_status.get("observedGeneration", 0)
        < deployment.get("metadata", {}).get("generation", 0)
        or deployment_status.get("updatedReplicas", 0) != 3
        or deployment_status.get("availableReplicas", 0) != 3
        or deployment_status.get("readyReplicas", 0) != 3
    ):
        raise HandoffError("TARGET_AGENT_THREE_REPLICA_DEPLOYMENT_NOT_READY")

    lease_result = _kubectl([
        "get",
        "lease.coordination.k8s.io",
        lease_name,
        "--namespace",
        namespace,
        "-o",
        "json",
    ])
    if not lease_result["available"]:
        raise HandoffError("TARGET_AGENT_LEADER_LEASE_OBSERVATION_FAILED")
    try:
        lease = json.loads(lease_result["stdout"])
    except ValueError as exc:
        raise HandoffError("TARGET_AGENT_LEADER_LEASE_JSON_INVALID") from exc
    lease_spec = lease.get("spec", {})
    holder = lease_spec.get("holderIdentity")
    renew_time = KubernetesLeaseElector._parse_time(lease_spec.get("renewTime"))
    duration = lease_spec.get("leaseDurationSeconds")
    if (
        holder != instance_id
        or renew_time is None
        or not isinstance(duration, int)
        or isinstance(duration, bool)
        or duration < 10
        or datetime.now(UTC) >= renew_time + timedelta(seconds=duration)
    ):
        raise HandoffError("TARGET_AGENT_LEADER_LEASE_NOT_HELD_OR_EXPIRED")
    return {
        "target_agent_ready": True,
        "target_agent_leader_elected": True,
        "target_agent_replica_count": 3,
        "target_agent_available_replicas": 3,
        "target_agent_leader_identity": holder,
        "target_agent_lease_renew_time": renew_time.isoformat(),
        "side_effects": False,
    }


def _observe_target_capi_pivot(payload: dict[str, Any]) -> dict[str, Any]:
    namespace = payload.get("namespace")
    cluster_name = payload.get("cluster_name")
    source_uid = payload.get("source_cluster_uid")
    stable_identity = payload.get("stable_cluster_identity")
    if not all(isinstance(value, str) and value for value in (
        namespace, cluster_name, source_uid, stable_identity
    )):
        raise HandoffError("TARGET_CAPI_PIVOT_IDENTITY_INPUT_INVALID")
    result = _kubectl([
        "get",
        "cluster.cluster.x-k8s.io",
        cluster_name,
        "--namespace",
        namespace,
        "-o",
        "json",
    ])
    if not result["available"]:
        raise HandoffError("TARGET_CAPI_PIVOT_CLUSTER_NOT_FOUND")
    try:
        cluster = json.loads(result["stdout"])
    except ValueError as exc:
        raise HandoffError("TARGET_CAPI_PIVOT_CLUSTER_JSON_INVALID") from exc
    metadata = cluster.get("metadata", {})
    annotations = metadata.get("annotations", {})
    target_uid = metadata.get("uid")
    generation = metadata.get("generation", 0)
    status = cluster.get("status", {})
    ready = any(
        condition.get("type") == "Ready" and condition.get("status") == "True"
        for condition in status.get("conditions", [])
    )
    if not isinstance(target_uid, str) or not target_uid or target_uid == source_uid:
        raise HandoffError("TARGET_CAPI_PIVOT_TARGET_UID_INVALID")
    if annotations.get("ai-agent-stack.io/source-cluster-uid") != source_uid:
        raise HandoffError("TARGET_CAPI_PIVOT_SOURCE_UID_ANNOTATION_MISMATCH")
    if annotations.get("ai-agent-stack.io/stable-cluster-identity") != stable_identity:
        raise HandoffError("TARGET_CAPI_PIVOT_STABLE_IDENTITY_MISMATCH")
    if not ready or status.get("observedGeneration", 0) < generation:
        raise HandoffError("TARGET_CAPI_PIVOT_CLUSTER_NOT_READY")

    source_kubeconfig = os.environ.get("CAPI_PIVOT_SOURCE_KUBECONFIG", "")
    if not source_kubeconfig or not os.path.isfile(source_kubeconfig):
        raise HandoffError("TARGET_CAPI_PIVOT_SOURCE_OBSERVER_KUBECONFIG_REQUIRED")
    source_result = _kubectl(
        [
            "get",
            "cluster.cluster.x-k8s.io",
            cluster_name,
            "--namespace",
            namespace,
            "-o",
            "json",
        ],
        timeout=30,
        kubeconfig=source_kubeconfig,
    )
    source_error = source_result.get("stderr", "").lower()
    source_absent = (
        not source_result["available"]
        and (
            "notfound" in source_error
            or "not found" in source_error
        )
    )
    if not source_absent:
        if source_result["available"]:
            raise HandoffError("TARGET_CAPI_PIVOT_SOURCE_CLUSTER_STILL_PRESENT")
        raise HandoffError("TARGET_CAPI_PIVOT_SOURCE_ABSENCE_NOT_VERIFIED")

    required_controllers = [
        item.strip()
        for item in os.environ.get("TARGET_REQUIRED_CONTROLLER_DEPLOYMENTS", "").split(",")
        if item.strip()
    ]
    if not required_controllers:
        raise HandoffError("TARGET_CAPI_PIVOT_REQUIRED_CONTROLLER_POLICY_MISSING")
    deployment_result = _kubectl(
        ["get", "deployments", "-A", "-o", "json"],
        timeout=60,
        max_output_bytes=16 * 1024 * 1024,
    )
    if not deployment_result["available"]:
        raise HandoffError("TARGET_CAPI_PIVOT_CONTROLLER_OBSERVATION_FAILED")
    try:
        deployment_items = json.loads(deployment_result["stdout"]).get("items", [])
    except ValueError as exc:
        raise HandoffError("TARGET_CAPI_PIVOT_CONTROLLER_JSON_INVALID") from exc
    deployment_by_ref = {
        (
            item.get("metadata", {}).get("namespace"),
            item.get("metadata", {}).get("name"),
        ): item
        for item in deployment_items
    }
    for reference in required_controllers:
        if reference.count("/") != 1:
            raise HandoffError("TARGET_CAPI_PIVOT_CONTROLLER_POLICY_INVALID")
        controller_namespace, controller_name = reference.split("/", 1)
        deployment = deployment_by_ref.get((controller_namespace, controller_name))
        if deployment is None:
            raise HandoffError(
                f"TARGET_CAPI_PIVOT_CONTROLLER_MISSING:{reference}"
            )
        deployment_metadata = deployment.get("metadata", {})
        deployment_spec = deployment.get("spec", {})
        deployment_status = deployment.get("status", {})
        desired = deployment_spec.get("replicas", 1)
        if (
            not isinstance(desired, int)
            or desired < 1
            or deployment_metadata.get("generation", 0)
            > deployment_status.get("observedGeneration", 0)
            or deployment_status.get("availableReplicas", 0) < desired
            or deployment_status.get("updatedReplicas", 0) < desired
        ):
            raise HandoffError(
                f"TARGET_CAPI_PIVOT_CONTROLLER_NOT_READY:{reference}"
            )
    return {
        "source_cluster_absent": True,
        "source_cluster_absence_observed": True,
        "target_controllers_ready": True,
        "target_cluster_uid": target_uid,
        "target_source_cluster_uid_annotation": annotations[
            "ai-agent-stack.io/source-cluster-uid"
        ],
        "source_stable_cluster_identity": stable_identity,
        "target_stable_cluster_identity": annotations[
            "ai-agent-stack.io/stable-cluster-identity"
        ],
        "target_cluster_ownership_verified": True,
        "target_capi_cluster_ready": True,
        "capi_pivot_succeeded": True,
    }



def _ntp_policy_from_environment() -> tuple[list[str], list[str]]:
    approved_sources = [
        item.strip()
        for item in os.environ.get("APPROVED_EXTERNAL_NTP_SOURCES", "").split(",")
        if item.strip()
    ]
    worker_networks = [
        item.strip()
        for item in os.environ.get("WORKER_NETWORK_CIDRS", "").split(",")
        if item.strip()
    ]
    if not approved_sources or not worker_networks:
        raise NtpAttestationError("TARGET_NTP_TRUSTED_POLICY_CONFIGURATION_REQUIRED")
    try:
        validate_worker_ntp_lists(_configured_ironic_ntp_ips(), worker_networks)
    except (NtpPolicyError, NtpTopologyError) as exc:
        raise NtpAttestationError("TARGET_NTP_TRUSTED_POLICY_INVALID") from exc
    return approved_sources, worker_networks


def _observe_control_plane_ntp_bootstrap(payload: dict[str, Any]) -> dict[str, Any]:
    namespace = payload.get("namespace")
    if (
        not isinstance(namespace, str)
        or not re.fullmatch(r"[a-z0-9]([-a-z0-9]*[a-z0-9])?", namespace)
    ):
        raise NtpAttestationError("TARGET_NTP_NAMESPACE_INVALID")
    resources = (
        (
            "machines",
            [
                "get",
                "machines.cluster.x-k8s.io",
                "--namespace",
                namespace,
                "-o",
                "json",
            ],
        ),
        (
            "kubeadmconfigs",
            [
                "get",
                "kubeadmconfigs.bootstrap.cluster.x-k8s.io",
                "--namespace",
                namespace,
                "-o",
                "json",
            ],
        ),
    )
    documents = {}
    for name, arguments in resources:
        result = _kubectl(arguments, timeout=60, max_output_bytes=4 * 1024 * 1024)
        if not result["available"]:
            raise NtpAttestationError(f"TARGET_NTP_BOOTSTRAP_OBSERVATION_FAILED:{name}")
        try:
            documents[name] = json.loads(result["stdout"])
        except ValueError as exc:
            raise NtpAttestationError(f"TARGET_NTP_BOOTSTRAP_JSON_INVALID:{name}") from exc
    approved_sources, worker_networks = _ntp_policy_from_environment()
    return verify_control_plane_ntp_bootstrap(
        documents["machines"],
        documents["kubeadmconfigs"],
        approved_sources,
        worker_networks,
        payload.get("cluster_name"),
    )



def _validated_checkpoint_evidence(
    checkpoint: dict[str, Any],
    expected_phase: str,
) -> dict[str, Any]:
    if checkpoint.get("phase") != expected_phase:
        raise HandoffError("HANDOFF_DURABLE_CHECKPOINT_PHASE_MISMATCH")
    sequence = checkpoint.get("sequence")
    if not isinstance(sequence, int) or isinstance(sequence, bool) or sequence < 1:
        raise HandoffError("HANDOFF_DURABLE_CHECKPOINT_SEQUENCE_INVALID")
    state = checkpoint.get("state")
    if not isinstance(state, dict):
        raise HandoffError("HANDOFF_DURABLE_CHECKPOINT_STATE_INVALID")
    evidence = state.get("evidence")
    digest = state.get("state_digest")
    if not isinstance(evidence, dict) or not isinstance(digest, str):
        raise HandoffError("HANDOFF_DURABLE_CHECKPOINT_EVIDENCE_INVALID")
    if not re.fullmatch(r"[0-9a-f]{64}", digest):
        raise HandoffError("HANDOFF_DURABLE_CHECKPOINT_DIGEST_INVALID")
    canonical = json.dumps(
        evidence,
        sort_keys=True,
        separators=(",", ":"),
        ensure_ascii=False,
    ).encode("utf-8")
    actual_digest = hashlib.sha256(canonical).hexdigest()
    if actual_digest != digest:
        raise HandoffError("HANDOFF_DURABLE_CHECKPOINT_DIGEST_MISMATCH")
    return dict(evidence)


def _observe_worker_readiness(payload: dict[str, Any]) -> dict[str, Any]:
    namespace = payload.get("namespace")
    deployment_name = payload.get("machine_deployment_name")
    if (
        not isinstance(namespace, str)
        or not re.fullmatch(r"[a-z0-9]([-a-z0-9]*[a-z0-9])?", namespace)
        or not isinstance(deployment_name, str)
        or not re.fullmatch(r"[a-z0-9]([-a-z0-9]*[a-z0-9])?", deployment_name)
    ):
        raise WorkerAttestationError("WORKER_ATTESTATION_NAMESPACE_OR_DEPLOYMENT_INVALID")
    ntp_ips = _configured_ironic_ntp_ips()
    queries = (
        ("deployment", [
            "get", "machinedeployment.cluster.x-k8s.io", deployment_name,
            "--namespace", namespace, "-o", "json",
        ]),
        ("machines", [
            "get", "machines.cluster.x-k8s.io", "--namespace", namespace, "-o", "json",
        ]),
        ("kubeadmconfigs", [
            "get", "kubeadmconfigs.bootstrap.cluster.x-k8s.io",
            "--namespace", namespace, "-o", "json",
        ]),
        ("nodes", ["get", "nodes", "-o", "json"]),
    )
    documents = {}
    for name, arguments in queries:
        result = _kubectl(arguments, timeout=60, max_output_bytes=16 * 1024 * 1024)
        if not result["available"]:
            raise WorkerAttestationError(f"WORKER_ATTESTATION_OBSERVATION_FAILED:{name}")
        try:
            documents[name] = json.loads(result["stdout"])
        except ValueError as exc:
            raise WorkerAttestationError(
                f"WORKER_ATTESTATION_INVALID_JSON:{name}"
            ) from exc
    deployment_metadata = documents["deployment"].get("metadata", {})
    if (
        deployment_metadata.get("name") != deployment_name
        or deployment_metadata.get("namespace") != namespace
    ):
        raise WorkerAttestationError("WORKER_ATTESTATION_DEPLOYMENT_IDENTITY_MISMATCH")
    return verify_worker_readiness(
        documents["deployment"],
        documents["machines"],
        documents["kubeadmconfigs"],
        documents["nodes"],
        ntp_ips,
    )
    result["ironic_internal_ntp_ips"] = list(ntp_ips)


def _revoke_source_operator_secret(
    deployment_id: str,
    source_cluster_uid: str,
    lease_lost_event: Any = None,
) -> bool:
    namespace = os.environ.get("AGENT_LEASE_NAMESPACE", "ai-agent-system")
    secret_name = "target-agent-source-operator"
    observed = _kubectl([
        "get",
        "secret",
        secret_name,
        "--namespace",
        namespace,
        "-o",
        "json",
    ])
    if not observed.get("available"):
        error = observed.get("stderr", "").lower()
        if "notfound" in error or "not found" in error:
            return False
        raise HandoffError("EPH_SOURCE_OBSERVER_SECRET_OBSERVATION_FAILED")
    try:
        secret = json.loads(observed.get("stdout", ""))
    except (TypeError, ValueError) as exc:
        raise HandoffError("EPH_SOURCE_OBSERVER_SECRET_JSON_INVALID") from exc
    metadata = secret.get("metadata")
    if not isinstance(metadata, dict):
        raise HandoffError("EPH_SOURCE_OBSERVER_SECRET_METADATA_INVALID")
    labels = metadata.get("labels", {})
    annotations = metadata.get("annotations", {})
    if not isinstance(labels, dict) or not isinstance(annotations, dict):
        raise HandoffError("EPH_SOURCE_OBSERVER_SECRET_METADATA_INVALID")
    if (
        metadata.get("name") != secret_name
        or metadata.get("namespace") != namespace
        or labels.get("app.kubernetes.io/managed-by") != "ai-agent-stack"
        or labels.get("ai-agent-stack.io/eph-cleanup") != "true"
        or labels.get("ai-agent-stack.io/deployment-id") != deployment_id
        or annotations.get("ai-agent-stack.io/eph-cleanup") != "true"
        or annotations.get("ai-agent-stack.io/source-cluster-uid") != source_cluster_uid
    ):
        raise HandoffError("EPH_SOURCE_OBSERVER_SECRET_OWNERSHIP_MISMATCH")
    uid = metadata.get("uid")
    if not isinstance(uid, str) or not uid:
        raise HandoffError("EPH_SOURCE_OBSERVER_SECRET_UID_MISSING")
    if lease_lost_event is not None and lease_lost_event.is_set():
        raise HandoffError("EPH_CLEANUP_COMMAND_LEASE_LOST")
    deleted = _kubectl([
        "delete",
        "secret",
        secret_name,
        "--namespace",
        namespace,
        "--wait=true",
        "--timeout=120s",
        "--ignore-not-found=true",
        f"--preconditions=uid={uid}",
    ], timeout=150)
    if not deleted.get("available"):
        raise HandoffError("EPH_SOURCE_OBSERVER_SECRET_REVOCATION_FAILED", side_effects=True)
    if lease_lost_event is not None and lease_lost_event.is_set():
        raise HandoffError("EPH_CLEANUP_COMMAND_LEASE_LOST", side_effects=True)
    verification = _kubectl([
        "get",
        "secret",
        secret_name,
        "--namespace",
        namespace,
        "-o",
        "json",
    ])
    if verification.get("available"):
        try:
            current = json.loads(verification.get("stdout", ""))
        except (TypeError, ValueError) as exc:
            raise HandoffError(
                "EPH_SOURCE_OBSERVER_SECRET_VERIFY_INVALID",
                side_effects=True,
            ) from exc
        if current.get("metadata", {}).get("uid") == uid:
            raise HandoffError("EPH_SOURCE_OBSERVER_SECRET_STILL_PRESENT", side_effects=True)
    else:
        error = verification.get("stderr", "").lower()
        if "notfound" not in error and "not found" not in error:
            raise HandoffError("EPH_SOURCE_OBSERVER_SECRET_VERIFY_FAILED", side_effects=True)
    return True


POST_PIVOT_PHASES = frozenset(
    {
        HandoffPhase.CAPI_PIVOT_VERIFIED.value,
        HandoffPhase.BMH_REGISTRY_MIGRATED.value,
        HandoffPhase.EPH_CLEANUP_VERIFIED.value,
        HandoffPhase.WORKER_PROVISIONING.value,
        HandoffPhase.WORKERS_READY.value,
        HandoffPhase.NETWORK_READY.value,
        HandoffPhase.COMPLETED.value,
    }
)


def _require_post_pivot_checkpoint(command: dict[str, Any]) -> None:
    checkpoint = command.get("deployment_checkpoint")
    phase = checkpoint.get("phase") if isinstance(checkpoint, dict) else None
    if phase not in POST_PIVOT_PHASES:
        raise HandoffError("CLUSTER_LIFECYCLE_CAPI_PIVOT_CHECKPOINT_REQUIRED")


def _require_worker_provisioning_checkpoint(command: dict[str, Any]) -> None:
    checkpoint = command.get("deployment_checkpoint")
    if (
        not isinstance(checkpoint, dict)
        or checkpoint.get("phase") != HandoffPhase.EPH_CLEANUP_VERIFIED.value
    ):
        raise HandoffError("WORKER_PROVISIONING_EPH_CLEANUP_CHECKPOINT_REQUIRED")


def _execute_worker_provisioning(
    payload: dict[str, Any],
    deployment_context: dict[str, Any] | None,
    lease_lost_event: Any = None,
) -> dict[str, Any]:
    proof = (
        deployment_context.get("eph_pivot_attestation", {})
        if isinstance(deployment_context, dict)
        else {}
    )
    if (
        not isinstance(proof, dict)
        or proof.get("cleanup_scope_attested") is not True
        or proof.get("target_observer_secret_source_uid_attested") is not True
        or not isinstance(proof.get("source_cleanup_resource_count"), int)
        or isinstance(proof.get("source_cleanup_resource_count"), bool)
        or proof.get("source_cleanup_resource_count") < 7
    ):
        raise HandoffError("WORKER_PROVISIONING_CLEANUP_SCOPE_ATTESTATION_REQUIRED")
    target_namespace = payload.get("target_namespace")
    target_cluster_name = payload.get("target_cluster_name")
    ownership = _observe_target_metal3_ownership(
        {
            **payload,
            "namespace": target_namespace,
            "cluster_name": target_cluster_name,
        },
        deployment_context,
    )
    if ownership.get("target_ironic_inventory_verified") is not True:
        raise HandoffError("WORKER_PROVISIONING_TARGET_IRONIC_INVENTORY_REQUIRED")
    if ownership.get("target_metal3_reconciliation_healthy") is not True:
        raise HandoffError("WORKER_PROVISIONING_TARGET_METAL3_RECONCILIATION_REQUIRED")
    ntp_ips = _require_configured_ironic_ntp_ips(
        payload.get("ironic_internal_ntp_ips")
        or payload.get("ironic_internal_ntp_ip")
    )
    ntp_probe = probe_ironic_internal_ntp_endpoint(ntp_ips[0])
    agent_readiness = _observe_target_agent_readiness()
    if agent_readiness.get("target_agent_leader_elected") is not True:
        raise HandoffError("WORKER_PROVISIONING_TARGET_AGENT_LEADER_REQUIRED")
    provisioning = execute_worker_provisioning(
        payload,
        deployment_context,
        _kubectl,
        lease_lost_event,
    )
    return {
        **provisioning,
        "ironic_internal_ntp_ip": ntp_ips[0],
        "ironic_internal_ntp_ips": list(ntp_ips),
        "ironic_internal_ntp_service_reachable": True,
        "ironic_internal_ntp_probe": ntp_probe,
        "target_agent_leader_elected": agent_readiness["target_agent_leader_elected"],
        "target_metal3_ownership_verified": True,
        "target_metal3_reconciliation_healthy": True,
        "target_ironic_inventory_verified": True,
        "target_bmh_identity_count": len(ownership.get("target_bmh_identities", [])),
    }


def _require_eph_cleanup_checkpoint(command: dict[str, Any]) -> None:
    checkpoint = command.get("deployment_checkpoint")
    if (
        not isinstance(checkpoint, dict)
        or checkpoint.get("phase") != HandoffPhase.BMH_REGISTRY_MIGRATED.value
    ):
        raise HandoffError("EPH_CLEANUP_BMH_HANDOFF_CHECKPOINT_REQUIRED")


def _execute_attested_eph_cleanup(
    payload: dict[str, Any],
    deployment_context: dict[str, Any] | None,
    lease_lost_event: Any = None,
) -> dict[str, Any]:
    proof = (
        deployment_context.get("eph_pivot_attestation", {})
        if isinstance(deployment_context, dict)
        else {}
    )
    if (
        not isinstance(proof, dict)
        or proof.get("cleanup_scope_attested") is not True
        or proof.get("target_observer_secret_source_uid_attested") is not True
        or not isinstance(proof.get("source_cleanup_resource_count"), int)
        or isinstance(proof.get("source_cleanup_resource_count"), bool)
        or proof.get("source_cleanup_resource_count") < 7
    ):
        raise HandoffError("EPH_CLEANUP_SCOPE_ATTESTATION_REQUIRED")
    target_payload = {
        **payload,
        "namespace": payload.get("target_namespace"),
        "cluster_name": payload.get("target_cluster_name"),
    }
    cleanup_payload = {
        **payload,
        "namespace": payload.get("eph_namespace", "ai-agent-system"),
        "confirm_source_cluster_uid": proof.get("source_cluster_uid"),
        "confirm_target_cluster_uid": proof.get("target_cluster_uid"),
    }
    ownership = _observe_target_metal3_ownership(target_payload, deployment_context)
    cleanup = execute_eph_cleanup(
        cleanup_payload,
        deployment_context,
        _kubectl,
        lease_lost_event,
    )
    try:
        observer_secret_deleted = _revoke_source_operator_secret(
            payload.get("deployment_id", ""),
            proof.get("source_cluster_uid", ""),
            lease_lost_event,
        )
    except HandoffError as exc:
        exc.side_effects = bool(cleanup.get("side_effects", False)) or exc.side_effects
        raise
    source_credentials_revoked = cleanup.get("eph_credentials_revoked") is True
    return {
        **cleanup,
        "eph_credentials_revoked": source_credentials_revoked,
        "source_observer_secret_revoked": True,
        "revoked_credential_count": cleanup.get("revoked_credential_count", 0)
        + int(observer_secret_deleted),
        "side_effects": cleanup.get("side_effects", False) or observer_secret_deleted,
        "target_metal3_ownership_verified": True,
        "target_ironic_inventory_verified": ownership.get(
            "target_ironic_inventory_verified"
        ) is True,
        "target_bmh_identity_count": len(ownership.get("target_bmh_identities", [])),
    }


def _command_payload(command: dict[str, Any]) -> dict[str, Any]:
    raw_payload = command.get("payload", {})
    if not isinstance(raw_payload, dict):
        raise HandoffError("AGENT_COMMAND_PAYLOAD_INVALID")
    payload = dict(raw_payload)
    deployment_id = command.get("deployment_id") or payload.get("deployment_id")
    if not isinstance(deployment_id, str) or not deployment_id:
        raise HandoffError("AGENT_COMMAND_DEPLOYMENT_ID_REQUIRED")
    if payload.get("deployment_id") not in (None, deployment_id):
        raise HandoffError("AGENT_COMMAND_DEPLOYMENT_ID_MISMATCH")
    payload["deployment_id"] = deployment_id
    return payload

def execute(
    command: dict[str, Any],
    lease_lost_event: Any = None,
) -> dict[str, Any]:
    action = command.get("action")
    if action in READONLY_ACTIONS:
        # Diagnostics are pure observations. Both Agents answer them from the
        # same contract module so the terminal cannot drift between roles.
        return execute_readonly(
            action,
            command.get("payload", {}),
            lambda argv, timeout=20, stdin=None: _run_read_only(
                argv, timeout=timeout, stdin=stdin
            ),
        )
    if action == "host.network.observe":
        try:
            observation = collect_local_host_networks(
                lambda argv: _run_read_only(argv, timeout=20)
            )
        except HostNetworkObserveError as exc:
            return {
                "status": "failed",
                "error_code": exc.code,
                "output": {},
                "side_effects": False,
            }
        return {
            "status": "succeeded",
            "error_code": None,
            "output": observation,
            "side_effects": False,
        }
    if action == "target.os.user_data.render":
        try:
            rendered = render_user_data(command.get("payload") or {})
        except OsUserDataError as exc:
            return {
                "status": "blocked",
                "error_code": exc.code,
                "output": {},
                "side_effects": False,
            }
        return {
            "status": "succeeded",
            "error_code": None,
            "output": rendered,
            "side_effects": False,
        }
    if action == "target.cluster.observe":
        result = _kubectl(["get", "nodes", "-o", "json"])
        return {
            "status": "succeeded" if result["available"] else "failed",
            "error_code": None if result["available"] else "TARGET_CLUSTER_OBSERVE_FAILED",
            "output": result,
            "side_effects": False,
        }
    if action == "target.capi.observe":
        result = _kubectl([
            "get",
            "clusters,machines,machinedeployments,kubeadmcontrolplanes",
            "-A",
            "-o",
            "json",
        ])
        return {
            "status": "succeeded" if result["available"] else "failed",
            "error_code": None if result["available"] else "TARGET_CAPI_OBSERVE_FAILED",
            "output": result,
            "side_effects": False,
        }
    if action in ("target.capi.pivot.dry_run", "target.capi.pivot"):
        return execute_capi_pivot(command, lease_lost_event)
    if action == "target.kubevirt.observe":
        result = _kubectl(
            ["get", "virtualmachineinstances.virtualmachine.kubevirt.io", "-A", "-o", "json"],
            timeout=30,
            max_output_bytes=8 * 1024 * 1024,
        )
        if not result["available"]:
            return {
                "status": "failed",
                "error_code": "TARGET_KUBEVIRT_OBSERVE_FAILED",
                "output": {
                    "available": False,
                    "error": result.get("error") or result.get("stderr"),
                },
                "side_effects": False,
            }
        try:
            document = json.loads(result["stdout"] or "{}")
        except ValueError:
            return {
                "status": "failed",
                "error_code": "TARGET_KUBEVIRT_INVENTORY_INVALID",
                "output": {"available": True},
                "side_effects": False,
            }
        items = []
        for entry in document.get("items", []) if isinstance(document, dict) else []:
            metadata = entry.get("metadata", {}) if isinstance(entry, dict) else {}
            status = entry.get("status", {}) if isinstance(entry, dict) else {}
            spec = entry.get("spec", {}) if isinstance(entry, dict) else {}
            items.append(
                {
                    "name": metadata.get("name", ""),
                    "namespace": metadata.get("namespace", ""),
                    "phase": status.get("phase", ""),
                    "node": status.get("nodeName", ""),
                    "memory": (
                        spec.get("domain", {})
                        .get("resources", {})
                        .get("requests", {})
                        .get("memory", "")
                    ),
                    "created_at": metadata.get("creationTimestamp"),
                }
            )
        return {
            "status": "succeeded",
            "error_code": None,
            "output": {
                "available": True,
                "count": len(items),
                "namespaces": sorted({item["namespace"] for item in items if item["namespace"]}),
                "items": items,
            },
            "side_effects": False,
        }
    if action == "target.os_image.build":
        payload = command.get("payload") or {}
        try:
            output = execute_os_image_build("target", payload)
        except OsImageBuildError as exc:
            return {
                "status": "blocked",
                "error_code": exc.code,
                "output": {"available": False, "error": exc.code},
                "side_effects": exc.side_effects,
            }
        return {
            "status": "succeeded",
            "error_code": None,
            "output": output,
            "side_effects": True,
        }
    if action == "target.pod_image.build":
        payload = command.get("payload") or {}
        try:
            output = execute_pod_image_build(payload)
        except PodImageBuildError as exc:
            return {
                "status": "blocked",
                "error_code": exc.code,
                "output": {"available": False, "error": exc.code},
                "side_effects": exc.side_effects,
            }
        return {
            "status": "succeeded",
            "error_code": None,
            "output": output,
            "side_effects": True,
        }
    if action == "target.kubevirt.deploy":
        payload = command.get("payload") or {}
        try:
            evidence = execute_kubevirt_operator(
                payload.get("kubevirt", payload),
                runner=_kubectl,
                lease_lost_event=lease_lost_event,
            )
        except KubeVirtOperatorError as exc:
            return {
                "status": "blocked",
                "error_code": exc.code,
                "output": {},
                "side_effects": exc.side_effects,
            }
        except (TypeError, AttributeError) as exc:
            return {
                "status": "blocked",
                "error_code": "TARGET_KUBEVIRT_DEPLOY_INVALID",
                "output": {"error": str(exc)},
                "side_effects": False,
            }
        return {
            "status": "succeeded",
            "error_code": None,
            "output": evidence,
            "side_effects": evidence.get("side_effects", False),
        }
    if action in (
        "target.kubevirt.create",
        "target.kubevirt.start",
        "target.kubevirt.stop",
        "target.kubevirt.migrate",
        "target.kubevirt.delete",
        "target.kubeovn.observe",
        "target.workload.observe",
    ):
        payload = command.get("payload") or {}
        try:
            if action == "target.kubevirt.create":
                output = create_vm(payload)
                error_code = "TARGET_KUBEVIRT_CREATE_FAILED"
            elif action == "target.kubevirt.start":
                output = set_vm_power(payload, True)
                error_code = "TARGET_KUBEVIRT_START_FAILED"
            elif action == "target.kubevirt.stop":
                output = set_vm_power(payload, False)
                error_code = "TARGET_KUBEVIRT_STOP_FAILED"
            elif action == "target.kubevirt.migrate":
                output = migrate_vm(payload)
                error_code = "TARGET_KUBEVIRT_MIGRATE_FAILED"
            elif action == "target.kubevirt.delete":
                output = delete_vm(payload)
                error_code = "TARGET_KUBEVIRT_DELETE_FAILED"
            elif action == "target.kubeovn.observe":
                output = observe_kube_ovn()
                error_code = "TARGET_KUBEOVN_OBSERVE_FAILED"
            else:
                output = observe_workload_pools(payload)
                error_code = "TARGET_WORKLOAD_OBSERVE_FAILED"
        except (KubeVirtOperationError, TypeError, AttributeError) as exc:
            return {
                "status": "blocked",
                "error_code": str(exc) or "TARGET_KUBEVIRT_REQUEST_INVALID",
                "output": {"available": False, "error": str(exc)},
                "side_effects": False,
            }
        return {
            "status": "succeeded" if output["available"] else "failed",
            "error_code": None if output["available"] else error_code,
            "output": output,
            "side_effects": action
            in (
                "target.kubevirt.create",
                "target.kubevirt.start",
                "target.kubevirt.stop",
                "target.kubevirt.migrate",
                "target.kubevirt.delete",
            ),
        }
    if action == "target.kubeovn.deploy":
        payload = command.get("payload") or {}
        try:
            evidence = execute_kubeovn_operator(
                payload.get("kube_ovn", payload.get("kubeovn", payload)),
                runner=_kubectl,
                lease_lost_event=lease_lost_event,
            )
        except KubeOvnOperatorError as exc:
            return {
                "status": "blocked",
                "error_code": exc.code,
                "output": {},
                "side_effects": exc.side_effects,
            }
        except (TypeError, AttributeError) as exc:
            return {
                "status": "blocked",
                "error_code": "TARGET_KUBEOVN_DEPLOY_INVALID",
                "output": {"error": str(exc)},
                "side_effects": False,
            }
        return {
            "status": "succeeded",
            "error_code": None,
            "output": evidence,
            "side_effects": evidence.get("side_effects", False),
        }
    if action in (
        "target.kubeovn.create_vpc",
        "target.kubeovn.delete_vpc",
        "target.kubeovn.create_subnet",
        "target.kubeovn.create_attachment",
        "target.kubeovn.delete_attachment",
    ):
        payload = command.get("payload") or {}
        try:
            if action == "target.kubeovn.create_vpc":
                output = create_vpc(payload)
                error_code = "TARGET_KUBEOVN_CREATE_VPC_FAILED"
            elif action == "target.kubeovn.delete_vpc":
                output = delete_vpc(payload)
                error_code = "TARGET_KUBEOVN_DELETE_VPC_FAILED"
            elif action == "target.kubeovn.create_attachment":
                output = create_attachment(payload)
                error_code = "TARGET_KUBEOVN_CREATE_ATTACHMENT_FAILED"
            elif action == "target.kubeovn.delete_attachment":
                output = delete_attachment(payload)
                error_code = "TARGET_KUBEOVN_DELETE_ATTACHMENT_FAILED"
            else:
                output = create_subnet(payload)
                error_code = "TARGET_KUBEOVN_CREATE_SUBNET_FAILED"
        except (KubeOvnOperationError, TypeError, AttributeError) as exc:
            return {
                "status": "blocked",
                "error_code": str(exc) or "TARGET_KUBEOVN_REQUEST_INVALID",
                "output": {"available": False, "error": str(exc)},
                "side_effects": False,
            }
        return {
            "status": "succeeded" if output["available"] else "failed",
            "error_code": None if output["available"] else error_code,
            "output": output,
            "side_effects": True,
        }
    if action == "target.metal3.verify_ownership":
        try:
            evidence = _observe_target_metal3_ownership(
                command.get("payload", {}),
                command.get("deployment_context"),
            )
            return {
                "status": "succeeded",
                "error_code": None,
                "output": evidence,
                "side_effects": False,
            }
        except (Metal3OwnershipError, TypeError, AttributeError) as exc:
            return {
                "status": "blocked",
                "error_code": str(exc) or "TARGET_METAL3_OWNERSHIP_NOT_VERIFIED",
                "output": {},
                "side_effects": False,
            }
    if action == "target.metal3.observe":
        result = _kubectl([
            "get",
            "baremetalhosts,metal3machines,metal3clusters",
            "-A",
            "-o",
            "json",
        ])
        return {
            "status": "succeeded" if result["available"] else "failed",
            "error_code": None if result["available"] else "TARGET_METAL3_OBSERVE_FAILED",
            "output": result,
            "side_effects": False,
        }
    if action == "target.control_stack.apply":
        payload = command.get("payload") or {}
        try:
            evidence = install_control_stack(
                payload,
                lease_lost_event=lease_lost_event,
            )
        except ControlStackInstallError as exc:
            return {
                "status": "blocked",
                "error_code": exc.code,
                "output": {},
                "side_effects": exc.side_effects,
            }
        except (TypeError, AttributeError, OSError) as exc:
            return {
                "status": "blocked",
                "error_code": str(exc) or "CONTROL_STACK_APPLY_FAILED",
                "output": {},
                "side_effects": False,
            }
        return {
            "status": "succeeded" if evidence["available"] else "blocked",
            "error_code": None if evidence["available"] else "CONTROL_STACK_COMPONENT_FAILED",
            "output": evidence,
            "side_effects": evidence.get("side_effects", False),
        }
    if action == "target.cluster.pools.observe":
        try:
            evidence = observe_cluster_pools(
                command.get("payload") or {},
                _kubectl,
                lease_lost_event,
            )
        except ClusterLifecycleError as exc:
            return {
                "status": "blocked",
                "error_code": exc.code,
                "output": {},
                "side_effects": False,
            }
        return {
            "status": "succeeded",
            "error_code": None,
            "output": evidence,
            "side_effects": False,
        }
    if action == "target.cluster.recycle":
        try:
            _require_post_pivot_checkpoint(command)
            evidence = recycle_cluster(
                command.get("payload") or {},
                _kubectl,
                lease_lost_event,
            )
        except ClusterLifecycleError as exc:
            return {
                "status": "blocked",
                "error_code": exc.code,
                "output": {},
                "side_effects": exc.side_effects,
            }
        return {
            "status": "succeeded",
            "error_code": None,
            "output": evidence,
            "side_effects": evidence["side_effects"],
        }
    if action == "target.cluster.scale_pools":
        try:
            _require_post_pivot_checkpoint(command)
            evidence = scale_cluster_pools(
                command.get("payload") or {},
                _kubectl,
                lease_lost_event,
            )
        except ClusterLifecycleError as exc:
            return {
                "status": "blocked",
                "error_code": exc.code,
                "output": {},
                "side_effects": exc.side_effects,
            }
        return {
            "status": "succeeded",
            "error_code": None,
            "output": evidence,
            "side_effects": evidence["side_effects"],
        }
    if action in {
        "target.network.fabric.plan",
        "target.network.fabric.apply",
    }:
        payload = command.get("payload", {})
        if not isinstance(payload, dict):
            payload = {}
        try:
            if action.endswith(".apply"):
                verify_write_permissions(
                    "target.network.fabric.apply",
                    runner=_kubectl,
                    namespace=command.get("namespace") if isinstance(command, dict) else None,
                    lease_lost_event=lease_lost_event,
                )
            evidence = execute_network_fabric(
                payload.get("network_fabric"),
                runner=_kubectl,
                lease_lost_event=None,
                mode="plan" if action.endswith(".plan") else "execute",
                change_approval_id=str(payload.get("change_approval_id") or ""),
                deployment_id=str(payload.get("deployment_id") or ""),
            )
        except NetworkFabricInstallError as exc:
            return {
                "status": "blocked",
                "error_code": str(exc) or "NETWORK_FABRIC_OPERATION_FAILED",
                "output": {},
                "side_effects": getattr(exc, "side_effects", False),
            }
        return {
            "status": "succeeded",
            "error_code": None,
            "output": evidence,
            "side_effects": evidence["side_effects"],
        }
    if action in {
        "target.network.fabric.switch.apply",
        "target.network.fabric.switch.status",
    }:
        payload = command.get("payload", {})
        if not isinstance(payload, dict):
            payload = {}
        deployment_id = str(payload.get("deployment_id") or "").strip()
        if not deployment_id:
            return {
                "status": "blocked",
                "error_code": "NETWORK_FABRIC_DEPLOYMENT_ID_REQUIRED",
                "output": {},
                "side_effects": False,
            }
        apply_mode = action.endswith(".apply")
        try:
            if apply_mode:
                verify_write_permissions(
                    "target.network.fabric.switch.apply",
                    runner=_kubectl,
                    namespace=command.get("namespace") if isinstance(command, dict) else None,
                    lease_lost_event=lease_lost_event,
                )
            fabric_value = payload.get("network_fabric")
            fabric_spec = fabric_value.get("spec", {}) if isinstance(fabric_value, dict) else {}
            switch_spec = fabric_spec.get("switch_bgp", {}) if isinstance(fabric_spec, dict) else {}
            executor = (\n                apply_switch_bgp_fleet\n                if isinstance(switch_spec, dict) and switch_spec.get("devices")\n                else apply_switch_bgp\n            )
            evidence = executor(
                fabric_value,
                mode="apply" if apply_mode else "status",
                deployment_id=deployment_id,
                change_approval_id=str(payload.get("change_approval_id") or ""),
            )
        except SwitchFabricError as exc:
            return {
                "status": "blocked",
                "error_code": str(exc) or "NETWORK_FABRIC_SWITCH_OPERATION_FAILED",
                "output": getattr(exc, "evidence", {}),
                "side_effects": getattr(exc, "side_effects", False),
            }
        return {
            "status": "succeeded",
            "error_code": None,
            "output": evidence,
            "side_effects": evidence["side_effects"],
        }
    if action == "target.network.fabric.status":
        payload = command.get("payload", {})
        if not isinstance(payload, dict):
            payload = {}
        deployment_id = str(payload.get("deployment_id") or "").strip()
        if not deployment_id:
            return {
                "status": "blocked",
                "error_code": "NETWORK_FABRIC_DEPLOYMENT_ID_REQUIRED",
                "output": {},
                "side_effects": False,
            }
        try:
            evidence = execute_network_fabric(
                payload.get("network_fabric"),
                runner=_kubectl,
                lease_lost_event=None,
                mode="status",
                deployment_id=deployment_id,
            )
        except NetworkFabricInstallError as exc:
            return {
                "status": "blocked",
                "error_code": str(exc) or "NETWORK_FABRIC_OPERATION_FAILED",
                "output": {},
                "side_effects": False,
            }
        return {
            "status": "succeeded",
            "error_code": None,
            "output": evidence,
            "side_effects": False,
        }
    if action == "target.network.apply":
        checkpoint = command.get("deployment_checkpoint", {})
        current_phase = checkpoint.get("phase") if isinstance(checkpoint, dict) else None
        if current_phase not in {
            "capi_pivot_verified",
            "bmh_registry_migrated",
            "eph_cleanup_verified",
            "workers_ready",
            "network_ready",
        }:
            return {
                "status": "blocked",
                "error_code": "NETWORK_STACK_CHECKPOINT_REQUIRED",
                "output": {},
                "side_effects": False,
            }
        try:
            payload = _command_payload(command)
            namespace = payload.get("target_namespace") or payload.get("namespace")
            if (
                not isinstance(namespace, str)
                or not re.fullmatch(r"[a-z0-9]([-a-z0-9]*[a-z0-9])?", namespace)
            ):
                raise NetworkStackAdapterError("NETWORK_STACK_NAMESPACE_INVALID")
            spec = payload.get("spec", payload)
            manifests = payload.get("manifests")
            plan = plan_network_stack(spec)
            verify_write_permissions(
                "target.network.apply",
                runner=_kubectl,
                namespace=namespace,
                lease_lost_event=lease_lost_event,
            )
            applied = apply_network_stack(
                plan,
                namespace,
                _kubectl,
                lease_lost_event,
                manifests,
            )
            readiness = wait_for_network_stack_ready(
                plan,
                namespace,
                _kubectl,
                lease_lost_event,
            )
            previous_evidence: dict[str, Any] = {}
            if current_phase == "workers_ready":
                previous_evidence = _validated_checkpoint_evidence(
                    checkpoint,
                    HandoffPhase.WORKERS_READY.value,
                )
            elif current_phase == "network_ready":
                previous_evidence = _validated_checkpoint_evidence(
                    checkpoint,
                    HandoffPhase.NETWORK_READY.value,
                )
            worker_network_contract = payload.get("worker_network_contract")
            if not isinstance(worker_network_contract, dict):
                worker_network_contract = previous_evidence.get(
                    "worker_network_contract"
                )
            if not isinstance(worker_network_contract, dict):
                command_evidence = payload.get("evidence")
                if isinstance(command_evidence, dict):
                    worker_network_contract = command_evidence.get(
                        "worker_network_contract"
                    )
            storage_evidence = execute_storage_addon(
                payload.get("storage_addon"),
                worker_network_contract=worker_network_contract,
                runner=_kubectl,
                lease_lost_event=lease_lost_event,
            )
            sriov_evidence = execute_sriov_operator(
                payload.get("sriov_node_policy_manifests"),
                runner=_kubectl,
                lease_lost_event=lease_lost_event,
            )
            # Kube-OVN and KubeVirt are part of the Metal3 target stack,
            # deployed with the same server-side apply and readiness gates as
            # SR-IOV. A caller opts out with {"kube_ovn": {"enabled": false}}
            # or {"kubevirt": {"enabled": false}}.
            kubeovn_config = payload.get("kube_ovn")
            if kubeovn_config is None and isinstance(spec, dict):
                kubeovn_config = spec.get("kube_ovn", spec.get("kubeovn"))
            if kubeovn_config is None:
                kubeovn_config = True
            kubeovn_evidence = execute_kubeovn_operator(
                kubeovn_config,
                runner=_kubectl,
                lease_lost_event=lease_lost_event,
            )
            kubevirt_config = payload.get("kubevirt")
            if kubevirt_config is None and isinstance(spec, dict):
                kubevirt_config = spec.get("kubevirt")
            if kubevirt_config is None:
                kubevirt_config = True
            kubevirt_evidence = execute_kubevirt_operator(
                kubevirt_config,
                runner=_kubectl,
                lease_lost_event=lease_lost_event,
            )
            network_fabric_config = payload.get("network_fabric")
            if network_fabric_config is None and isinstance(spec, dict):
                network_fabric_config = spec.get("network_fabric")
            network_fabric_evidence = execute_network_fabric(
                network_fabric_config,
                runner=_kubectl,
                lease_lost_event=lease_lost_event,
            )
            evidence = {
                **previous_evidence,
                **applied,
                "readiness": readiness,
                **storage_evidence,
                **sriov_evidence,
                **kubeovn_evidence,
                **kubevirt_evidence,
                **network_fabric_evidence,
            }
        except (
            NetworkStackAdapterError,
            NetworkStackError,
            StorageAddonInstallError,
            NetworkFabricInstallError,
            SriovOperatorError,
            KubeOvnOperatorError,
            KubeVirtOperatorError,
            WritePermissionError,
            TypeError,
            AttributeError,
        ) as exc:
            return {
                "status": "blocked",
                "error_code": str(exc) or "NETWORK_STACK_APPLY_FAILED",
                "output": {},
                "side_effects": getattr(exc, "side_effects", False),
            }
        return {
            "status": "succeeded",
            "error_code": None,
            "output": evidence,
            "side_effects": applied.get("side_effects", False)
            or storage_evidence.get("side_effects", False)
            or sriov_evidence.get("side_effects", False)
            or kubeovn_evidence.get("side_effects", False)
            or kubevirt_evidence.get("side_effects", False)
            or network_fabric_evidence.get("side_effects", False),
        }
    if action in MEMORY_ACTIONS:
        payload = command.get("payload", {})
        response = handle_agent_memory(
            "target", action, payload if isinstance(payload, dict) else {}
        )
        if response is not None:
            return response
    if action == "target.node_files.preflight":
        try:
            return preflight_node_files(command.get("payload", {}))
        except NodeFilesError as exc:
            return {
                "status": "blocked",
                "error_code": exc.code,
                "output": {"detail": exc.detail},
                "side_effects": False,
            }
    if action == "target.node_files.inspect":
        try:
            return inspect_node_files(command.get("payload", {}))
        except NodeFilesError as exc:
            return {
                "status": "blocked",
                "error_code": exc.code,
                "output": {"detail": exc.detail},
                "side_effects": False,
            }
    if action == "target.node_files.execute":
        try:
            outcome = execute_node_files(command.get("payload", {}))
        except NodeFilesError as exc:
            return {
                "status": "blocked",
                "error_code": exc.code,
                "output": {"detail": exc.detail},
                "side_effects": False,
            }
        return outcome
    if action == "target.metal3.user_data.verify":
        try:
            evidence = verify_user_data(
                _command_payload(command),
                _kubectl,
                lease_lost_event,
            )
            return {
                "status": "succeeded",
                "error_code": None,
                "output": evidence,
                "side_effects": False,
            }
        except (UserDataBindingError, TypeError, AttributeError) as exc:
            return {
                "status": "blocked",
                "error_code": str(exc) or "USER_DATA_VERIFICATION_FAILED",
                "output": {},
                "side_effects": False,
            }
    if action == "target.metal3.user_data.bind":
        try:
            payload = _command_payload(command)
            namespace = payload.get("namespace") or payload.get("target_namespace")
            verify_write_permissions(
                "target.metal3.user_data.bind",
                runner=_kubectl,
                namespace=namespace,
                lease_lost_event=lease_lost_event,
            )
            evidence = bind_user_data(payload, _kubectl, lease_lost_event)
            return {
                "status": "succeeded",
                "error_code": None,
                "output": evidence,
                "side_effects": evidence["side_effects"],
            }
        except (UserDataBindingError, WritePermissionError, TypeError, AttributeError) as exc:
            return {
                "status": "blocked",
                "error_code": str(exc) or "USER_DATA_BINDING_FAILED",
                "output": {},
                "side_effects": getattr(exc, "side_effects", False),
            }
    if action == "target.metal3.user_data.unbind":
        try:
            payload = _command_payload(command)
            namespace = payload.get("namespace") or payload.get("target_namespace")
            verify_write_permissions(
                "target.metal3.user_data.bind",
                runner=_kubectl,
                namespace=namespace,
                lease_lost_event=lease_lost_event,
            )
            evidence = unbind_user_data(payload, _kubectl, lease_lost_event)
            return {
                "status": "succeeded",
                "error_code": None,
                "output": evidence,
                "side_effects": evidence["side_effects"],
            }
        except (UserDataBindingError, WritePermissionError, TypeError, AttributeError) as exc:
            return {
                "status": "blocked",
                "error_code": str(exc) or "USER_DATA_UNBIND_FAILED",
                "output": {},
                "side_effects": getattr(exc, "side_effects", False),
            }
    if action == "target.worker.provision":
        try:
            _require_worker_provisioning_checkpoint(command)
            payload = _command_payload(command)
            verify_write_permissions(
                "target.worker.provision",
                runner=_kubectl,
                namespace=payload.get("target_namespace"),
                lease_lost_event=lease_lost_event,
            )
            if payload.get("node_user_data") is not None:
                verify_write_permissions(
                    "target.metal3.user_data.bind",
                    runner=_kubectl,
                    namespace=payload.get("target_namespace"),
                    lease_lost_event=lease_lost_event,
                )
            evidence = _execute_worker_provisioning(
                payload,
                command.get("deployment_context"),
                lease_lost_event,
            )
            return {
                "status": "succeeded",
                "error_code": None,
                "output": evidence,
                "side_effects": evidence.get("side_effects", False),
            }
        except (
            WorkerProvisioningError,
            HandoffError,
            Metal3OwnershipError,
            NtpPolicyError,
            WritePermissionError,
            TypeError,
            AttributeError,
        ) as exc:
            return {
                "status": "blocked",
                "error_code": str(exc) or "WORKER_PROVISIONING_FAILED",
                "output": {},
                "side_effects": getattr(exc, "side_effects", False),
            }
    if action == "target.eph.cleanup":
        try:
            _require_eph_cleanup_checkpoint(command)
            evidence = _execute_attested_eph_cleanup(
                _command_payload(command),
                command.get("deployment_context"),
                lease_lost_event,
            )
            return {
                "status": "succeeded",
                "error_code": None,
                "output": evidence,
                "side_effects": evidence.get("side_effects", False),
            }
        except (
            EphCleanupError,
            HandoffError,
            Metal3OwnershipError,
            TypeError,
            AttributeError,
        ) as exc:
            return {
                "status": "blocked",
                "error_code": str(exc) or "EPH_CLEANUP_FAILED",
                "output": {},
                "side_effects": getattr(exc, "side_effects", False),
            }
    if action == "target.handoff.evaluate":
        checkpoint = command.get("deployment_checkpoint")
        try:
            payload = _command_payload(command)
            if not isinstance(checkpoint, dict):
                raise HandoffError("HANDOFF_CHECKPOINT_MISSING")
            current_phase = checkpoint.get("phase")
            next_phase = str(payload.get("next_phase", ""))
            evidence = payload.get("evidence", {})
            if next_phase == HandoffPhase.TARGET_CONTROL_PLANE_READY.value:
                ntp_attestation = _observe_control_plane_ntp_bootstrap(payload)
                cluster_name = payload.get("cluster_name")
                ready_master_count = _observe_ready_master_count(cluster_name)
                evidence = {
                    **evidence,
                    **ntp_attestation,
                    "ready_master_count": ready_master_count,
                    "target_control_plane_ready": ready_master_count >= 3,
                }
                configured_ntp_ip = _require_configured_ironic_internal_ntp_ip(
                    evidence.get("ironic_internal_ntp_ip")
                )
                ntp_probe = probe_ironic_internal_ntp_endpoint(configured_ntp_ip)
                evidence = {
                    **evidence,
                    "ironic_internal_ntp_service_reachable": True,
                    "ironic_internal_ntp_probe": ntp_probe,
                }
            if next_phase == HandoffPhase.TARGET_AGENT_READY.value:
                evidence = {
                    **evidence,
                    **_observe_target_agent_readiness(),
                }
            if next_phase == HandoffPhase.WORKER_PROVISIONING.value:
                if current_phase != HandoffPhase.EPH_CLEANUP_VERIFIED.value:
                    raise HandoffError("WORKER_PROVISIONING_EPH_CLEANUP_CHECKPOINT_REQUIRED")
                provisioning_evidence = _execute_worker_provisioning(
                    payload,
                    command.get("deployment_context"),
                    lease_lost_event,
                )
                evidence = {**evidence, **provisioning_evidence}
            if next_phase == HandoffPhase.WORKERS_READY.value:
                previous_evidence = _validated_checkpoint_evidence(
                    checkpoint,
                    HandoffPhase.WORKER_PROVISIONING.value,
                )
                if not isinstance(previous_evidence.get("worker_network_contract"), dict):
                    raise HandoffError("HANDOFF_WORKER_NETWORK_CONTRACT_CHECKPOINT_MISSING")
                configured_ntp_ips = _require_configured_ironic_ntp_ips(
                    previous_evidence.get("ironic_internal_ntp_ips")
                    or previous_evidence.get("ironic_internal_ntp_ip")
                )
                readiness_payload = {
                    **payload,
                    "namespace": previous_evidence.get("machine_deployment_namespace"),
                    "machine_deployment_name": previous_evidence.get("machine_deployment"),
                }
                observed_workers = _observe_worker_readiness(readiness_payload)
                if tuple(observed_workers.get("ironic_internal_ntp_ips", [])) != configured_ntp_ips:
                    raise HandoffError("HANDOFF_WORKER_NTP_SOURCE_MISMATCH")
                evidence = {
                    **evidence,
                    **previous_evidence,
                    **observed_workers,
                    "ironic_internal_ntp_ip": configured_ntp_ips[0],
                    "ironic_internal_ntp_ips": list(configured_ntp_ips),
                }
            if next_phase == HandoffPhase.EPH_CLEANUP_VERIFIED.value:
                if current_phase != HandoffPhase.BMH_REGISTRY_MIGRATED.value:
                    raise HandoffError("EPH_CLEANUP_BMH_HANDOFF_CHECKPOINT_REQUIRED")
                cleanup_evidence = _execute_attested_eph_cleanup(
                    payload,
                    command.get("deployment_context"),
                    lease_lost_event,
                )
                evidence = {**evidence, **cleanup_evidence}
            if next_phase == HandoffPhase.COMPLETED.value:
                previous_evidence = _validated_checkpoint_evidence(
                    checkpoint,
                    HandoffPhase.NETWORK_READY.value,
                )
                cluster_name = previous_evidence.get("target_cluster_name")
                namespace = previous_evidence.get("machine_deployment_namespace")
                machine_deployment_name = previous_evidence.get("machine_deployment")
                if not isinstance(previous_evidence.get("worker_network_contract"), dict):
                    raise HandoffError("HANDOFF_WORKER_NETWORK_CONTRACT_CHECKPOINT_MISSING")
                postflight_payload = {
                    **payload,
                    "target_cluster_name": cluster_name,
                    "target_namespace": namespace,
                    "namespace": namespace,
                }
                ownership_evidence = _observe_target_metal3_ownership(
                    postflight_payload,
                    command.get("deployment_context"),
                )
                postflight_evidence = verify_target_postflight(
                    cluster_name=cluster_name,
                    namespace=namespace,
                    machine_deployment_name=machine_deployment_name,
                    deployment_id=previous_evidence.get("deployment_id"),
                    desired_worker_count=previous_evidence.get("desired_worker_count"),
                    ironic_internal_ntp_ip=_require_configured_ironic_ntp_ips(
                        previous_evidence.get("ironic_internal_ntp_ips")
                        or previous_evidence.get("ironic_internal_ntp_ip")
                    ),
                    worker_ntp_bootstrap_sources=previous_evidence.get(
                        "worker_ntp_bootstrap_sources"
                    ),
                    worker_network_contract=previous_evidence["worker_network_contract"],
                    ownership_evidence=ownership_evidence,
                    deployment_checkpoint_durable=True,
                    runner=_kubectl,
                )
                evidence = {
                    **previous_evidence,
                    **ownership_evidence,
                    **postflight_evidence,
                }
            if next_phase == HandoffPhase.CAPI_PIVOT_VERIFIED.value:
                observed_pivot = _observe_target_capi_pivot({
                    **payload,
                    "source_cluster_uid": evidence.get("source_cluster_uid"),
                })
                evidence = {**evidence, **observed_pivot}
            if next_phase == HandoffPhase.BMH_REGISTRY_MIGRATED.value:
                observed_ownership = _observe_target_metal3_ownership(
                    payload,
                    command.get("deployment_context"),
                )
                evidence = {**evidence, **observed_ownership}
            if current_phase == "not_started":
                raise HandoffError("HANDOFF_EPH_CHECKPOINT_REQUIRED")
            if current_phase == next_phase:
                validated = validate_phase_evidence(HandoffPhase(next_phase), evidence)
                state_digest = hashlib.sha256(
                    json.dumps(
                        validated,
                        sort_keys=True,
                        separators=(",", ":"),
                        ensure_ascii=False,
                    ).encode("utf-8")
                ).hexdigest()
                stored_state = checkpoint.get("state") or {}
                if stored_state.get("state_digest") != state_digest:
                    raise HandoffError(
                        "HANDOFF_PHASE_ALREADY_RECORDED_WITH_DIFFERENT_EVIDENCE"
                    )
                return {
                    "status": "succeeded",
                    "error_code": None,
                    "output": {
                        "accepted": True,
                        "from_phase": current_phase,
                        "to_phase": next_phase,
                        "evidence": validated,
                        "already_applied": True,
                    },
                    "side_effects": False,
                }
            if next_phase == "eph_single_node_ready":
                raise HandoffError("HANDOFF_EPH_PHASE_OWNED_BY_EPH_AGENT")
            transition = evaluate_transition(
                None if current_phase == "not_started" else current_phase,
                next_phase,
                evidence,
            )
            transition["already_applied"] = False
            return {
                "status": "succeeded",
                "error_code": None,
                "output": transition,
                "side_effects": False,
            }
        except (HandoffError, AttributeError, TypeError, ValueError) as exc:
            return {
                "status": "blocked",
                "error_code": str(exc) or "HANDOFF_EVIDENCE_REJECTED",
                "output": {},
                "side_effects": getattr(exc, "side_effects", False),
            }
    if action == "target.ntp.internal.probe":
        payload = command.get("payload", {})
        try:
            ntp_ip = _require_configured_ironic_internal_ntp_ip(
                payload.get("ironic_internal_ntp_ip")
            )
            probe = probe_ironic_internal_ntp_endpoint(
                ntp_ip,
                float(payload.get("timeout_seconds", 3.0)),
            )
            return {
                "status": "succeeded",
                "error_code": None,
                "output": probe,
                "side_effects": False,
            }
        except (NtpPolicyError, TypeError, ValueError, AttributeError) as exc:
            return {
                "status": "blocked",
                "error_code": str(exc),
                "output": {},
                "side_effects": False,
            }
    if action == "target.ntp.control_plane.verify_bootstrap":
        try:
            evidence = _observe_control_plane_ntp_bootstrap(command.get("payload", {}))
            return {
                "status": "succeeded",
                "error_code": None,
                "output": evidence,
                "side_effects": False,
            }
        except (NtpAttestationError, TypeError, AttributeError) as exc:
            return {
                "status": "blocked",
                "error_code": str(exc),
                "output": {},
                "side_effects": False,
            }
    if action == "target.ntp.control_plane.render":
        try:
            approved, worker_networks = _ntp_policy_from_environment()
            sources, networks = validate_control_plane_ntp_profile(
                approved,
                approved,
                worker_networks,
            )
            return {
                "status": "succeeded",
                "error_code": None,
                "output": {
                    "profile_rendered": True,
                    "chrony_config": render_control_plane_chrony_config(
                        sources,
                        networks,
                    ),
                    "pre_kubeadm_command": render_control_plane_chrony_pre_kubeadm_command(
                        sources,
                        networks,
                    ),
                    "approved_external_sources": list(sources),
                    "worker_networks": list(networks),
                    "worker_external_fallback_allowed": False,
                    "host_configuration_applied": False,
                },
                "side_effects": False,
            }
        except (NtpPolicyError, TypeError, ValueError, AttributeError) as exc:
            return {
                "status": "blocked",
                "error_code": str(exc),
                "output": {},
                "side_effects": False,
            }
    if action == "target.worker.ntp.validate":
        try:
            ntp_ips = _require_configured_ironic_ntp_ips(
                command.get("payload", {}).get("ironic_internal_ips")
                or command.get("payload", {}).get("ironic_internal_ip")
            )
            sources = validate_worker_ntp_sources(
                ntp_ips,
                command.get("payload", {}).get("ntp_sources", []),
            )
            return {
                "status": "succeeded",
                "error_code": None,
                "output": {
                    "validated_ntp_sources": list(sources),
                    "chrony_config": render_worker_chrony_config(sources),
                    "pre_kubeadm_command": render_worker_chrony_pre_kubeadm_command(
                        sources
                    ),
                    "external_ntp_fallback_allowed": False,
                },
                "side_effects": False,
            }
        except (NtpPolicyError, TypeError) as exc:
            return {
                "status": "blocked",
                "error_code": str(exc) or "WORKER_NTP_POLICY_REJECTED",
                "output": {},
                "side_effects": False,
            }
    if action == BACKUP_ACTION:
        try:
            backup_request = validate_etcd_backup(
                command.get("payload", {}),
                cluster_name=os.environ.get("TARGET_CLUSTER_NAME") or None,
            )
        except EtcdBackupError as exc:
            return {
                "status": "blocked",
                "error_code": exc.code,
                "output": {"detail": exc.detail},
                "side_effects": False,
            }
        if backup_request["execution_mode"] != "execute":
            from packages.agent_contracts.etcd_backup import (
                simulation_plan as backup_simulation_plan,
            )

            return {
                "status": "succeeded",
                "error_code": None,
                "output": backup_simulation_plan(backup_request),
                "side_effects": False,
            }
        executor = EtcdBackupExecutor(_run_read_only)
        try:
            backup_result = executor.run(
                backup_request, lease_lost_event=lease_lost_event
            )
        except Exception as exc:  # the executor names its own refusals
            code = getattr(exc, "code", "ETCD_BACKUP_EXECUTION_FAILED")
            detail = getattr(exc, "detail", str(exc))
            return {
                "status": "blocked",
                "error_code": code,
                "output": {"detail": detail},
                "side_effects": False,
            }
        if backup_result["failure_code"]:
            return {
                "status": "failed",
                "error_code": backup_result["failure_code"],
                "output": backup_result,
                "side_effects": True,
            }
        return {
            "status": "succeeded",
            "error_code": None,
            "output": backup_result,
            "side_effects": True,
        }
    if action == BACKUP_STATUS_ACTION:
        try:
            status_request = validate_etcd_backup(
                command.get("payload", {}),
                cluster_name=os.environ.get("TARGET_CLUSTER_NAME") or None,
            )
        except EtcdBackupError as exc:
            return {
                "status": "blocked",
                "error_code": exc.code,
                "output": {"detail": exc.detail},
                "side_effects": False,
            }
        executor = EtcdBackupExecutor(_run_read_only)
        try:
            report = executor.status(status_request)
        except Exception as exc:
            code = getattr(exc, "code", "ETCD_BACKUP_STATUS_FAILED")
            detail = getattr(exc, "detail", str(exc))
            return {
                "status": "blocked",
                "error_code": code,
                "output": {"detail": detail},
                "side_effects": False,
            }
        return {
            "status": "succeeded" if report["ok"] else "failed",
            "error_code": None if report["ok"] else "ETCD_BACKUP_STALE",
            "output": report,
            "side_effects": False,
        }
    if action == READINESS_ACTION:
        # Read-only: reports which upgrade variables are present and whether the
        # binaries exist. It never echoes a value and never touches the cluster.
        return {
            "status": "succeeded",
            "error_code": None,
            "output": readiness_report(),
            "side_effects": False,
        }
    if action == ROLLBACK_ACTION:
        try:
            rollback = validate_kubernetes_rollback(
                command.get("payload", {}),
                cluster_name=os.environ.get("TARGET_CLUSTER_NAME") or None,
            )
        except KubernetesRollbackError as exc:
            return {
                "status": "blocked",
                "error_code": exc.code,
                "output": {"detail": exc.detail},
                "side_effects": False,
            }
        if rollback["execution_mode"] == "execute":
            try:
                rollback_result = RollbackExecutor(_run_read_only).run(rollback)
            except RollbackExecutionError as exc:
                return {
                    "status": "blocked",
                    "error_code": exc.code,
                    "output": {"detail": exc.detail},
                    "side_effects": False,
                }
            if rollback_result["failure_code"]:
                return {
                    "status": "failed",
                    "error_code": rollback_result["failure_code"],
                    "output": rollback_result,
                    "side_effects": True,
                }
            return {
                "status": "succeeded",
                "error_code": None,
                "output": rollback_result,
                "side_effects": True,
            }
        return {
            "status": "succeeded",
            "error_code": None,
            "output": rollback_simulation_plan(rollback),
            "side_effects": False,
        }
    if action == RECOVERY_ACTION:
        try:
            recovery = validate_recovery_request(command.get("payload", {}))
        except KubernetesUpgradeError as exc:
            return {
                "status": "blocked",
                "error_code": exc.code,
                "output": {"detail": exc.detail},
                "side_effects": False,
            }
        try:
            report = UpgradeExecutor(_run_read_only).report_recovery(
                recovery["target_version"]
            )
        except UpgradeExecutionError as exc:
            return {
                "status": "blocked",
                "error_code": exc.code,
                "output": {"detail": exc.detail},
                "side_effects": False,
            }
        return {
            "status": "succeeded",
            "error_code": None,
            "output": report,
            "side_effects": False,
        }
    if action == "target.network.revisions":
        try:
            result = execute_network_revisions(
                _command_payload(command),
                _kubectl,
                lease_lost_event,
                cluster_name=os.environ.get("TARGET_CLUSTER_NAME") or None,
            )
            return {
                "status": "succeeded",
                "error_code": None,
                "output": result,
                "side_effects": False,
            }
        except NetworkUpgradeExecutionError as exc:
            return {
                "status": "blocked",
                "error_code": exc.code,
                "output": {"detail": exc.detail},
                "side_effects": False,
            }
    if action in ("target.network.upgrade", "target.network.rollback"):
        upgrade = action == "target.network.upgrade"
        try:
            payload = _command_payload(command)
            if payload.get("execution_mode") == "execute":
                verify_write_permissions(
                    action,
                    runner=_kubectl,
                    namespace=payload.get("target_namespace") or "default",
                    lease_lost_event=lease_lost_event,
                )
            executor = execute_network_upgrade if upgrade else execute_network_rollback
            result = executor(
                payload,
                _kubectl,
                lease_lost_event,
                cluster_name=os.environ.get("TARGET_CLUSTER_NAME") or None,
            )
            return {
                "status": "succeeded",
                "error_code": None,
                "output": result,
                "side_effects": bool(result.get("side_effects")),
            }
        except NetworkUpgradeExecutionError as exc:
            return {
                "status": "blocked",
                "error_code": exc.code,
                "output": {"detail": exc.detail},
                "side_effects": exc.side_effects,
            }
        except (HandoffError, WritePermissionError, ValueError, TypeError, AttributeError) as exc:
            return {
                "status": "blocked",
                "error_code": getattr(exc, "code", "NETWORK_UPGRADE_FAILED"),
                "output": {"detail": getattr(exc, "detail", str(exc))},
                "side_effects": getattr(exc, "side_effects", False),
            }
    if action == "cluster.scale":
        try:
            payload = _command_payload(command)
            if payload.get("execution_mode") == "execute":
                verify_write_permissions(
                    "cluster.scale",
                    runner=_kubectl,
                    namespace=payload.get("target_namespace"),
                    lease_lost_event=lease_lost_event,
                )
            result = execute_cluster_scale(
                payload,
                _kubectl,
                lease_lost_event,
                cluster_name=os.environ.get("TARGET_CLUSTER_NAME") or None,
            )
            return {
                "status": "succeeded",
                "error_code": None,
                "output": result,
                "side_effects": bool(result.get("side_effects")),
            }
        except (ClusterScaleExecutionError, ClusterScaleError) as exc:
            return {
                "status": "blocked",
                "error_code": getattr(exc, "code", "CLUSTER_SCALE_FAILED"),
                "output": {"detail": getattr(exc, "detail", str(exc))},
                "side_effects": getattr(exc, "side_effects", False),
            }
        except (HandoffError, WritePermissionError, TypeError, AttributeError) as exc:
            return {
                "status": "blocked",
                "error_code": str(exc) or "CLUSTER_SCALE_FAILED",
                "output": {},
                "side_effects": getattr(exc, "side_effects", False),
            }
    if action == "cluster.worker.repair":
        try:
            payload = _command_payload(command)
            if payload.get("execution_mode") == "execute":
                verify_write_permissions(
                    "cluster.worker.repair",
                    runner=_kubectl,
                    namespace=payload.get("target_namespace") or "default",
                    lease_lost_event=lease_lost_event,
                )
            result = execute_cluster_repair(
                payload,
                _kubectl,
                lease_lost_event,
                cluster_name=os.environ.get("TARGET_CLUSTER_NAME") or None,
            )
            return {
                "status": "succeeded",
                "error_code": None,
                "output": result,
                "side_effects": bool(result.get("side_effects")),
            }
        except ClusterRepairExecutionError as exc:
            return {
                "status": "blocked",
                "error_code": exc.code,
                "output": {"detail": exc.detail},
                "side_effects": exc.side_effects,
            }
        except (HandoffError, WritePermissionError, ValueError, TypeError, AttributeError) as exc:
            return {
                "status": "blocked",
                "error_code": getattr(exc, "code", str(exc) or "CLUSTER_REPAIR_FAILED"),
                "output": {"detail": getattr(exc, "detail", str(exc))},
                "side_effects": getattr(exc, "side_effects", False),
            }
    if action == "cluster.kubernetes.version.upgrade":
        try:
            request = validate_kubernetes_upgrade(
                command.get("payload", {}),
                cluster_name=os.environ.get("TARGET_CLUSTER_NAME") or None,
            )
        except KubernetesUpgradeError as exc:
            return {
                "status": "blocked",
                "error_code": exc.code,
                "output": {"detail": exc.detail},
                "side_effects": False,
            }
        if request["execution_mode"] == "execute":
            try:
                result = UpgradeExecutor(_run_read_only).run(request)
            except UpgradeExecutionError as exc:
                return {
                    "status": "blocked",
                    "error_code": exc.code,
                    "output": {"detail": exc.detail},
                    "side_effects": False,
                }
            if result["failure_code"]:
                return {
                    "status": "failed",
                    "error_code": result["failure_code"],
                    "output": result,
                    "side_effects": True,
                }
            return {
                "status": "succeeded",
                "error_code": None,
                "output": result,
                "side_effects": True,
            }
        return {
            "status": "succeeded",
            "error_code": None,
            "output": simulation_plan(request),
            "side_effects": False,
        }
    return {
        "status": "blocked",
        "error_code": "ACTION_NOT_IMPLEMENTED",
        "output": {
            "action": action,
            "reason": "No approved mutation adapter is registered",
        },
        "side_effects": False,
    }


def _result(
    command: dict[str, Any],
    identity: UUID,
    outcome: dict[str, Any],
    started_at: datetime,
) -> dict[str, Any]:
    now = datetime.now(UTC)
    payload = json.dumps(outcome["output"], sort_keys=True, separators=(",", ":")).encode()
    return {
        "schema_version": "v1",
        "command_id": command["command_id"],
        "agent_id": str(identity),
        "lease_id": command["lease"]["lease_id"],
        "lease_token": command["lease"]["token"],
        "status": outcome["status"],
        "started_at": started_at.isoformat(),
        "completed_at": now.isoformat(),
        "output": outcome["output"],
        "error_code": outcome["error_code"],
        "retryable": is_retryable_outcome(outcome),
        "side_effects": outcome["side_effects"],
        "evidence_digest": hashlib.sha256(payload).hexdigest(),
    }


def main() -> int:
    parser = argparse.ArgumentParser(prog="target-agent")
    parser.add_argument("--healthcheck", action="store_true")
    parser.add_argument("--readiness-check", action="store_true")
    args = parser.parse_args()
    if args.healthcheck:
        print(json.dumps({"service": "target-agent", "status": "healthy"}))
        return 0
    try:
        settings = AgentSettings.from_environment("target")
        _configure_in_cluster_kubeconfig()
        client = AgentControlClient(settings)
        if args.readiness_check:
            check = _kubectl(["get", "nodes", "-o", "json"])
            KubernetesLeaseElector(
                identity=settings.instance_id,
                namespace=os.environ.get("AGENT_LEASE_NAMESPACE", "ai-agent-system"),
                lease_name=os.environ.get("AGENT_LEASE_NAME", "target-agent-leader"),
                duration_seconds=int(os.environ.get("AGENT_LEASE_DURATION_SECONDS", "30")),
            )
            ready = check["available"] and client.check_ready()
            client.close()
            print(json.dumps({
                "service": "target-agent",
                "status": "ready" if ready else "not_ready",
            }))
            return 0 if ready else 1
        elector = KubernetesLeaseElector(
            identity=settings.instance_id,
            namespace=os.environ.get("AGENT_LEASE_NAMESPACE", "ai-agent-system"),
            lease_name=os.environ.get("AGENT_LEASE_NAME", "target-agent-leader"),
            duration_seconds=int(os.environ.get("AGENT_LEASE_DURATION_SECONDS", "30")),
        )
    except (ConfigurationError, AgentTransportError, LeaseElectionError, RuntimeError) as exc:
        LOG.error("%s", exc)
        return 1
    stopped = False

    def stop_handler(_signum: int, _frame: Any) -> None:
        nonlocal stopped
        stopped = True

    signal.signal(signal.SIGTERM, stop_handler)
    signal.signal(signal.SIGINT, stop_handler)
    try:
        for sequence in iter(time.time_ns, -1):
            if stopped:
                break
            try:
                if elector.try_acquire_or_renew():
                    client.heartbeat(sequence, "ready", CAPABILITIES)
                    command = client.claim()
                    if command is not None:
                        started_at = datetime.now(UTC)
                        leader_guard = LeaderLeaseGuard(elector)
                        leader_guard.start()
                        command_guard = CommandLeaseGuard(client, command)
                        command_guard.start()
                        try:
                            outcome = execute(command, command_guard.lost)
                            if leader_guard.lost.is_set():
                                LOG.warning(
                                    "Leadership lost while command %s was executing; "
                                    "result submission is suppressed",
                                    command["command_id"],
                                )
                                continue
                            if command_guard.lost.is_set():
                                outcome = {
                                    "status": "failed",
                                    "error_code": "COMMAND_LEASE_LOST_DURING_EXECUTION",
                                    "output": outcome.get("output", {}),
                                    "side_effects": outcome.get("side_effects", False),
                                }
                            checkpoint_phase = None
                            checkpoint_evidence = None
                            if (
                                outcome["status"] == "succeeded"
                                and not outcome["output"].get("already_applied")
                                and not command_guard.lost.is_set()
                                and not leader_guard.lost.is_set()
                            ):
                                action = command.get("action")
                                if action == "target.handoff.evaluate":
                                    checkpoint_phase = outcome["output"]["to_phase"]
                                    checkpoint_evidence = outcome["output"]["evidence"]
                                elif action in TARGET_CHECKPOINT_PHASES:
                                    checkpoint_phase = TARGET_CHECKPOINT_PHASES[action].value
                                    checkpoint_evidence = outcome["output"]
                            if checkpoint_phase is not None:
                                try:
                                    checkpoint_result = client.persist_checkpoint(
                                        command,
                                        checkpoint_phase,
                                        checkpoint_evidence,
                                    )
                                    outcome["output"]["checkpoint"] = checkpoint_result
                                    outcome["side_effects"] = True
                                except AgentTransportError:
                                    outcome = {
                                        "status": "failed",
                                        "error_code": "TARGET_CHECKPOINT_PERSIST_FAILED",
                                        "output": {"phase": checkpoint_phase},
                                        "side_effects": outcome.get("side_effects", False),
                                    }
                            if not leader_guard.lost.is_set():
                                client.report_result(
                                    _result(command, settings.agent_id, outcome, started_at)
                                )
                        finally:
                            command_guard.close()
                            leader_guard.close()
                else:
                    LOG.debug("This Target Agent replica is not the elected leader")
            except (
                AgentTransportError,
                LeaseElectionError,
                KeyError,
                TypeError,
                ValueError,
            ) as exc:
                LOG.error("Target control cycle failed: %s", type(exc).__name__)
            for _ in range(max(1, int(settings.poll_seconds * 10))):
                if stopped:
                    break
                time.sleep(0.1)
    finally:
        client.close()
    return 0


if __name__ == "__main__":
    logging.basicConfig(level=os.environ.get("LOG_LEVEL", "INFO"))
    raise SystemExit(main())
