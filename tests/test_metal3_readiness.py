from __future__ import annotations

import json

from apps.eph_agent import metal3_readiness


def _runner(results):
    class Runner:
        def __call__(self, arguments, timeout=60):
            key = tuple(arguments)
            if key not in results:
                return {"available": False, "returncode": 1, "stdout": ""}
            return results[key]

        def __repr__(self):
            return "fake runner"

    return Runner()


def _ok(document):
    return {"available": True, "returncode": 0, "stdout": json.dumps(document)}


def _crd(name, group, version="v1beta1", *, storage=1, schema=True, served=True):
    versions = []
    for index in range(storage):
        versions.append(
            {
                "name": version if index == 0 else version + str(index),
                "served": served,
                "storage": True,
                "schema": {"openAPIV3Schema": {"type": "object"}} if schema else {},
            }
        )
    return {"metadata": {"name": name}, "spec": {"group": group, "versions": versions}}


def _all_crds(*, broken=None):
    groups = {
        "clusters.cluster.x-k8s.io": "cluster.x-k8s.io",
        "kubeadmconfigs.bootstrap.cluster.x-k8s.io": "bootstrap.cluster.x-k8s.io",
        "kubeadmconfigtemplates.bootstrap.cluster.x-k8s.io": "bootstrap.cluster.x-k8s.io",
        "machinedeployments.cluster.x-k8s.io": "cluster.x-k8s.io",
        "machines.cluster.x-k8s.io": "cluster.x-k8s.io",
        "machinesets.cluster.x-k8s.io": "cluster.x-k8s.io",
        "baremetalhosts.metal3.io": "metal3.io",
    }
    items = []
    for name, group in groups.items():
        if name == broken:
            items.append(_crd(name, group, storage=2, schema=False))
        else:
            items.append(_crd(name, group))
    return {"items": items}


def test_accepts_structural_crd_versions():
    runner = _runner({("get", "crds", "-o", "json"): _ok(_all_crds())})
    findings = metal3_readiness.check_crd_versions(runner)
    assert len(findings) == len(metal3_readiness.REQUIRED_CRDS)
    assert all(finding.ok for finding in findings)


def test_rejects_two_storage_versions_and_a_missing_schema():
    runner = _runner(
        {("get", "crds", "-o", "json"): _ok(_all_crds(broken="machines.cluster.x-k8s.io"))}
    )
    findings = metal3_readiness.check_crd_versions(runner)
    broken = [finding for finding in findings if "machines" in finding.name]
    assert broken and not broken[0].ok
    assert "no OpenAPI schema" in broken[0].detail


def test_requires_every_served_api_to_expose_openapi_paths():
    document = _all_crds()
    results = {
        ("get", "crds", "-o", "json"): _ok(document),
    }
    for group, version in {
        ("cluster.x-k8s.io", "v1beta1"),
        ("bootstrap.cluster.x-k8s.io", "v1beta1"),
        ("metal3.io", "v1beta1"),
    }:
        path = f"/openapi/v3/apis/{group}/{version}"
        results[("get", "--raw", path)] = _ok({"paths": {"/apis": {}}})
    runner = _runner(results)
    findings = metal3_readiness.check_crd_openapi(runner)
    assert len(findings) == 3
    assert all(finding.ok for finding in findings)


def test_marks_an_empty_openapi_document_as_a_failure():
    document = _all_crds()
    path = "/openapi/v3/apis/metal3.io/v1beta1"
    runner = _runner({
        ("get", "crds", "-o", "json"): _ok(document),
        ("get", "--raw", path): _ok({"paths": {}}),
    })
    findings = metal3_readiness.check_crd_openapi(runner)
    metal3 = [finding for finding in findings if "metal3.io" in finding.name]
    assert metal3 and not metal3[0].ok
    assert "no paths" in metal3[0].detail


def test_requires_admission_webhook_services_to_have_endpoints():
    config = {
        "items": [
            {
                "metadata": {"name": "capi-validating-webhook-configuration"},
                "webhooks": [
                    {
                        "clientConfig": {
                            "caBundle": "LS0t",
                            "service": {
                                "namespace": "capi-system",
                                "name": "capi-webhook-service",
                                "port": 443,
                            },
                        }
                    }
                ],
            }
        ]
    }
    endpoints = {"subsets": [{"addresses": [{"ip": "10.0.0.7"}]}]}
    runner = _runner({
        ("get", "validatingwebhookconfigurations", "-o", "json"): _ok(config),
        ("get", "mutatingwebhookconfigurations", "-o", "json"): _ok({"items": []}),
        (
            "get",
            "endpoints",
            "capi-webhook-service",
            "--namespace",
            "capi-system",
            "-o",
            "json",
        ): _ok(endpoints),
    })
    findings = metal3_readiness.check_webhooks(runner)
    service = "webhook service capi-system/capi-webhook-service"
    assert any(service in finding.name and finding.ok for finding in findings)
    assert any("CA bundle" in f.name and f.ok for f in findings)


