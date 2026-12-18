"""Fail-closed Kubernetes permission preflight for Target Agent write actions.

The Target Agent mutates the Target Cluster through ``kubectl``. A missing RBAC
rule used to surface halfway through an apply sequence, after some resources had
already been written. This module asks the API server the same question the
apply will ask (``kubectl auth can-i``) before the first write, using a
declarative requirement table per action. It never infers permissions from the
payload and never treats an API transport failure as an allow.
"""

from __future__ import annotations

import os
from collections.abc import Callable
from dataclasses import dataclass
from typing import Any


class WritePermissionError(RuntimeError):
    """One or more required write permissions are absent or could not be checked."""

    def __init__(self, code: str) -> None:
        super().__init__(code)
        self.code = code


@dataclass(frozen=True)
class Permission:
    """A single ``kubectl auth can-i`` question."""

    verb: str
    resource: str
    namespace_scoped: bool = True


#: Resources the Worker provisioning executor server-side-applies.
WORKER_PROVISION_PERMISSIONS: tuple[Permission, ...] = (
    Permission("get", "customresourcedefinitions.apiextensions.k8s.io", False),
    Permission("create", "machinedeployments.cluster.x-k8s.io"),
    Permission("patch", "machinedeployments.cluster.x-k8s.io"),
    Permission("create", "kubeadmconfigtemplates.bootstrap.cluster.x-k8s.io"),
    Permission("patch", "kubeadmconfigtemplates.bootstrap.cluster.x-k8s.io"),
    Permission("create", "metal3machinetemplates.infrastructure.cluster.x-k8s.io"),
    Permission("patch", "metal3machinetemplates.infrastructure.cluster.x-k8s.io"),
    Permission("create", "metal3datatemplates.infrastructure.cluster.x-k8s.io"),
    Permission("patch", "metal3datatemplates.infrastructure.cluster.x-k8s.io"),
    Permission("get", "baremetalhosts.metal3.io"),
    Permission("list", "baremetalhosts.metal3.io"),
    Permission("get", "configmaps"),
    Permission("create", "configmaps"),
    Permission("patch", "configmaps"),
)

#: Resources the node user-data binder writes: one Secret and one BMH patch per host.
USER_DATA_BINDING_PERMISSIONS: tuple[Permission, ...] = (
    Permission("get", "baremetalhosts.metal3.io"),
    Permission("list", "baremetalhosts.metal3.io"),
    Permission("patch", "baremetalhosts.metal3.io"),
    Permission("get", "secrets"),
    Permission("create", "secrets"),
    Permission("patch", "secrets"),
    Permission("delete", "secrets"),
)

