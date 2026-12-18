# Border Leaf Customer PE BGP Architecture

## Decision

Border Leaf is the Layer-3 demarcation between the customer/provider edge and the data-center fabric. Customer-facing BGP configuration is owned and rendered on Border Leaf devices only. Customer PE routers are external peers, not managed fabric switches, unless a separate explicit customer-device integration is approved.

The platform must not place customer PE neighbors on Spine or Access Leaf devices. Spine/Leaf BGP, when used by the selected fabric topology, is a separate underlay or overlay routing domain and must not inherit customer-facing peer groups or route policies.

# Fabric Routing Architecture: iBGP Core, Worker eBGP and Customer Edge

## Default routing design

A newly onboarded managed switch is enrolled into the fabric routing domain by default. The default fabric protocol is iBGP with one fabric-wide private ASN (or an explicitly declared ASN per routing domain where multi-AS designs are required). Spine, Leaf and Border Leaf are all members of this internal routing domain.

The default scalable topology is **Spine Route Reflectors (RRs) with Leaf and Border Leaf RR clients**, not a full-mesh iBGP session between every switch:

- Every Spine participates as an RR. For resilience, use at least two Spines/RRs where the physical design permits.
- Every Leaf and Border Leaf establishes iBGP to the configured RR set using stable loopback addresses.
- Border Leafs are both iBGP members of the fabric and eBGP edge routers. These are separate BGP neighbor groups, address families and route policies.
- A new switch must be assigned a stable device ID, role, loopback/router ID, fabric ASN, RR membership, management credentials and link topology before it is eligible for configuration.
- The controller generates iBGP peer groups and neighbor sessions from the topology. Operators may override the default only through an explicit topology mode and reviewed change.
- The physical underlay must already provide IP reachability between the loopbacks (static routing, IGP or another explicitly selected underlay). iBGP does not replace underlay reachability.
- Use unique router IDs per switch. The fabric ASN is shared by iBGP members in the same routing domain. Do not silently infer iBGP from a role name or reuse the Kubernetes worker ASN.

A full-mesh iBGP mode may be supported for small fabrics, but it is not the default. If there is only one Spine, the controller must warn that the RR layer has no control-plane redundancy.

## Three BGP domains and ownership

| Domain | Endpoints | Protocol | Configuration owner | Purpose |
| --- | --- | --- | --- | --- |
| Fabric core | Spine RR ↔ Leaf / Border Leaf | iBGP | Fabric Controller / switch agents | Distribute approved fabric and external routes inside the switch fabric |
| Kubernetes edge | Each eligible Worker FRR-K8s instance ↔ Border Leaf | eBGP | MetalLB + FRR-K8s CRDs, reconciled by Kubernetes controllers | Advertise only approved Service VIPs and receive only approved worker routes |
| Customer/DC edge | Border Leaf ↔ Customer PE Router or DC Gateway | eBGP | Fabric Controller / Border Leaf switch agent | Exchange approved customer/DC prefixes |

These are three independent session classes: `fabric_ibgp`, `workload_ebgp` and `customer_edge_ebgp`. They must have separate peer groups, policy namespaces, telemetry and deployment revisions. A session from one domain must never be copied into another domain's device payload.

The Border Leaf is the policy boundary between the Kubernetes edge and the customer/DC edge. Customer PE and DC Gateway BGP neighbors are configured only on Border Leafs. They are never configured on Spine or ordinary Leaf devices.

## Kubernetes worker FRR-K8s placement and control

