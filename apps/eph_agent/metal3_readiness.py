"""Judge the management cluster in python instead of parsing kubectl in bash.

The lab used to grep ``kubectl get crds``, jq the deployment status and inspect
host containers through shell pipelines. Every one of those steps re-implemented
in shell, where a missing field silently became an empty string and a passing
check. Here the same evidence is read once, as structured data, and turned into
explicit findings the agent (and a human) can read.

Nothing is invented: a check that cannot be evaluated is reported as a failure
with the reason, never as a pass.
"""

from __future__ import annotations

import json
from collections.abc import Callable, Sequence
from dataclasses import dataclass
from typing import Any
from urllib.parse import urlsplit

# The CRDs the EPH live-OS management cluster must carry before a target cluster
# can be rendered at all.
REQUIRED_CRDS: tuple[str, ...] = (
    "clusters.cluster.x-k8s.io",
    "kubeadmconfigs.bootstrap.cluster.x-k8s.io",
    "kubeadmconfigtemplates.bootstrap.cluster.x-k8s.io",
    "machinedeployments.cluster.x-k8s.io",
    "machines.cluster.x-k8s.io",
    "machinesets.cluster.x-k8s.io",
    "baremetalhosts.metal3.io",
)

# (namespace, deployment) for every controller that must be fully rolled out.
PROVIDER_DEPLOYMENTS: tuple[tuple[str, str], ...] = (
    ("capm3-system", "capm3-controller-manager"),
    ("capi-system", "capi-controller-manager"),
    ("capi-kubeadm-bootstrap-system", "capi-kubeadm-bootstrap-controller-manager"),
    ("capi-kubeadm-control-plane-system", "capi-kubeadm-control-plane-controller-manager"),
    ("metal3-ipam-system", "ipam-controller-manager"),
    ("baremetal-operator-system", "baremetal-operator-controller-manager"),
    ("ai-agent-system", "registry"),
    ("ai-agent-system", "httpd-infra"),
)

#: Only a virtual fleet needs these; a physical one has real BMCs.
EMULATED_BMC_DEPLOYMENTS: tuple[tuple[str, str], ...] = (
    ("ai-agent-system", "vbmc"),
    ("ai-agent-system", "sushy-tools"),
)


def provider_deployments(*, emulated_bmc: bool = False) -> tuple[tuple[str, str], ...]:
    """Return the controller deployments this deployment actually needs."""

    if emulated_bmc:
        return (*PROVIDER_DEPLOYMENTS, *EMULATED_BMC_DEPLOYMENTS)
    return PROVIDER_DEPLOYMENTS

# (label key, label value, namespace, expected replica set count)
PROVIDER_REPLICASETS: tuple[tuple[str, str, str, int], ...] = (
    ("cluster.x-k8s.io/provider", "infrastructure-metal3", "capm3-system", 1),
    ("cluster.x-k8s.io/provider", "cluster-api", "capi-system", 1),
    ("cluster.x-k8s.io/provider", "bootstrap-kubeadm", "capi-kubeadm-bootstrap-system", 1),
    ("cluster.x-k8s.io/provider", "control-plane-kubeadm", "capi-kubeadm-control-plane-system", 1),
    ("cluster.x-k8s.io/provider", "ipam-metal3", "metal3-ipam-system", 1),
)

#: Legacy bridge names of the libvirt lab. A physical EPH carries the control
#: bond and its VLAN sub-interfaces instead, so the check is driven by whatever
#: links the caller declares.
REQUIRED_BRIDGES: tuple[str, ...] = ("provisioning", "external")

Runner = Callable[..., dict[str, Any]]


@dataclass(frozen=True)
class Finding:
    """One judgement, with the evidence that produced it."""

    name: str
    ok: bool
    detail: str = ""

    def render(self) -> str:
        mark = "OK  " if self.ok else "FAIL"
        return f"{mark} {self.name}" + (f": {self.detail}" if self.detail else "")


def _json_document(result: dict[str, Any]) -> dict[str, Any] | None:
    if not result.get("available") or result.get("returncode") != 0:
        return None
    try:
        document = json.loads(result.get("stdout") or "")
    except (TypeError, ValueError):
        return None
    return document if isinstance(document, dict) else None


