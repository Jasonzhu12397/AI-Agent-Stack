# Network Fabric addon (MetalLB + FRR)

Network Fabric is platform infrastructure, on the same level as Rook-Ceph. It
is not part of the Metal3 bootstrap path and is not a static console page.

- MetalLB allocates and advertises Kubernetes Service VIPs.
- FRR-K8s runs the BGP sessions, BFD and route policy.
- The host network profile has four independent Bond devices: `bond-control`
  (management/control), `bond-data` (ordinary business data and Linux/OVS),
  optional `bond-dpdk` (dedicated OVS-DPDK/VFIO NIC) and optional `bond-roce`
  (dedicated RoCEv2/RDMA NIC). Control is not a MetalLB/BGP data plane.
- `external_data`, `ovs_dpdk` and `roce_v2` are separate data planes. DPDK and
  RoCE are optional. Ordinary OVS uses `external_data` without requiring DPDK.
  `ovs_dpdk.service_interface` may intentionally share `external_data.interface`
  (normally `bond-data`); it is a Linux-reachable service path, not a fifth NIC.
- The normal business path is `bond-data` with Linux OVS. It does not require
  SR-IOV CNI, VFIO, HugePages or DPDK. SR-IOV is enabled only when a worker
  declares SR-IOV attachments; DPDK postflight/resource checks run only when
  `dpdk_interface` is configured. RoCEv2 remains an independent optional NIC.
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
- `ovs_dpdk` is optional. When enabled, its `interface` is a dedicated DPDK
  data NIC (for example `bond-dpdk`) owned by `vfio-pci`; its Linux-reachable
  `service_interface` (for example `bond-data`) may equal
  `external_data.interface`, but cannot equal the DPDK or RoCE data NIC.
- `roce_v2` is independently optional and uses a dedicated RDMA interface
  (for example `bond-roce`), distinct from both business data and DPDK.
- MetalLB LoadBalancer pools and BGP advertisements belong only to
  `external_data.interface` (`bond-data`). DPDK and RoCE never own Service VIP
  pools or BGP peers. The DPDK Linux service interface may share `bond-data`,
  but the VFIO NIC itself is never used for FRR/BGP.
- The business pool supports `auto_assign`: when true, ordinary
  `type: LoadBalancer` Services receive an address automatically; when false,
  a Service must explicitly request the configured pool/address using MetalLB
  annotations. The generated `IPAddressPool.spec.autoAssign` reflects this
  setting.
- The Kubernetes API VIP must use `external_ha` or `control_plane`, never
  MetalLB.

The contract renders a business `IPAddressPool`, one node-scoped `BGPPeer` per
node-to-gateway session, optional `BFDProfile` resources, and a `BGPAdvertisement`
whose `peers` field references the BGPPeer resource names (not peer IPs).
MetalLB's FRR-K8s backend generates the per-node `FRRConfiguration`; the
Target Agent does not create a competing duplicate neighbor configuration.
Switch-side BGP text is rendered for `sonic`, `cumulus`, `frr`,
`cisco_ios`, `cisco_ios_xr` and `cisco_nxos`.

### BGP Group / Peer model

The switch BGP contract now supports reusable `switch_bgp.peer_groups`.
A group owns the remote ASN, IPv4 address-family selection, keepalive/hold
timers and BFD policy. A switch neighbour references one group by
`peer_group`; the group ASN must match the neighbour remote ASN. Group names
are unique, timers are validated (hold must be at least three times
keepalive), and unsupported address families are rejected instead of being
silently rendered. The Studio editor exposes a BGP Peer Groups table and a
Group member selector, and the Rust API repeats the structural validation
before a deployment is accepted.

Example:

```yaml
switch_bgp:
  local_asn: 65000
  router_id: 10.10.10.1
  vendor: cisco_ios
  peer_groups:
    - name: leaf-to-spine
      peer_asn: 65010
      keepalive_seconds: 3
      hold_seconds: 9
      bfd_enabled: true
      address_families: [ipv4]
  neighbors:
    - name: leaf-01
      plane: external_data
      local_ip: 10.10.10.1
      peer_ip: 10.10.10.11
      peer_asn: 65010
      peer_group: leaf-to-spine
```

The Target Agent now has an ordered multi-switch BGP execution path. A
switch_bgp.devices array carries one inventory record per switch, including
stable device ID, role, vendor/NOS adapter, router ID, management reference and
that device's neighbours. Each device's neighbour names must map to the
Kubernetes-side routing peer list; the fleet executor scopes the two-sided
contract to that device before rendering. The Rust contract and Target Agent both validate the complete inventory and
peer coverage before connecting. The Rust validator reuses the two-sided BGP
contract for each device's assigned peer subset, so a malformed device is
rejected before an accepted deployment spec can be persisted. Devices are
applied in deterministic
order (spine, border leaf, leaf, gateway; deployment_order can override the
default), read back individually, and the batch stops at the first failed or
unverified device. Partial evidence is returned with the failed device and
already-completed devices; a partial batch is never reported as verified.

Every device may use its own transport and sealed credential reference. The
command-claim path opens each root or per-device plugin:// reference only after
checking tenant ownership, then injects the secret into the leased command
payload; persisted command payloads retain references only. Passwords are
never accepted as browser-built command fields. This is an execution primitive,
not yet persistent EFA/XCO inventory or topology discovery. Cisco IOS XR
peer-group execution remains rejected until a dedicated XR adapter is added.

The Studio Fabric Switch Inventory table supports multiple device records,
roles, vendor adapters, router IDs, management endpoints, per-device sealed
password storage and explicit peer assignment. The primary gateway retains the
existing single-switch form for backwards compatibility. Multi-switch apply
uses the fleet command path; one-switch apply continues to use the legacy
single-device executor.

Example multi-switch payload shape:

    switch_bgp:
      enabled: true
      local_asn: 65000
      router_id: 10.10.10.1
      peer_groups:
        - name: leaf-to-spine
          peer_asn: 65010
          keepalive_seconds: 3
          hold_seconds: 9
          bfd_enabled: true
          address_families: [ipv4]
      devices:
        - id: spine-01
          role: spine
          vendor: sonic
          local_asn: 65000
          router_id: 10.10.10.2
          management:
            transport: ssh
            host: 192.0.2.10
            username: automation
            credential_ref: plugin://<sealed-credential-id>
            host_key_sha256: <64-hex-sha256>
          neighbors:
            - name: worker-01-spine-01
              plane: external_data
              local_ip: 10.10.10.2
              peer_ip: 10.10.10.11
              peer_asn: 65010
              peer_group: leaf-to-spine

The devices[].neighbors[].name values must match the corresponding
Kubernetes-side routing.bgp.peers[].name values. A peer may be assigned to
more than one switch for redundant sessions, but every declared Kubernetes
peer must be covered by at least one switch. The primary single-switch fields
remain for backwards compatibility and are not a substitute for per-device
records when a fleet batch is requested.

### Default three-domain BGP workflow

The default fabric routing domain is iBGP. Newly onboarded Spine, Leaf and
Border Leaf switches join the same configured fabric ASN and use unique
loopback router IDs. Spines act as redundant iBGP Route Reflectors; Leaf and
Border Leaf switches are RR clients. The default is not an all-switch
full-mesh. The underlay (static routing, IGP or another explicitly selected
mechanism) must first provide loopback reachability; iBGP does not create its
own transport reachability.

The platform has three separate BGP session classes:

1. `fabric_ibgp`: Spine RR to Leaf/Border Leaf clients, configured by the
   Fabric Controller on switches.
2. `workload_ebgp`: one FRR-K8s instance per eligible Worker, peering from
   `bond-data` to one or more Border Leafs. MetalLB Speakers run on eligible
   nodes and MetalLB generates node-scoped FRRConfiguration resources. The
   FRR-K8s DaemonSet embeds an FRR instance on each participating node.