- MetalLB Speaker runs on each node selected for service advertisement. The FRR-K8s daemon is deployed as a DaemonSet on the nodes where FRR-K8s is required; each daemon pod embeds its own FRR instance.
- Each eligible Worker therefore has a local FRR instance and its own eBGP session(s) to the selected Border Leaf(s), sourced from the worker's `bond-data` address. A worker may peer with both Border Leafs for redundancy.
- MetalLB consumes `BGPPeer`, `BGPAdvertisement` and Service state. In FRR-K8s mode, MetalLB generates a node-scoped `FRRConfiguration` for each node where a Speaker runs. FRR-K8s merges this with compatible user/controller `FRRConfiguration` resources and reports per-node observed state.
- The FRR-K8s DaemonSet is the per-node protocol data plane. The MetalLB controller, FRR-K8s operator/controller components and the platform's Fabric Controller are control-plane workloads; they are not a single process that must run only on the Kubernetes Master. Use normal Kubernetes scheduling, leader election/HA and node selectors/affinity. Do not pin the entire BGP control plane to one master unless an explicit operational constraint requires it.
- The platform's Fabric Controller owns desired topology and policy. It writes Kubernetes CRDs through the Kubernetes API; it must not SSH into Workers to create a second, competing FRR configuration. MetalLB owns its generated configuration; other actors may add only compatible FRR-K8s configuration resources.
- Worker FRR-K8s must use `bond-data` / `external_data`. It must not establish service BGP over `bond-control`, `bond-dpdk` or `bond-roce`. Ordinary Linux OVS may share the business path; DPDK and RoCE remain separate.
- Do not advertise Pod CIDRs, node-management routes, cluster-internal service ranges or arbitrary host routes to customers by default. Service VIPs are advertised only when selected by MetalLB BGPAdvertisement and allowed by the Border Leaf import policy.

FRR-K8s is a DaemonSet with an FRR instance per participating node; MetalLB creates node-scoped FRRConfiguration resources for nodes with Speakers. The control components are not equivalent to a single FRR process on the Kubernetes Master. See the upstream behavior references: MetalLB BGP concepts and FRR-K8s integration.

## Route publication workflow (ordered)

1. **Inventory and topology** — onboard Spine, Leaf and Border Leaf devices; collect NOS/version, management trust, loopbacks, fabric ASN, links, VLANs/VRFs and role. External PE/DC Gateway records remain unmanaged peer endpoints unless separately authorized.
2. **Fabric iBGP bootstrap** — validate underlay loopback reachability, unique router IDs, common fabric ASN, RR cluster IDs, RR-client membership and address-family compatibility. Render and apply Spine RR configuration first, then Leaf and Border Leaf clients. Read back all expected iBGP sessions before proceeding.
3. **Worker eBGP onboarding** — deploy/verify MetalLB and FRR-K8s on eligible Workers; generate per-node `BGPPeer` and `BGPAdvertisement` resources for Border Leaf peers. Apply to one canary Worker first, then the remaining eligible Workers. Verify each FRR-K8s node state and BGP Established state.
4. **Service route validation** — advertise only the approved Service VIP prefixes from Worker FRR-K8s to Border Leaf. Border Leaf import policy for workload peers must be explicit and prefix-limited. Verify received prefixes and next-hop reachability before external export.
5. **Customer/DC eBGP onboarding** — configure Customer PE or DC Gateway sessions on Border Leafs only. Apply import/export policy, prefix lists, communities, local preference/MED, max-prefix, BFD and graceful-restart settings. Start with one peer/one Border Leaf and retain an alternate path when redundant.
6. **Controlled route propagation** — Border Leaf exports only approved workload Service VIPs and approved fabric/customer routes to the external peer. The Border Leaf distributes approved customer/DC routes into fabric iBGP through the RR layer. Leaf/Spine do not originate customer-facing eBGP sessions. Worker FRR-K8s receives external routes only if a separate explicit workload import policy requests them.
7. **End-to-end verification** — verify session state, accepted/rejected prefix counts, advertised/received routes, route origin, next hop, communities, best path and reachability at Worker, Border Leaf, Spine RR and external peer. A successful CLI command is not sufficient.
8. **Promotion and rollback** — after canary verification, roll out to the next device cohort. Stop on the first failed read-back, preserve the last known-good revision and rollback snapshot, and do not withdraw a working path until an alternate path is verified.

## Route policy and loop prevention

- Use explicit default-deny import/export policies at all three boundaries.
- Tag routes by origin/domain with communities (for example, worker-service, customer, dc-internal and fabric-infrastructure); define which communities may cross each boundary.
- Prevent customer-learned routes from being re-advertised back to the same customer or another customer without an explicit transit policy.
- Prevent Service VIPs from being exported to a customer unless an explicit service-publication policy allows them.
- Apply max-prefix and prefix-length filters to every eBGP session; configure BFD and graceful restart only where supported by the NOS and peer.
- Keep control/management routes, DPDK transport routes and RoCE fabric routes out of the service/customer route domain unless separately modeled and approved.
- Use a separate VRF and routing policy for each tenant/customer where isolation is required. Never assume that a shared fabric ASN implies shared routing policy.

