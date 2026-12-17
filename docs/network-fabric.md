# Network Fabric addon (MetalLB + FRR)

Network Fabric is platform infrastructure, on the same level as Rook-Ceph. It
is not part of the Metal3 bootstrap path and is not a static console page.

- MetalLB allocates and advertises Kubernetes Service VIPs.
- FRR-K8s runs the BGP sessions, BFD and route policy.
- `external_data`, `ovs_dpdk` and `roce_v2` remain separate data planes with
  separate interfaces, VRFs and VIP pools. They share BGP lifecycle management,
  not a single routing domain.
- MetalLB publishes Service VIPs only. It does not replace Multus Pod prefix
  routing, cluster egress NAT, the Kubernetes API VIP or Registry bootstrap.

## Contract

`packages/agent_contracts/network_fabric.py` validates both ends of the BGP
peering before anything is applied:

- K8s Local ASN must equal the switch neighbour's `peer_asn`.
- K8s `peer_asn` must equal the switch's Local ASN.
- K8s `local_ip` must equal the switch neighbour's `peer_ip`, and
  K8s `peer_ip` must equal the switch neighbour's `local_ip`.
- Router IDs must differ; peer and local addresses must sit inside the plane
  CIDR; VIP pools must not overlap a plane subnet or another pool.
- `ovs_dpdk` must expose a Linux-reachable `service_interface` because its data
  NIC is owned by `vfio-pci` and cannot carry a normal BGP socket.
- `roce_v2` refuses Service VIP advertisement unless explicitly allowed.
- The Kubernetes API VIP must use `external_ha` or `control_plane`, never
  MetalLB.

The contract renders `IPAddressPool`, `BGPAdvertisement` and one
`FRRConfiguration`, plus switch-side BGP text for `sonic`, `cumulus`, `frr`,
`cisco_ios` and `cisco_ios_xr`.

`switch_bgp.management` is optional for plan-only rendering and required before
the switch can be contacted. It declares the SSH host, port, username,
credential reference, optional private-key reference, pinned host-key SHA-256,
privilege mode (`sudo -n` or direct) and timeouts. The payload never contains a
literal password or key; references are limited to `env:NAME` or `file:/path`.

The Rust API validates the same document when `network_fabric` is part of a
cluster create spec, so a malformed two-sided peering is rejected before a
deployment row is written.

## Target Agent execution

Commands:

- `target.network.fabric.plan` — read-only; validates, renders objects and the
  switch configuration, returns a plan hash, never touches the cluster.
- `target.network.fabric.apply` — requires `change_approval_id`; applies the
  vendored offline manifests, waits for MetalLB/FRR rollout, applies the CRs,
  then reads back `ipaddresspools`, `bgpadvertisements`, `frrconfigurations`
  and live `show bgp summary json` sessions.
- `target.network.fabric.status` — readback for a given `deployment_id`; also
  probes TCP/179 on each configured peer and reports `bgp_preflight`.
- `target.network.fabric.switch.apply` — requires `change_approval_id`; logs in
  over SSH with a pinned host key, applies the rendered switch configuration,
  persists it, and reads back the BGP sessions.
- `target.network.fabric.switch.status` — logs in over SSH and reads the switch
  BGP summary without changing configuration.

The deployment gate stays closed until the addon objects exist **and** every
configured peer is `Established`. `bgp_missing_peers` lists the peers that are
not up; `restart_required`-style shortcuts are not turned into fake success.
The TCP/179 preflight is an additional observation: it proves reachability but
does not replace a session in `Established` state.

## Central status query

`GET /api/v1/tenants/{tenant_id}/projects/{project_id}/network-fabric/deployments/{deployment_id}/`

Returns the newest Kubernetes-side and switch-side command per node for that
deployment, tenant-scoped and project-scoped. Each node has a `fabric` object
(gate, addon readiness, BGP sessions, missing peers, TCP/179 preflight, plan
hash, approval id) and a `switch_bgp` object (vendor, verified flag, switch
sessions, missing peers, config hash). The Studio panel uses this endpoint for
**Refresh by deployment ID** instead of fanning out one status command to
every Target Agent.

## Offline bundle

`deploy/offline/addons/network-fabric/` contains:

- `metallb-native.yaml` (v0.14.9)
- `frr-k8s.yaml` (v0.0.21, FRR 10.4.1)
- `ingress-nginx.yaml` (v1.12.1, bare-metal provider)
- `lock.json` with pinned versions, SHA-256 and image references

The Target Agent verifies every manifest against `lock.json` before server-side
apply. A missing or modified bundle fails with
`NETWORK_FABRIC_ADDON_MANIFESTS_MISSING` or `*_MANIFEST_SHA256_MISMATCH`; it
never installs from the network.

## Known limits

- The SSH executor covers BGP only. SONiC, Cumulus and FRR use `vtysh`; Cisco
  IOS and IOS XR use interactive CLI commands. PFC/ECN/QoS, VLAN and ACL
  changes still need vendor-specific controllers and are not applied here.
- Switch credentials must be provisioned out of band as environment variables
  or files. The API stores references, never secrets.
- BGP 179 reachability is probed by `status`/`execute`, but VLAN/MTU/VRF
  consistency and Prefix/Route policy are still validated from the contract,
  not read from the host interfaces before apply.
- No physical hardware acceptance has been run for OVS-DPDK, HugePages, RoCE
  PFC or VFIO IOMMU groups.
- No physical switch or vendor emulator was available for the SSH executor.
  The transport, command sequence, credential resolution and session parsing
  are covered by unit tests with an injected SSH client; prompt behaviour on a
  real Cisco IOS/IOS XR device still needs a lab run.
- `host_key_sha256` is the SHA-256 of the SSH server key blob (64 hex digits),
  not the OpenSSH `SHA256:...` display string.
