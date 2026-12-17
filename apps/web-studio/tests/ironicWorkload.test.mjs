import test from "node:test";
import assert from "node:assert/strict";
import {
  buildIronicWorkload,
  ironicWorkloadConfigured,
  ironicWorkloadTemplate,
} from "../src/domain/ironicWorkload.ts";

const complete = {
  enabled: true,
  credentialsName: "ironic-auth",
  version: "37.0",
  ironicImage: "registry.local/ironic:37.0",
  ramdiskDownloaderImage: "registry.local/ipa-downloader:latest",
  keepalivedImage: "registry.local/keepalived:2.2.4",
  interfaceName: "eno2",
  ipAddress: "10.130.60.84",
};

test("disabled Ironic workload contributes no cluster spec", () => {
  const result = buildIronicWorkload({ ...complete, enabled: false });
  assert.equal(result.spec, null);
  assert.deepEqual(result.missing, []);
});

test("complete Ironic workload renders the platform contract", () => {
  const result = buildIronicWorkload(complete);
  assert.deepEqual(result.missing, []);
  assert.deepEqual(result.spec, {
    api_credentials_name: "ironic-auth",
    version: "37.0",
    images: {
      ironic: "registry.local/ironic:37.0",
      deploy_ramdisk_downloader: "registry.local/ipa-downloader:latest",
      keepalived: "registry.local/keepalived:2.2.4",
    },
    networking: {
      interface: "eno2",
      ip_address: "10.130.60.84",
    },
  });
});

test("incomplete Ironic workload names every missing field", () => {
  const result = buildIronicWorkload({
    ...complete,
    credentialsName: "  ",
    keepalivedImage: "",
    ipAddress: "",
  });
  assert.equal(result.spec, null);
  assert.deepEqual(result.missing, [
    "API credentials name",
    "Keepalived image",
    "Provisioning IP address",
  ]);
});

test("deployment spec detection distinguishes configured from missing", () => {
  assert.equal(ironicWorkloadConfigured({}), false);
  assert.equal(ironicWorkloadConfigured({ ironic: "registry.local/ironic:37.0" }), false);
  assert.equal(ironicWorkloadConfigured(null), false);
  assert.equal(ironicWorkloadConfigured({ ironic: { version: "37.0" } }), true);
});

test("template renders the exact payload or names what is missing", () => {
  assert.equal(ironicWorkloadTemplate({ ...complete, enabled: false }), "");
  assert.equal(
    JSON.parse(ironicWorkloadTemplate(complete)).ironic.networking.interface,
    "eno2",
  );
  assert.equal(
    ironicWorkloadTemplate({ ...complete, keepalivedImage: "" }),
    "Missing: Keepalived image",
  );
});


test("Ironic DHCP range config is rendered separately from EPH addressing", () => {
  const result = buildIronicWorkload({
    ...complete,
    dhcpNetworkCidr: "10.130.60.0/24",
    dhcpRangeBegin: "10.130.60.100",
    dhcpRangeEnd: "10.130.60.180",
    dhcpGatewayAddress: "10.130.60.1",
    dhcpServeDns: true,
  });
  assert.deepEqual(result.spec.networking.dhcp, {
    network_cidr: "10.130.60.0/24",
    range_begin: "10.130.60.100",
    range_end: "10.130.60.180",
    gateway_address: "10.130.60.1",
    serve_dns: true,
  });
  assert.equal(result.spec.networking.ip_address, complete.ipAddress);
});

test("partial DHCP ranges and DHCP plus HA are rejected in the UI builder", () => {
  const partial = buildIronicWorkload({
    ...complete,
    dhcpNetworkCidr: "10.130.60.0/24",
  });
  assert.equal(partial.spec, null);
  assert.deepEqual(partial.missing, ["PXE DHCP range start", "PXE DHCP range end"]);

  const ha = buildIronicWorkload({
    ...complete,
    highAvailability: true,
    dhcpNetworkCidr: "10.130.60.0/24",
    dhcpRangeBegin: "10.130.60.100",
    dhcpRangeEnd: "10.130.60.180",
  });
  assert.equal(ha.spec, null);
  assert.deepEqual(ha.missing, ["Ironic DHCP cannot be combined with high availability"]);
});


test("Ironic DHCP rejects simultaneous DNS address and built-in DNS", () => {
  const result = buildIronicWorkload({
    ...complete,
    dhcpNetworkCidr: "10.130.60.0/24",
    dhcpRangeBegin: "10.130.60.100",
    dhcpRangeEnd: "10.130.60.180",
    dhcpDnsAddress: "10.130.60.1",
    dhcpServeDns: true,
  });
  assert.equal(result.spec, null);
  assert.deepEqual(result.missing, [
    "Choose either DHCP DNS address or Serve DNS, not both",
  ]);
});