def test_fails_when_a_webhook_service_has_no_addresses():
    config = {
        "items": [
            {
                "metadata": {"name": "metal3-validating-webhook-configuration"},
                "webhooks": [
                    {
                        "clientConfig": {
                            "caBundle": "LS0t",
                            "service": {
                                "namespace": "baremetal-operator-system",
                                "name": "bmh-service",
                            },
                        }
                    }
                ],
            }
        ]
    }
    runner = _runner({
        ("get", "validatingwebhookconfigurations", "-o", "json"): _ok(config),
        ("get", "mutatingwebhookconfigurations", "-o", "json"): _ok({"items": []}),
        (
            "get",
            "endpoints",
            "bmh-service",
            "--namespace",
            "baremetal-operator-system",
            "-o",
            "json",
        ): _ok({"subsets": []}),
    })
    findings = metal3_readiness.check_webhooks(runner)
    service = [f for f in findings if "webhook service" in f.name][0]
    assert not service.ok
    assert "ready_addresses=0" in service.detail


def test_ironic_health_accepts_a_reachable_authenticated_api():
    for status, ok in ((200, True), (401, True), (500, False), (None, False)):
        findings = metal3_readiness.check_ironic_health(
            lambda _url, status=status: status, "https://ironic.example.test"
        )
        assert findings[0].ok is ok



def test_bmc_reachability_uses_the_address_scheme_port():
    hosts = {
        "items": [
            {
                "metadata": {"name": "control-1"},
                "spec": {"bmc": {"address": "redfish-virtualmedia+https://10.0.0.9/redfish/v1/Systems/1"}},
            },
            {
                "metadata": {"name": "control-2"},
                "spec": {"bmc": {"address": "ipmi://10.0.0.10"}},
            },
            {
                "metadata": {"name": "control-3"},
                "spec": {"bmc": {}},
            },
        ]
    }
    runner = _runner({
        ("get", "baremetalhosts", "--namespace", "metal3", "-o", "json"): _ok(hosts)
    })
    seen = []

    def probe(host, port):
        seen.append((host, port))
        return host == "10.0.0.9" and port == 443

    findings = metal3_readiness.check_bmc_reachability(runner, probe=probe)
    assert len(findings) == 3
    assert findings[0].ok and "TCP reachable" in findings[0].detail
    assert not findings[1].ok and "10.0.0.10:623" in findings[1].detail
    assert not findings[2].ok and "missing" in findings[2].detail
    assert ("10.0.0.9", 443) in seen
    assert ("10.0.0.10", 623) in seen


def test_bmc_reachability_fails_when_no_host_exists():
    runner = _runner({
        ("get", "baremetalhosts", "--namespace", "metal3", "-o", "json"): _ok({"items": []})
    })
    findings = metal3_readiness.check_bmc_reachability(runner, probe=lambda _host, _port: True)
    assert not findings[0].ok



def test_ipa_assets_match_pinned_checksums():
    digest = "a" * 64
    assets = {
        "https://ironic.example.test/ipa.kernel": {
            "status": 200,
            "size_bytes": 12,
            "sha256": digest,
        },
        "https://ironic.example.test/ipa.initramfs": {
            "status": 200,
            "size_bytes": 34,
            "sha256": "b" * 64,
        },
    }
    findings = metal3_readiness.check_ipa_assets(
        lambda url: assets[url],
        kernel_url="https://ironic.example.test/ipa.kernel",
        kernel_sha256=digest,
        initramfs_url="https://ironic.example.test/ipa.initramfs",
        initramfs_sha256="b" * 64,
    )
    assert len(findings) == 2
    assert all(finding.ok for finding in findings)
    assert "sha256 matched" in findings[0].detail


def test_ipa_assets_report_a_checksum_mismatch_and_an_unpinned_asset():
    digest = "a" * 64
    findings = metal3_readiness.check_ipa_assets(
        lambda _url: {"status": 200, "size_bytes": 1, "sha256": digest},
        kernel_url="https://ironic.example.test/ipa.kernel",
        kernel_sha256="c" * 64,
        initramfs_url="https://ironic.example.test/ipa.initramfs",
    )
    assert not findings[0].ok and "expected" in findings[0].detail
    assert findings[1].ok and "unpinned" in findings[1].detail


def test_ipa_assets_fail_on_http_errors_and_missing_configuration():
    assert not metal3_readiness.check_ipa_assets(
        lambda _url: {"status": 404, "size_bytes": 0, "sha256": ""},
        kernel_url="https://ironic.example.test/ipa.kernel",
    )[0].ok
    assert not metal3_readiness.check_ipa_assets(lambda _url: None)[0].ok