3. `customer_edge_ebgp`: Border Leaf to Customer PE Router or DC Gateway.
   This session and its customer route policies exist only on Border Leafs.

The Fabric Controller, MetalLB controller and FRR-K8s control components are
Kubernetes control-plane workloads and must not be modeled as one FRR process
running only on a Kubernetes Master. FRR-K8s is a per-node DaemonSet. The
platform controller writes desired Kubernetes resources and switch plans; it
must not compete with MetalLB by writing duplicate node BGP configuration.

Route publication is staged: (a) validate underlay and establish fabric iBGP/RR
sessions; (b) establish Worker-to-Border-Leaf eBGP sessions; (c) validate
Service VIP routes learned by Border Leafs; (d) establish Border-Leaf-to-PE/DC
Gateway eBGP; (e) export only policy-approved prefixes; (f) verify received and
advertised routes end-to-end before promotion. Customer routes are propagated
inside the fabric through iBGP/RRs. Worker service routes reach external peers
only through explicit Border Leaf export policy. Customer routes are not
automatically injected into Workers; that requires a separate explicit
workload import policy.

Use default-deny route policies, origin communities, prefix filters and
max-prefix limits at each eBGP boundary. Do not leak management, DPDK or RoCE
routes into the business/customer route domain. See
`network-fabric-border-leaf-peering.md` for the detailed topology, ownership,
deployment graph and implementation gaps.

### Fabric Controller target architecture

The intended controller is a separate resource/lifecycle layer above this
single-device executor:

- `Fabric`: site, fabric identity, topology mode, underlay ASN plan,
  address pools, routing domains and desired configuration revision.
- `SwitchInventory`: one record per switch with role (spine, leaf, border
  leaf, gateway), vendor, model, NOS version, management endpoint reference,
  credential reference, pinned host key / TLS policy and agent reachability.
- `Link`: local/remote device and port, link role, speed, LAG membership,
  VLAN/VRF and underlay addressing.
- `BGPGroup`: reusable policy and timers, address families, BFD, password
  secret reference, route-policy references and graceful-restart settings.
- `BGPPeer`: group reference, local/remote device, local/remote address,
  remote ASN, interface/VRF and lifecycle state.
- `DeploymentRevision`: immutable rendered plan, per-device diff, approval,
  execution order, per-device result, observed state and rollback snapshot.

Desired lifecycle: discover/inventory -> model topology -> validate addressing
and ASN symmetry -> render per-vendor config -> plan/diff -> approval ->
bounded batch deployment -> read-back -> drift detection -> remediate or
rollback. Spine changes must be staged before dependent leaf changes only when
the topology dependency graph requires it; a failed device halts dependent
batches. The controller must never report success from command exit status
alone: it must compare the observed BGP peer state and relevant route state
with the desired revision.

The current implementation now executes a bounded multi-switch batch from
an explicit switch_bgp.devices payload, but does not yet persist the inventory
or links as first-class tenant/project resources. Topology discovery, automatic
underlay addressing, topology dependency calculation, desired/observed
revision storage, drift reconciliation, per-device config snapshots and
rollback remain follow-on work and must not be represented in the UI as
completed.

Example business LoadBalancer configuration:

```yaml
planes:
  external_data:
    enabled: true
    interface: bond-data
    cidr: 10.10.10.0/24
    service_pool:
      cidr: 10.10.20.0/24
    auto_assign: true
    advertise: true
  ovs_dpdk:
    enabled: false
    interface: bond-dpdk
    service_interface: bond-data
  roce_v2:
    enabled: false
    interface: bond-roce
```

With `auto_assign: true`, a Kubernetes Service with
`spec.type: LoadBalancer` receives a VIP from the business pool without a
per-Service address annotation. With `auto_assign: false`, the pool is
reserved for Services that explicitly select it. The Kubernetes API VIP and
registry bootstrap VIP remain outside MetalLB.