def _kubectl(runner: Runner, arguments: Sequence[str], kubeconfig: str | None) -> dict[str, Any]:
    prefix = ["--kubeconfig", kubeconfig] if kubeconfig else []
    return runner([*prefix, *arguments], 60)


def check_crds(runner: Runner, kubeconfig: str | None = None) -> list[Finding]:
    document = _json_document(_kubectl(runner, ["get", "crds", "-o", "json"], kubeconfig))
    if document is None:
        return [Finding("management cluster CRD inventory", False, "kubectl returned no JSON")]
    names = {
        item.get("metadata", {}).get("name")
        for item in document.get("items", [])
        if isinstance(item, dict)
    }
    return [
        Finding(f"CRD {name}", name in names, "" if name in names else "not installed")
        for name in REQUIRED_CRDS
    ]


def _replica_finding(label: str, status: dict[str, Any]) -> Finding:
    desired = status.get("replicas")
    ready = status.get("readyReplicas", 0)
    ok = isinstance(desired, int) and desired > 0 and ready == desired
    return Finding(label, ok, f"ready={ready} desired={desired}")


def check_deployments(
    runner: Runner,
    kubeconfig: str | None = None,
    *,
    emulated_bmc: bool = False,
) -> list[Finding]:
    findings: list[Finding] = []
    for namespace, name in provider_deployments(emulated_bmc=emulated_bmc):
        document = _json_document(
            _kubectl(
                runner,
                ["get", "deployment", name, "--namespace", namespace, "-o", "json"],
                kubeconfig,
            )
        )
        label = f"deployment {namespace}/{name}"
        if document is None:
            findings.append(Finding(label, False, "not found"))
            continue
        findings.append(_replica_finding(label, document.get("status", {})))
    return findings


def check_replicasets(runner: Runner, kubeconfig: str | None = None) -> list[Finding]:
    findings: list[Finding] = []
    for key, value, namespace, expected in PROVIDER_REPLICASETS:
        document = _json_document(
            _kubectl(
                runner,
                [
                    "get",
                    "replicasets",
                    "-l",
                    f"{key}={value}",
                    "--namespace",
                    namespace,
                    "-o",
                    "json",
                ],
                kubeconfig,
            )
        )
        label = f"provider {value} in {namespace}"
        if document is None:
            findings.append(Finding(label, False, "not found"))
            continue
        items = [item for item in document.get("items", []) if isinstance(item, dict)]
        findings.append(
            Finding(
                f"{label} replica set count",
                len(items) == expected,
                f"found={len(items)} expected={expected}",
            )
        )
        for index, item in enumerate(items):
            findings.append(
                _replica_finding(f"{label} replica set {index}", item.get("status", {}))
            )
    return findings


def check_crd_versions(runner: Runner, kubeconfig: str | None = None) -> list[Finding]:
    """Require every management CRD to serve and store a structural schema.

    A CRD that is present but has no served version, no storage version, more
    than one storage version or no OpenAPI schema cannot validate the objects
    the Target Agent applies. The version names are reported rather than
    assumed, so a supported upstream upgrade is not rejected by a stale table.
    """
    document = _json_document(_kubectl(runner, ["get", "crds", "-o", "json"], kubeconfig))
    if document is None:
        return [Finding("management cluster CRD versions", False, "kubectl returned no JSON")]
    items = {
        item.get("metadata", {}).get("name"): item
        for item in document.get("items", [])
        if isinstance(item, dict)
    }
    findings: list[Finding] = []
    for name in REQUIRED_CRDS:
        item = items.get(name)
        if item is None:
            findings.append(Finding(f"CRD {name} versions", False, "CRD not installed"))
            continue
        versions = [
            version
            for version in item.get("spec", {}).get("versions", [])
            if isinstance(version, dict)
        ]
        served = [version.get("name") for version in versions if version.get("served") is True]
        storage = [version.get("name") for version in versions if version.get("storage") is True]
        schemas = [
            version.get("name")
            for version in versions
            if version.get("served") is True
            and isinstance(version.get("schema", {}).get("openAPIV3Schema"), dict)
        ]
        ok = bool(served) and len(storage) == 1 and len(schemas) == len(served)
        served_text = ",".join(str(value) for value in served)
        storage_text = ",".join(str(value) for value in storage)
        detail = f"served={served_text} storage={storage_text}"
        if not schemas:
            detail += " no OpenAPI schema"
        findings.append(Finding(f"CRD {name} versions", ok, detail))
    return findings


