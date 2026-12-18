# Network Fabric offline bundle

This directory is the offline input for the `Network Fabric` addon installed by
`apps/target_agent/network_fabric.py`.

Files:

- `metallb-frr-k8s.yaml` — MetalLB v0.14.9 (CRDs, controller, speaker, webhook).
- `frr-k8s.yaml` — FRR-K8s v0.0.21 plus FRR 10.4.1 and kube-rbac-proxy.
- `ingress-nginx.yaml` — ingress-nginx controller v1.12.1 (bare-metal provider).
- `lock.json` — pinned versions, SHA256 and image list.

The Target Agent verifies each manifest against `lock.json`, applies it with
server-side apply, then applies `IPAddressPool`, `BFDProfile`, `BGPPeer`
and `BGPAdvertisement` objects from the validated `NetworkFabric` contract.
MetalLB generates its own per-node `FRRConfiguration` from the BGPPeer
resources; the Target Agent reads the FRR-K8s `BGPSessionState` objects to
verify the actual sessions.
MetalLB and FRR are never installed by the Metal3 bootstrap path and never
replace the Kubernetes API VIP, which stays on external HA/control-plane.