#: Resources the network / storage / SR-IOV apply path may write. The operator
#: bundles are vendored by the platform; this is the exact surface they use.
NETWORK_FABRIC_PERMISSIONS: tuple[Permission, ...] = (
    Permission("get", "customresourcedefinitions.apiextensions.k8s.io", False),
    Permission("get", "services"),
    Permission("list", "services", False),
    Permission("list", "endpointslices.discovery.k8s.io", False),
    Permission("get", "deployments.apps"),
    Permission("list", "deployments.apps"),
    Permission("watch", "deployments.apps"),
    Permission("get", "daemonsets.apps"),
    Permission("list", "daemonsets.apps"),
    Permission("watch", "daemonsets.apps"),
    Permission("get", "namespaces", False),
    Permission("create", "namespaces", False),
    Permission("patch", "namespaces", False),
    Permission("create", "customresourcedefinitions.apiextensions.k8s.io", False),
    Permission("patch", "customresourcedefinitions.apiextensions.k8s.io", False),
    Permission("get", "serviceaccounts"),
    Permission("create", "serviceaccounts"),
    Permission("patch", "serviceaccounts"),
    Permission("get", "roles.rbac.authorization.k8s.io"),
    Permission("create", "roles.rbac.authorization.k8s.io"),
    Permission("patch", "roles.rbac.authorization.k8s.io"),
    Permission("get", "clusterroles.rbac.authorization.k8s.io", False),
    Permission("create", "clusterroles.rbac.authorization.k8s.io", False),
    Permission("patch", "clusterroles.rbac.authorization.k8s.io", False),
    Permission("get", "rolebindings.rbac.authorization.k8s.io"),
    Permission("create", "rolebindings.rbac.authorization.k8s.io"),
    Permission("patch", "rolebindings.rbac.authorization.k8s.io"),
    Permission("get", "clusterrolebindings.rbac.authorization.k8s.io", False),
    Permission("create", "clusterrolebindings.rbac.authorization.k8s.io", False),
    Permission("patch", "clusterrolebindings.rbac.authorization.k8s.io", False),
    Permission("bind", "roles.rbac.authorization.k8s.io"),
    Permission("bind", "clusterroles.rbac.authorization.k8s.io", False),
    Permission("escalate", "roles.rbac.authorization.k8s.io"),
    Permission("escalate", "clusterroles.rbac.authorization.k8s.io", False),
    Permission("create", "secrets"),
    Permission("patch", "secrets"),
    Permission("get", "validatingwebhookconfigurations.admissionregistration.k8s.io", False),
    Permission("create", "validatingwebhookconfigurations.admissionregistration.k8s.io", False),
    Permission("patch", "validatingwebhookconfigurations.admissionregistration.k8s.io", False),
    Permission("get", "jobs.batch"),
    Permission("create", "jobs.batch"),
    Permission("patch", "jobs.batch"),
    Permission("get", "ingressclasses.networking.k8s.io", False),
    Permission("create", "ingressclasses.networking.k8s.io", False),
    Permission("patch", "ingressclasses.networking.k8s.io", False),
    Permission("get", "bgpsessionstates.frrk8s.metallb.io"),
    Permission("list", "bgpsessionstates.frrk8s.metallb.io"),
    Permission("get", "frrnodestates.frrk8s.metallb.io", False),
    Permission("list", "frrnodestates.frrk8s.metallb.io", False),
    Permission("get", "frrconfigurations.frrk8s.metallb.io"),
    Permission("list", "frrconfigurations.frrk8s.metallb.io"),
    Permission("get", "ipaddresspools.metallb.io"),
    Permission("list", "ipaddresspools.metallb.io"),
    Permission("get", "bgpadvertisements.metallb.io"),
    Permission("list", "bgpadvertisements.metallb.io"),
    Permission("get", "bgppeers.metallb.io"),
    Permission("list", "bgppeers.metallb.io"),
    Permission("get", "bfdprofiles.metallb.io"),
    Permission("list", "bfdprofiles.metallb.io"),
    Permission("create", "deployments.apps"),
    Permission("patch", "deployments.apps"),
    Permission("create", "daemonsets.apps"),
    Permission("patch", "daemonsets.apps"),
    Permission("create", "services"),
    Permission("patch", "services"),
    Permission("create", "configmaps"),
    Permission("patch", "configmaps"),
    Permission("create", "ipaddresspools.metallb.io"),
    Permission("patch", "ipaddresspools.metallb.io"),
    Permission("create", "bgppeers.metallb.io"),
    Permission("patch", "bgppeers.metallb.io"),
    Permission("create", "bfdprofiles.metallb.io"),
    Permission("patch", "bfdprofiles.metallb.io"),
    Permission("create", "bgpadvertisements.metallb.io"),
    Permission("patch", "bgpadvertisements.metallb.io"),
)
NETWORK_APPLY_PERMISSIONS: tuple[Permission, ...] = (
    Permission("get", "customresourcedefinitions.apiextensions.k8s.io", False),
    Permission("create", "network-attachment-definitions.k8s.cni.cncf.io"),
    Permission("patch", "network-attachment-definitions.k8s.cni.cncf.io"),
    Permission("create", "deployments.apps"),
    Permission("patch", "deployments.apps"),
    Permission("create", "daemonsets.apps"),
    Permission("patch", "daemonsets.apps"),
    Permission("create", "statefulsets.apps"),
    Permission("patch", "statefulsets.apps"),
    Permission("create", "services"),
    Permission("patch", "services"),
    Permission("create", "configmaps"),
    Permission("patch", "configmaps"),
    Permission("create", "storageclasses.storage.k8s.io", False),
    Permission("patch", "storageclasses.storage.k8s.io", False),
    Permission("create", "sriovnetworknodepolicies.sriovnetwork.openshift.io"),
    Permission("patch", "sriovnetworknodepolicies.sriovnetwork.openshift.io"),
    Permission("create", "cephclusters.ceph.rook.io"),
    Permission("patch", "cephclusters.ceph.rook.io"),
    Permission("create", "cephblockpools.ceph.rook.io"),
    Permission("patch", "cephblockpools.ceph.rook.io"),
    Permission("create", "cephfilesystems.ceph.rook.io"),
    Permission("patch", "cephfilesystems.ceph.rook.io"),
)