def check_crd_openapi(runner: Runner, kubeconfig: str | None = None) -> list[Finding]:
    """Ask the API server for the OpenAPI v3 document of every served CRD API."""
    document = _json_document(_kubectl(runner, ["get", "crds", "-o", "json"], kubeconfig))
    if document is None:
        return [Finding("CRD OpenAPI documents", False, "kubectl returned no JSON")]
    scopes: set[tuple[str, str]] = set()
    for item in document.get("items", []):
        if not isinstance(item, dict):
            continue
        name = item.get("metadata", {}).get("name")
        if name not in REQUIRED_CRDS:
            continue
        group = item.get("spec", {}).get("group")
        for version in item.get("spec", {}).get("versions", []):
            if not isinstance(version, dict) or version.get("served") is not True:
                continue
            api_version = version.get("name")
            if isinstance(group, str) and isinstance(api_version, str):
                scopes.add((group, api_version))
    findings: list[Finding] = []
    for group, api_version in sorted(scopes):
        path = f"/openapi/v3/apis/{group}/{api_version}"
        result = _kubectl(runner, ["get", "--raw", path], kubeconfig)
        if not result.get("available") or result.get("returncode") != 0:
            findings.append(Finding(f"OpenAPI {group}/{api_version}", False, "endpoint failed"))
            continue
        try:
            openapi = json.loads(result.get("stdout") or "")
        except (TypeError, ValueError):
            openapi = None
        paths = openapi.get("paths") if isinstance(openapi, dict) else None
        ok = isinstance(paths, dict) and bool(paths)
        findings.append(
            Finding(
                f"OpenAPI {group}/{api_version}",
                ok,
                f"{len(paths)} path(s)" if ok else "no paths in document",
            )
        )
    return findings


def _relevant_webhook(name: str) -> bool:
    lowered = name.lower()
    return any(token in lowered for token in ("metal3", "capi", "cluster.x-k8s"))


def check_webhooks(runner: Runner, kubeconfig: str | None = None) -> list[Finding]:
    """Require the Metal3/CAPI admission webhooks to have live endpoints.

    A served CRD is not enough: the validating and mutating webhooks reject or
    admit the Target Agent's objects. This follows the service reference in
    each relevant webhook configuration to its Endpoints and requires at least
    one address. Namespaces, service names and ports come from the cluster.
    """
    findings: list[Finding] = []
    checked: set[tuple[str, str]] = set()
    for resource in ("validatingwebhookconfigurations", "mutatingwebhookconfigurations"):
        document = _json_document(_kubectl(runner, ["get", resource, "-o", "json"], kubeconfig))
        if document is None:
            findings.append(Finding(f"{resource} inventory", False, "kubectl returned no JSON"))
            continue
        for configuration in document.get("items", []):
            if not isinstance(configuration, dict):
                continue
            name = configuration.get("metadata", {}).get("name") or resource
            if not _relevant_webhook(str(name)):
                continue
            for webhook in configuration.get("webhooks", []):
                if not isinstance(webhook, dict):
                    continue
                client = webhook.get("clientConfig", {})
                service = client.get("service") if isinstance(client, dict) else None
                if not isinstance(service, dict):
                    continue
                namespace = service.get("namespace")
                service_name = service.get("name")
                if not isinstance(namespace, str) or not isinstance(service_name, str):
                    continue
                key = (namespace, service_name)
                if key in checked:
                    continue
                checked.add(key)
                label = f"webhook service {namespace}/{service_name}"
                endpoints = _json_document(
                    _kubectl(
                        runner,
                        ["get", "endpoints", service_name, "--namespace", namespace, "-o", "json"],
                        kubeconfig,
                    )
                )
                if endpoints is None:
                    findings.append(Finding(label, False, "Endpoints not found"))
                    continue
                addresses = [
                    address
                    for subset in endpoints.get("subsets", [])
                    if isinstance(subset, dict)
                    for address in subset.get("addresses", [])
                    if isinstance(address, dict)
                ]
                findings.append(
                    Finding(label, bool(addresses), f"ready_addresses={len(addresses)}")
                )
            webhooks = configuration.get("webhooks", [])
            ca_bundle = (
                webhooks[0].get("clientConfig", {}).get("caBundle")
                if webhooks and isinstance(webhooks[0], dict)
                else None
            )
            findings.append(
                Finding(
                    f"webhook configuration {name} CA bundle",
                    isinstance(ca_bundle, str) and bool(ca_bundle),
                    "" if isinstance(ca_bundle, str) and ca_bundle else "caBundle is empty",
                )
            )
    if not checked:
        findings.append(
            Finding(
                "Metal3/CAPI admission webhooks",
                False,
                "no relevant webhook service found",
            )
        )
    return findings


