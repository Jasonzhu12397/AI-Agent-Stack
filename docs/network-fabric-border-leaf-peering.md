# Border Leaf Customer PE BGP Architecture

## Decision

Border Leaf is the Layer-3 demarcation between the customer/provider edge and the data-center fabric. Customer-facing BGP configuration is owned and rendered on Border Leaf devices only. Customer PE routers are external peers, not managed fabric switches, unless a separate explicit customer-device integration is approved.

The platform must not place customer PE neighbors on Spine or Access Leaf devices. Spine/Leaf BGP, when used by the selected fabric topology, is a separate underlay or overlay routing domain and must not inherit customer-facing peer groups or route policies.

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