def _namespace(value: Any) -> str:
    if not isinstance(value, str) or not value:
        raise WritePermissionError("TARGET_WRITE_NAMESPACE_REQUIRED")
    return value


def _allowed(
    runner: Callable[..., dict[str, Any]],
    permission: Permission,
    namespace: str | None,
    lease_lost_event: Any,
) -> bool:
    arguments = ["auth", "can-i", permission.verb, permission.resource]
    if permission.namespace_scoped and namespace is not None:
        arguments.extend(["--namespace", namespace])
    result = runner(arguments, timeout=15, lease_lost_event=lease_lost_event)
    if result.get("available") is not True:
        raise WritePermissionError("TARGET_WRITE_PERMISSION_CHECK_UNAVAILABLE")
    if result.get("returncode") != 0:
        raise WritePermissionError("TARGET_WRITE_PERMISSION_CHECK_FAILED")
    answer = result.get("stdout", "").strip().lower()
    if answer == "yes":
        return True
    if answer == "no":
        return False
    raise WritePermissionError("TARGET_WRITE_PERMISSION_ANSWER_INVALID")


def verify_write_permissions(
    action: str,
    *,
    runner: Callable[..., dict[str, Any]],
    namespace: str | None = None,
    lease_lost_event: Any = None,
    environ: Any = None,
) -> None:
    """Verify every permission an action needs before it writes its first byte."""

    values = os.environ if environ is None else environ
    if action == "target.worker.provision":
        required = WORKER_PROVISION_PERMISSIONS
        target_namespace = _namespace(namespace or values.get("TARGET_CAPI_NAMESPACE"))
    elif action in {"target.network.fabric.apply"}:
        required = NETWORK_FABRIC_PERMISSIONS
        target_namespace = _namespace(namespace or values.get("TARGET_CAPI_NAMESPACE"))
    elif action == "target.network.fabric.switch.apply":
        required = ()
        target_namespace = None
    elif action == "target.network.apply":
        required = NETWORK_APPLY_PERMISSIONS
        target_namespace = _namespace(namespace or values.get("TARGET_CAPI_NAMESPACE"))
    elif action == "target.metal3.user_data.bind":
        required = USER_DATA_BINDING_PERMISSIONS
        target_namespace = _namespace(namespace or values.get("TARGET_CAPI_NAMESPACE"))
    else:
        raise WritePermissionError("TARGET_WRITE_PERMISSION_ACTION_UNKNOWN")

    for permission in required:
        scope = target_namespace if permission.namespace_scoped else None
        if not _allowed(runner, permission, scope, lease_lost_event):
            raise WritePermissionError(
                f"TARGET_RBAC_INSUFFICIENT:{permission.verb}:{permission.resource}"
            )