## Resource model additions

The Fabric model must explicitly represent:
- `fabric_asn`, `underlay_mode`, `ibgp_mode`, RR devices, RR cluster IDs and RR-client membership.
- Per-switch loopback/router ID, role, fabric ASN, RR peers and fabric address families.
- Per-worker FRR-K8s eligibility, node selector, `bond-data` address, local ASN, Border Leaf peer set and advertised service address families.
- `fabric_ibgp`, `workload_ebgp` and `customer_edge_ebgp` session classes with separate peer-group and route-policy references.
- Route origin communities, import/export policy, max-prefix, BFD/GR capability, observed session state and prefix counters.
- A deployment graph with dependencies: RR/core first → worker-to-Border-Leaf sessions → Border Leaf-to-customer/DC sessions → route export promotion.

## Implementation boundary

The current repository contains a workload BGP contract for MetalLB/FRR-K8s and switch BGP fleet execution primitives. It does not yet implement this complete three-domain topology controller, automatic RR membership, per-worker-to-each-Border-Leaf session generation, route-origin community policy, or end-to-end route propagation verification. These are required implementation items, not completed features. Existing customer-edge contract validation is an initial isolated slice and must be extended to the three-domain model without changing the meaning of existing `routing.bgp.peers`.

## Device domains

| Domain | Resource | Ownership | BGP responsibility |
| --- | --- | --- | --- |
| Customer network | Customer PE | Customer/operator | Remote side of eBGP |
| Fabric edge | Border Leaf | Data-center operator | All customer-facing eBGP sessions and policies |
| Fabric core | Spine | Data-center operator | Fabric underlay/overlay only |
| Fabric access | Leaf | Data-center operator | Fabric underlay/overlay only |
| Workload | Compute/GPU nodes | Platform | Host/FRR-K8s sessions only where explicitly designed |

Customer PE records are peer endpoints and service metadata. They do not carry platform credentials, executable transport settings, or a switch deployment target by default.

## Border Leaf responsibilities

Each Border Leaf is an independently managed BGP configuration target with:

- Local ASN and unique router ID.
- Customer PE peer endpoints, remote ASN, peer description and enabled state.
- Per-peer VRF/routing domain and IPv4/IPv6 address-family configuration.
- Reusable customer-facing BGP peer groups (timers, BFD, password secret reference, graceful restart and capability settings).
- Inbound and outbound route policy references.
- Prefix lists, route maps/policy statements, communities, local preference, MED and maximum-prefix limits.
- BGP session state, received/advertised prefix counters and last error.
- Rendered configuration, pre-change diff, approval, apply result and post-change read-back.

A peer group is scoped to one Border Leaf and one routing domain. Reuse across Border Leafs is by policy template, not by sharing device-local session state, router IDs, local addresses or secrets.

## Redundancy

For dual Border Leaf designs, configure each Border Leaf independently:

- BL-01 has its own local address, router ID and customer PE neighbor session.
- BL-02 has its own local address, router ID and customer PE neighbor session.
- A Customer PE may peer with one or both Border Leafs.
- The same customer PE may therefore appear as two distinct BGP sessions, one per Border Leaf.
- Route policy and prefix limits are explicitly attached per session; no implicit policy inheritance is allowed.

The topology model must represent physical/logical links between each customer PE and Border Leaf, including local/remote port, VLAN/subinterface, L3 address, MTU, VRF and link state. The model must support single-homed and dual-homed PE connectivity without assuming a particular vendor or routing protocol.

## Separate routing domains

The controller distinguishes these session classes:

1. customer_edge: Customer PE <-> Border Leaf. eBGP configuration is rendered only to the Border Leaf.
2. fabric_underlay: Border Leaf/Spine/Leaf fabric routing. Rendered only to the participating fabric switches according to the topology plan.
3. workload_service: MetalLB/FRR-K8s service advertisement and node-to-edge routing. Remains bound to bond-data (external_data) and must not use bond-dpdk or bond-roce.