def check_ironic_health(http_probe: Callable[[str], int | None], ironic_url: str) -> list[Finding]:
    """The Ironic API root must answer; 401 still proves the service is up."""
    endpoint = f"{ironic_url.rstrip('/')}/v1"
    status = http_probe(endpoint)
    if status is None:
        return [Finding("Ironic API health", False, f"no response from {endpoint}")]
    if status in (200, 401):
        return [Finding("Ironic API health", True, f"HTTP {status}")]
    return [Finding("Ironic API health", False, f"unexpected HTTP {status}")]


def _bmc_port(scheme: str) -> int:
    lowered = scheme.lower()
    if lowered == "http" or lowered.endswith("+http"):
        return 80
    if lowered in ("ipmi", "ipmi+udp"):
        return 623
    return 443


AssetProbe = Callable[[str], dict[str, Any] | None]


def _ipa_asset_finding(
    label: str,
    url: str,
    expected_sha256: str | None,
    probe: AssetProbe,
) -> Finding:
    result = probe(url)
    if result is None:
        return Finding(label, False, f"no response from {url}")
    status = result.get("status")
    if status != 200:
        return Finding(label, False, f"HTTP {status}")
    digest = result.get("sha256")
    size = result.get("size_bytes")
    if not isinstance(digest, str) or len(digest) != 64:
        return Finding(label, False, "response did not yield a sha256")
    if expected_sha256:
        if digest.lower() != expected_sha256.strip().lower():
            return Finding(
                label,
                False,
                f"expected {expected_sha256.strip().lower()} got {digest.lower()}",
            )
        return Finding(
            label,
            True,
            f"sha256 matched, size={size}" if isinstance(size, int) else "sha256 matched",
        )
    return Finding(
        label,
        True,
        f"unpinned sha256={digest.lower()}"
        + (f", size={size}" if isinstance(size, int) else ""),
    )


def check_ipa_assets(
    probe: AssetProbe,
    *,
    kernel_url: str | None = None,
    kernel_sha256: str | None = None,
    initramfs_url: str | None = None,
    initramfs_sha256: str | None = None,
) -> list[Finding]:
    """Download Ironic IPA assets and match their published checksums.

    The caller's probe streams each asset once and returns its HTTP status,
    size and SHA-256. A URL must answer 200 and, when an operator pins a
    checksum, the observed digest must match it. An unpinned asset is reported
    as unpinned rather than as verified.
    """
    findings: list[Finding] = []
    if kernel_url:
        findings.append(_ipa_asset_finding("IPA kernel", kernel_url, kernel_sha256, probe))
    if initramfs_url:
        findings.append(
            _ipa_asset_finding("IPA initramfs", initramfs_url, initramfs_sha256, probe)
        )
    if not findings:
        findings.append(Finding("IPA assets", False, "no IPA asset URL configured"))
    return findings


