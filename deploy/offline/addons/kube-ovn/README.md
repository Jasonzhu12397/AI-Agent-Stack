# Kube-OVN offline manifest

`install.yaml` is rendered from the upstream Kube-OVN `v1.13.0` installer
(`dist/images/install.sh`) with the default Geneve datapath, service LB,
network policy, EIP/SNAT and VPC NAT gateway enabled. The per-cluster pieces are
left for the Target Agent to fill at install time:

- `NODE_IPS` is `__KUBE_OVN_NODE_IPS__` and is replaced with the InternalIP of
  the control-plane nodes read from the live cluster.
- Control-plane nodes are labelled `kube-ovn/role=master`, matching the
  upstream installer, before workloads are applied.

- Source: `https://github.com/kubeovn/kube-ovn/tree/v1.13.0/dist/images`
- License: Apache-2.0
- SHA256 of `install.yaml`: `5902cd982045ca6ac6c37b167da3a6b773393e302ff73ad5086b568bed8e67c4`
- Namespace: `kube-system`
- Core CRDs: `vpcs.kubeovn.io`, `subnets.kubeovn.io`, `ips.kubeovn.io`
- Workloads: `ovn-central`, `kube-ovn-controller`, `ovs-ovn`, `kube-ovn-cni`

`target.network.apply` deploys this addon by default, and
`target.kubeovn.deploy` exposes the same installer with approval. A caller
opts out with `{"kube_ovn": {"enabled": false}}`.

## Overlay tunnel type

The vendored manifest uses Geneve, the Kube-OVN default. Set
`{"kube_ovn": {"enabled": true, "tunnel_type": "vxlan"}}` to switch the
overlay to VXLAN; `KUBE_OVN_TUNNEL_TYPE=vxlan` provides the same default for
the Target Agent process. The installer rewrites `TUNNEL_TYPE` on `ovs-ovn`
and `--network-type` on both the controller and CNI server, so the control and
data planes agree. VXLAN is a valid OVN tunnel for the KubeVirt OVN subnet
interface; it caps OVN datapaths at 4096 and does not support `inport`-based
ACLs, while Geneve remains the recommended default for larger VPC counts.

VPC and subnet creation is exposed in the Metal3 Kube-OVN console. A subnet
created with provider `ovn` gets a Kube-OVN NetworkAttachmentDefinition that a
KubeVirt VM can attach by subnet name.

For KubeVirt, create a **VM network** in the same namespace as the VM. The
Target Agent applies a `NetworkAttachmentDefinition` named `<name>` with
`provider: <name>.<namespace>.ovn` and a `Subnet` carrying the same provider, so
the NAD can allocate an overlay address instead of merely naming an existing
subnet. `target.kubeovn.create_attachment` is the corresponding approval-gated
action. The VM's `multus.networkName` is the NAD name, not the Kube-OVN subnet
name. KubeVirt resolves the NAD in the VM namespace.