The current Kubernetes routing.bgp.peers contract is for workload/service sessions. It must not be overloaded to represent customer PE sessions. Customer PE sessions require their own first-class resource and API.

## Desired resource model

- Fabric: site, tenant/project, topology mode and desired revision.
- FabricSwitch: managed switch inventory; roles border_leaf, spine, leaf, and optional gateway roles.
- CustomerPeer: external peer identity, ASN, endpoint address, owner/contact metadata and lifecycle state. No management credentials by default.
- FabricLink: endpoints, ports, LAG, VLAN/subinterface, MTU, L3 addressing and routing-domain association.
- CustomerBGPPeer: Border Leaf reference, CustomerPeer reference, local and remote addresses, remote ASN, VRF, address families, peer-group and route policy references.
- BGPPolicyTemplate: reusable peer-group and import/export policy template.
- FabricDeploymentRevision: immutable desired config, per-device diff, approval, execution and read-back evidence.

## Deployment and safety gates

1. Validate that every customer_edge session targets a border_leaf.
2. Reject customer PE sessions assigned to Spine, Leaf, Gateway or workload agents.
3. Validate ASN symmetry, local/remote address pairing, address-family compatibility, VRF existence and link/VLAN association.
4. Require explicit import and export policy. Default-deny routes unless an operator explicitly selects a policy.
5. Require maximum-prefix limits and reject unsafe unrestricted route imports.
6. Validate unique router IDs and local addresses per routing domain.
7. Render a per-Border-Leaf plan and diff; never mix customer-edge sessions into fabric-underlay device payloads.
8. Require change approval before applying configuration.
9. Apply one Border Leaf at a time or in an explicitly approved redundancy sequence; preserve at least one healthy customer path where possible.
10. Read back BGP session state and route counters. Command success alone is not deployment success.
11. On failure, stop dependent operations, retain partial evidence and expose rollback instructions. Do not automatically withdraw working routes without a verified rollback plan.

## UI information architecture

- Fabric Overview: topology, health and routing-domain summary.
- Switch Inventory: managed Border Leaf, Spine and Leaf inventory.
- Customer Connectivity: external Customer PE inventory and PE-to-Border-Leaf link mapping.
- Border Leaf BGP: per-device customer peers, peer groups, VRFs, AFI/SAFI, import/export policies and session telemetry.
- Fabric Underlay: separate Spine/Leaf BGP and topology configuration.
- Route Policy: prefix lists, communities, route maps/policy statements and maximum-prefix limits.
- Change Center: diff, approval, staged deployment, read-back and rollback.
- Observability: session state, prefixes received/advertised, link health and route-policy counters.

## Compatibility and migration

Existing switch_bgp.devices[].neighbors and Kubernetes routing.bgp.peers are the existing workload/service BGP contract. They must not silently become customer PE sessions. Introduce explicit session classes and customer-peer resources with versioned API schemas. Existing payloads keep their current meaning until migrated. The UI must label the current peer editor as workload/service peering and provide a separate Customer PE workflow.

## Implementation status

Implementation progress (2026-12-18): the shared Python NetworkFabric plan now accepts a separate `customer_edge` object, resolves its target against `switch_bgp.devices`, rejects non-Border-Leaf targets and workload-peer address collisions, and keeps customer peers out of MetalLB manifest rendering. A fail-closed FRR-style renderer requires explicit import/export policy and maximum-prefix. The Rust NetworkFabric validator independently checks the managed Border Leaf target, ASN/address/policy/maximum-prefix fields and workload-peer separation. Python and Rust unit tests have been added for the new contract. These tests have not yet been executed in this development session. This is contract/validation progress, not a completed deployment loop: Target Agent device-specific apply/read-back/rollback, Rust API CRUD and revision lifecycle, dedicated Studio Customer Connectivity UI, topology/link modeling, vendor-specific adapters and hardware acceptance remain outstanding. Do not mark Customer PE deployment as production-ready until those layers and CI are verified.


## Dedicated switch internal network and Calico iBGP declaration

