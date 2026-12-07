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