def check_bmc_reachability(
    runner: Runner,
    kubeconfig: str | None = None,
    *,
    namespace: str = "metal3",
    probe: Callable[[str, int], bool | None] | None = None,
) -> list[Finding]:
    """Check that every BareMetalHost BMC address accepts a TCP connection.

    Reachability is deliberately separate from authentication and protocol:
    a successful TCP connect only proves the management path is open. The BMC
    credential and Redfish/IPMI exchange remain part of the hardware run.
    """
    if probe is None:
        return []
    result = _kubectl(
        runner,
        ["get", "baremetalhosts", "--namespace", namespace, "-o", "json"],
        kubeconfig,
    )
    document = _json_document(result)
    if document is None:
        return [Finding("BMC inventory", False, "kubectl returned no JSON")]
    findings: list[Finding] = []
    for host in document.get("items", []):
        if not isinstance(host, dict):
            continue
        name = host.get("metadata", {}).get("name") or "unknown"
        address = host.get("spec", {}).get("bmc", {}).get("address")
        label = f"BMC {name}"
        if not isinstance(address, str):
            findings.append(Finding(label, False, "spec.bmc.address is missing"))
            continue
        parsed = urlsplit(address)
        if not parsed.hostname:
            findings.append(Finding(label, False, f"cannot parse BMC address {address}"))
            continue
        try:
            port = parsed.port or _bmc_port(parsed.scheme)
        except ValueError:
            findings.append(Finding(label, False, f"invalid BMC port in {address}"))
            continue
        reachable = probe(parsed.hostname, port)
        findings.append(
            Finding(
                label,
                reachable is True,
                f"{parsed.hostname}:{port} "
                + ("TCP reachable" if reachable is True else "TCP unreachable"),
            )
        )
    if not findings:
        findings.append(Finding("BMC inventory", False, "no BareMetalHost found"))
    return findings


def check_links(
    host_runner: Runner,
    required_links: tuple[str, ...],
) -> list[Finding]:
    """Verify that every declared host link exists on the provisioning host.

    On a physical EPH these are the bond and its VLAN sub-interfaces (for
    example ``bond_control`` and ``bond_control.70``), not bridges.
    """

    if not required_links:
        return []
    result = host_runner(["ip", "-j", "link", "show"], 30)
    if not result.get("available") or result.get("returncode") != 0:
        return [Finding("host link inventory", False, "ip link failed")]
    try:
        links = json.loads(result.get("stdout") or "[]")
    except (TypeError, ValueError):
        return [Finding("host link inventory", False, "ip returned no JSON")]
    names = {item.get("ifname") for item in links if isinstance(item, dict)}
    return [
        Finding(
            f"link {name}",
            name in names,
            "" if name in names else "missing on the provisioning host",
        )
        for name in required_links
    ]


def check_ironic_auth(http_probe: Callable[[str], int | None], ironic_url: str) -> list[Finding]:
    """Ironic must refuse anonymous reads; 200 means the API is wide open."""

    endpoint = f"{ironic_url.rstrip('/')}/nodes"
    status = http_probe(endpoint)
    if status is None:
        return [Finding("Ironic API authentication", False, f"no response from {endpoint}")]
    if status == 401:
        return [Finding("Ironic API authentication", True, "401 for anonymous access")]
    if status == 200:
        return [
            Finding(
                "Ironic API authentication",
                False,
                "200 for anonymous access: the endpoint is exposed",
            )
        ]
    return [Finding("Ironic API authentication", False, f"got {status}, expected 401")]


def verify_management_cluster(
    runner: Runner,
    *,
    kubeconfig: str | None = None,
    host_runner: Runner | None = None,
    http_probe: Callable[[str], int | None] | None = None,
    ironic_url: str | None = None,
    emulated_bmc: bool = False,
    required_links: tuple[str, ...] = (),
    deep: bool = False,
    bmc_probe: Callable[[str, int], bool | None] | None = None,
    bmh_namespace: str = "metal3",
) -> list[Finding]:
    """Collect every management-cluster judgement in one pass.

    ``deep`` adds the gates that cost extra API calls: structural CRD version
    and schema checks, OpenAPI documents and admission-webhook endpoints.
    """
    findings: list[Finding] = []
    findings.extend(check_crds(runner, kubeconfig))
    findings.extend(check_deployments(runner, kubeconfig, emulated_bmc=emulated_bmc))
    findings.extend(check_replicasets(runner, kubeconfig))
    if deep:
        findings.extend(check_crd_versions(runner, kubeconfig))
        findings.extend(check_crd_openapi(runner, kubeconfig))
        findings.extend(check_webhooks(runner, kubeconfig))
    if bmc_probe is not None:
        findings.extend(
            check_bmc_reachability(
                runner,
                kubeconfig,
                namespace=bmh_namespace,
                probe=bmc_probe,
            )
        )
    if host_runner is not None and required_links:
        findings.extend(check_links(host_runner, required_links))
    if http_probe is not None and ironic_url:
        findings.extend(check_ironic_auth(http_probe, ironic_url))
        findings.extend(check_ironic_health(http_probe, ironic_url))
    return findings