The product must provision a dedicated `fabric_underlay` network for
switch-to-switch connectivity. This network is mandatory for a routed
Spine/Leaf fabric and is not allowed to reuse or borrow any existing network,
subnet, VLAN, VRF or address pool. In particular, it must never reuse
`bond-control`, `bond-data`, `bond-dpdk`, `bond-roce`, Calico Pod/Service
CIDRs, MetalLB VIP pools, API/registry VIPs, customer prefixes or management
networks.

Use dedicated routed point-to-point prefixes for Spine–Leaf and
Leaf–Border-Leaf links, and a separate dedicated loopback pool for switch
router IDs. The Fabric Controller must own allocation and overlap checks.
The underlay supplies loopback reachability; switch fabric iBGP then runs
over those loopbacks with Spine Route Reflectors. Fabric links are switch
ports and must not be modeled as host bond interfaces.

Calico is the Kubernetes cluster network in this product. **Every Kubernetes
node, including control-plane and Worker nodes, participates in Calico
node-to-node iBGP.** This is a separate BGP domain from switch fabric iBGP.
For small clusters, Calico node-to-node mesh may be used; for larger clusters,
dedicated Calico route reflectors may be configured, with all other Kubernetes
nodes explicitly modeled as RR clients. Calico's ASN, node identities,
transport addresses, peer topology and route policies are independent of the
switch fabric ASN and switch Spine RR set.

MetalLB/FRR-K8s remains a third, separate service-edge routing function:
per-node FRR-K8s instances advertise selected Service VIPs from
`bond-data` to Border Leaf eBGP peers. It must not replace Calico BGP or be
used to represent Calico node-to-node iBGP. The GUI and APIs must expose
separate pages/resources for Switch Underlay, Switch Fabric iBGP, Calico
Cluster iBGP, Worker Service eBGP and Customer/DC Edge eBGP.

The validation gate must reject overlapping address pools across these
domains, require an explicit Calico BGP identity for every Kubernetes node,
and block a fabric deployment if any switch link is assigned from an existing
network pool. These are product invariants, not optional operator hints.


## Fixed product-reserved Fabric IP plan (mandatory)

The switch fabric internal addressing is a fixed product reservation, not a user-selected or dynamically borrowed network. The product MUST use these exact IPv4 blocks for the default Fabric routing domain:

| Purpose | Fixed prefix | Allocation | Example |
| --- | --- | --- | --- |
| Switch-to-switch routed underlay links | `10.254.0.0/16` | One unique `/31` per point-to-point link | `10.254.0.0/31`, `10.254.0.2/31` |
| Switch loopbacks / iBGP endpoints | `10.255.0.0/16` | One unique `/32` per managed switch | `10.255.0.1/32`, `10.255.0.2/32` |

The Fabric Controller allocates link prefixes deterministically from the reserved underlay block and allocates one stable loopback address per switch from the loopback block. A switch loopback is its iBGP update-source and stable router ID identity; iBGP neighbors are always other fabric switch loopbacks. Physical link interface addresses are used only by the underlay transport and must not be substituted as iBGP neighbor endpoints.

These prefixes are reserved exclusively for switch fabric infrastructure. They MUST NOT be used by or overlap with host bonds, management networks, Kubernetes Calico node/Pod/Service ranges, MetalLB VIP pools, API/registry VIPs, customer/DC prefixes, DPDK or RoCE networks. They MUST NOT be exposed as user-configurable pool fields or silently changed when an overlap is found. If either fixed prefix conflicts with an existing connected, static, or advertised route in the deployment routing inventory, validation fails closed with an address-plan conflict. The operator must resolve the conflict in the external network plan before enabling this Fabric design; the product must not silently select a replacement prefix or reuse another network.

The `/31` point-to-point allocation is for routed switch links (Spine–Leaf and Leaf–Border-Leaf, and any explicitly modeled redundant fabric link). Each allocation records both endpoint switch IDs and ports, both endpoint addresses, prefix, MTU and link state. Loopback allocations are stable across restarts and ordinary topology edits; they are released only through an explicit decommission workflow and deployment revision.

The fixed blocks are an IPv4 product default and must be documented in the UI, API schema, generated plans, validation errors and deployment evidence. Any future support for a different site-wide address plan must be a separately versioned product capability with explicit migration; it is not an implicit per-deployment override.