For BGP, configure one peer entry per node-to-gateway session (a node may have
multiple gateway peers). Each entry includes
the node's exact `kubernetes.io/hostname` label value, its `bond-data` IP,
and the DC gateway peer address. The generated MetalLB `BGPPeer` uses a
`nodeSelectors` match so a speaker on one node never tries to source a
different node's IP. The node's BGP router ID is derived from its own
`bond-data` address, avoiding a duplicate cluster-wide router ID. The
matching switch neighbor is linked by peer name.

`switch_bgp.management` is optional for plan-only rendering and required before
the switch can be contacted. `transport` selects `ssh`, `netconf` or `rest`.
SSH declares a pinned host key, username, credential reference, optional
private-key reference and privilege mode (`sudo -n` or direct). NETCONF reuses
the same username/key material, defaults to port 830 and requires a pinned
host key. REST uses Cisco NX-API at `/ins`, defaults to port 443, verifies TLS
unless explicitly disabled and may reference a CA file. The payload never
contains a literal password or key; references are limited to `env:NAME` or
`file:/path`.

The Rust API validates the same document when `network_fabric` is part of a
cluster create spec, so a malformed two-sided peering is rejected before a
deployment row is written.

## Target Agent execution

Commands:

- `target.network.fabric.plan` — read-only; validates, renders objects and the
  switch configuration, returns a plan hash, never touches the cluster.
- `target.network.fabric.apply` — requires `change_approval_id`; applies the
  vendored offline manifests, waits for MetalLB/FRR rollout, applies the CRs,
  then reads back `ipaddresspools`, `bgppeers`, `bfdprofiles`,
  `bgpadvertisements`, MetalLB LoadBalancer Service IPs, FRR-K8s
  `BGPSessionState` resources (including BFD `Up` when enabled) and cluster-scoped `FRRNodeState` running
  configurations. An assigned VIP is not marked advertised until its
  `network <VIP>/32` route appears in a successful FRRNodeState running
  configuration on every configured speaker node. FRR-K8s updates
  BGPSessionState periodically, so the first status read can remain pending
  until the next status refresh.
  For Services using `externalTrafficPolicy: Local`, the gate checks only
  nodes with ready EndpointSlice backends; a service with no local ready
  endpoints is shown as waiting rather than incorrectly requiring every node
  to advertise the VIP.
- `target.network.fabric.status` — readback for a given `deployment_id`; also
  probes TCP/179 on each configured peer and reports `bgp_preflight`.
- `target.network.fabric.switch.apply` — requires `change_approval_id`; applies
  the rendered BGP configuration over the selected transport, persists it
  where the protocol requires an explicit save, and reads back sessions.
- `target.network.fabric.switch.status` — read-only protocol query that reads
  the switch BGP summary without changing configuration.

Transport behaviour:

| Transport | Vendor | Apply | Read-back |
| --- | --- | --- | --- |
| `ssh` | SONiC, Cumulus, FRR | `vtysh -f` plus `write` | `show bgp summary json` |
| `ssh` | Cisco IOS / IOS XR | interactive CLI plus persistence | `show bgp ipv4 unicast summary` |
| `netconf` | Cisco IOS XE | NETCONF `edit-config` with `cli-config-data-block`, then `cisco-ia:save-config` | NETCONF `<get>` with `oper-data-format-text-block` and `exec` |
| `rest` | Cisco NX-OS | NX-API `/ins` CLI with `configure terminal ... end`, including `write memory` | NX-API `show bgp ipv4 unicast summary` |

The deployment gate stays closed until the requested pool, BGPPeer,
BGPAdvertisement and FRR-K8s configuration objects exist **and** every
configured peer reports `Established` through FRR-K8s BGPSessionState. `bgp_missing_peers` lists the peers that are
not up; `restart_required`-style shortcuts are not turned into fake success.
The TCP/179 preflight is an additional observation: it proves reachability but
does not replace a session in `Established` state.

## Central status query

`GET /api/v1/tenants/{tenant_id}/projects/{project_id}/network-fabric/deployments/{deployment_id}/`

Returns the newest Kubernetes-side and switch-side command per node for that
deployment, tenant-scoped and project-scoped. Each node has a `fabric` object
(gate, addon readiness, BGP sessions, missing peers, TCP/179 preflight, plan
hash, approval id) and a `switch_bgp` object (fleet verification, per-switch
inventory/read-back, flattened sessions, missing peers, failed device, config
hash). The Studio panel uses this endpoint for
**Refresh by deployment ID** instead of fanning out one status command to
every Target Agent.

## Offline bundle

`deploy/offline/addons/network-fabric/` contains:

- `metallb-frr-k8s.yaml` (v0.14.9 CRDs/controller/speaker with the speaker explicitly
  configured to use the FRR-K8s backend and the external `frr-k8s-system` namespace)
- `frr-k8s.yaml` (v0.0.21, FRR 10.4.1)
- `ingress-nginx.yaml` (v1.12.1, bare-metal provider)
- `lock.json` with pinned versions, SHA-256 and image references

The Target Agent verifies every manifest against `lock.json` before server-side
apply. A missing or modified bundle fails with
`NETWORK_FABRIC_ADDON_MANIFESTS_MISSING` or `*_MANIFEST_SHA256_MISMATCH`; it
never installs from the network.

## Known limits

- The switch executor covers BGP only. SSH covers SONiC, Cumulus, FRR, Cisco
  IOS and IOS XR; NETCONF covers Cisco IOS XE; REST covers Cisco NX-OS NX-API.
  PFC/ECN/QoS, VLAN and ACL changes still need vendor-specific controllers and
  are not applied here.
- NETCONF uses the Cisco IOS XE CLI-block model and NETCONF operational
  read-back. NX-API REST sends CLI commands to `/ins`; both paths are covered
  by unit tests with injected protocol clients, not by physical hardware.
- Switch credentials must be provisioned out of band as environment variables
  or files. The API stores references, never secrets.
- BGP 179 reachability is probed by `status`/`execute`, but VLAN/MTU/VRF
  consistency and Prefix/Route policy are still validated from the contract,
  not read from the host interfaces before apply.
- No physical hardware acceptance has been run for OVS-DPDK, HugePages, RoCE
  PFC or VFIO IOMMU groups.
- No physical switch or vendor emulator was available for any transport.
  Credential resolution, configuration rendering, protocol envelopes and session
  parsing are covered by unit tests with an injected client; prompt behaviour
  and vendor firmware differences still need a lab run.
- `host_key_sha256` is the SHA-256 of the SSH/NETCONF server key blob (64 hex
  digits), not the OpenSSH `SHA256:...` display string.

## Browser password storage

The Network Fabric panel never puts a plaintext switch password into the
command payload. `Store password` calls
`POST /api/v1/tenants/{tenant_id}/projects/{project_id}/network-fabric/switch-credentials/`
with the password once. The API seals it with the platform key under the
`network-fabric-switch-credential` scope, stores it in
`core_agentplugincredential`, and returns `plugin://<credential_id>`.

The command payload therefore only carries `plugin://<credential_id>` as
`management.credential_ref`. When a Target Agent claims
`target.network.fabric.switch.apply` or
`target.network.fabric.switch.status`, the API checks the credential belongs
to the same tenant, opens the sealed value and injects it into the delivered
payload as `management.password`; the row in `core_agentcommand` still holds
only the reference. `env:` and `file:` references remain supported.

This means the password can be entered once in the UI and reused for SSH,
NETCONF and NX-API REST. It does not remove the need for a lab switch: the
operator still supplies the management address, host key (SSH/NETCONF) and,
for REST, the TLS CA policy.


## Dedicated switch-fabric internal network (non-reusable)

The switch-to-switch fabric transport is a first-class, mandatory network domain
for a routed Spine/Leaf fabric. It is named `fabric_underlay` and is reserved
exclusively for managed fabric infrastructure links and switch loopbacks. It
is not an alias, VLAN, subnet, address pool or VRF carved out of any existing
host/Kubernetes network.

The product must enforce these isolation rules:

- `fabric_underlay` has its own dedicated address pools, link prefixes,
  loopback pool, VRF/routing-domain identity and allocation lifecycle.
- Never allocate or reuse addresses from `bond-control`, `bond-data`,
  `bond-dpdk`, `bond-roce`, Kubernetes Pod CIDRs, Kubernetes Service CIDRs,
  MetalLB VIP pools, API/registry VIPs, customer networks or management VLANs.
- Never attach a fabric-underlay interface to a host bond. It is a switch
  infrastructure link domain managed from switch port/link inventory.
- Prefer routed point-to-point Spine–Leaf and Leaf–Border-Leaf links with
  unique small prefixes, plus stable switch loopbacks from a separate
  fabric-loopback pool. The selected underlay protocol (static routes, IGP,
  or explicitly selected eBGP underlay) provides loopback reachability.
- The fabric underlay and the fabric iBGP overlay are separate concepts:
  underlay links provide transport reachability; iBGP sessions use loopbacks
  and the fabric ASN. Neither uses the Kubernetes Calico ASN or workload BGP
  peer objects.
- The allocator must reject any overlap against all registered existing
  network domains and reject attempts to bind an existing network object to
  `fabric_underlay`. No "reuse existing subnet" or "use existing network"
  option is exposed in the product UI.

Required first-class resources are `FabricUnderlayPool`,
`FabricLoopbackPool`, `FabricLink` and `FabricAddressAllocation`.
Each link records both switch IDs, local/remote ports, link role, LAG,
MTU, point-to-point prefix, local/remote addresses and operational state.
Allocation and deployment are blocked until both endpoints and the dedicated
address assignment are validated. A future migration or renumbering must be
an explicit fabric-underlay change with its own revision and rollback plan.

## Kubernetes Calico node-to-node iBGP domain

The product's Kubernetes networking profile is Calico. All Kubernetes nodes
(control-plane and workers) are members of the Calico BGP routing domain and
must be represented as iBGP speakers in the cluster network model. This is
separate from both switch `fabric_ibgp` and MetalLB/FRR-K8s
`workload_ebgp`.

- The Calico BGP domain has its own cluster ASN, node router IDs/addresses,
  peer topology, route reflectors (if configured), and route policy.
- Default design is Calico node-to-node iBGP. For small clusters, Calico's
  node-to-node mesh may be selected; for larger clusters, use dedicated Calico
  route-reflector nodes and explicitly model all Kubernetes nodes as RR
  clients. Do not confuse Calico RR membership with switch Spine RR membership.
- Every Kubernetes node, including control-plane nodes, must have a Calico
  node BGP identity and an expected iBGP peer/mesh or RR relationship.
  A node missing from the Calico BGP inventory is a validation error unless
  it is explicitly marked as a non-routing/exception node by an approved
  cluster profile.
- Calico BGP must not be silently replaced by FRR-K8s or MetalLB. Calico
  distributes cluster node/Pod routes according to the Calico IPPool and
  BGPConfiguration policy; MetalLB/FRR-K8s advertises selected Service VIPs
  to Border Leafs. They have separate ASN/peer/policy ownership.
- Calico's node transport interface/address must be explicitly selected by
  the cluster network profile and must not be inferred from the MetalLB
  service peer. Keep management, DPDK and RoCE routes out of Calico exports
  unless a separately approved routing policy requires them.
- The controller must verify Calico BGP peer state for every expected node
  relationship and validate advertised/received Pod prefixes before marking
  cluster networking healthy.

The Target Agent currently applies and reads back the Calico BGPConfiguration, per-node Calico Node BGP addresses/labels, and the Route Reflector BGPPeer selectors. This proves desired configuration presence, not that every BGP session has reached Established; session-state verification remains a separate acceptance gate.

The routing domains are therefore explicitly separated:

| Domain | Members | Protocol | Network/address ownership |
| --- | --- | --- | --- |
| Switch underlay | Spine, Leaf, Border Leaf links and loopbacks | Selected underlay transport | Dedicated non-reusable fabric pools |
| Switch fabric control | Spine RR, Leaf and Border Leaf clients | iBGP | Fabric loopbacks and fabric ASN |
| Kubernetes cluster routing | Every Kubernetes control-plane and Worker node | Calico iBGP | Calico node addresses and Calico ASN |
| Kubernetes service edge | Eligible Worker FRR-K8s instances to Border Leafs | eBGP | `bond-data` / `external_data` only |
| Customer/DC edge | Border Leaf to Customer PE/DC Gateway | eBGP | Customer/DC link and VRF allocations |

Do not merge these domains into one generic "BGP peers" list or one shared
address allocator. Each domain has its own schema, pools, ASN, policies,
telemetry and deployment revision.


## Fixed product-reserved Fabric IP plan (mandatory)

The switch fabric internal addressing is a fixed product reservation, not a user-selected or dynamically borrowed network. The product MUST use these exact IPv4 blocks for the default Fabric routing domain:

| Purpose | Fixed prefix | Allocation | Example |
| --- | --- | --- | --- |
| Switch-to-switch routed underlay links | `10.254.0.0/16` | One unique `/31` per point-to-point link | `10.254.0.0/31`, `10.254.0.2/31` |
| Switch loopbacks / iBGP endpoints | `10.255.0.0/16` | One unique `/32` per managed switch | `10.255.0.1/32`, `10.255.0.2/32` |

The Fabric Controller allocates link prefixes deterministically from the reserved underlay block and allocates one stable loopback address per switch from the loopback block. A switch loopback is its iBGP update-source and stable router ID identity; iBGP neighbors are always other fabric switch loopbacks. Physical link interface addresses are used only by the underlay transport and must not be substituted as iBGP neighbor endpoints.

The Target Agent switch executor now requires an explicit physical interface on each endpoint of every /31 link. It configures the routed interface and Loopback0, installs a /32 static route to each directly connected fabric peer loopback through that link's next hop, and then configures iBGP to the peer loopback. Spine devices mark directly attached Leaf and Border Leaf peers as Route Reflector clients. The current adapter implements this static-underlay mode; an IGP or eBGP underlay is not implicitly enabled.

These prefixes are reserved exclusively for switch fabric infrastructure. They MUST NOT be used by or overlap with host bonds, management networks, Kubernetes Calico node/Pod/Service ranges, MetalLB VIP pools, API/registry VIPs, customer/DC prefixes, DPDK or RoCE networks. They MUST NOT be exposed as user-configurable pool fields or silently changed when an overlap is found. If either fixed prefix conflicts with an existing connected, static, or advertised route in the deployment routing inventory, validation fails closed with an address-plan conflict. The operator must resolve the conflict in the external network plan before enabling this Fabric design; the product must not silently select a replacement prefix or reuse another network.

The `/31` point-to-point allocation is for routed switch links (Spine–Leaf and Leaf–Border-Leaf, and any explicitly modeled redundant fabric link). Each allocation records both endpoint switch IDs and ports, both endpoint addresses, prefix, MTU and link state. Loopback allocations are stable across restarts and ordinary topology edits; they are released only through an explicit decommission workflow and deployment revision.

The fixed blocks are an IPv4 product default and must be documented in the UI, API schema, generated plans, validation errors and deployment evidence. Any future support for a different site-wide address plan must be a separately versioned product capability with explicit migration; it is not an implicit per-deployment override.