# KubeVirt offline manifests

`operator.yaml` and `kubevirt-cr.yaml` are the published KubeVirt
`v1.4.0` release assets:

- Source: `https://github.com/kubevirt/kubevirt/releases/download/v1.4.0/`
- License: Apache-2.0
- `operator.yaml` SHA256: `0321f29492bbbb94463eb70a9c2406fbd6171c32aa957ed9e7b5765d70783a19`
- `kubevirt-cr.yaml` SHA256: `e4707e1a7e23940fbbcbf66b4bd12cdec72cd27bca442c8b2ed6213eb362a708`
- Namespace: `kubevirt`
- Operator Deployment: `virt-operator`
- Custom resource: `kubevirt.kubevirt.io/kubevirt`

`target.network.apply` deploys these manifests with server-side apply,
waits for `crd/kubevirt.kubevirt.io` to become `Established`, waits for
`virt-operator` to report ready replicas, applies the `KubeVirt` CR and waits
for `status.phase: Deployed`. KubeVirt is therefore part of the Metal3 target
stack, just like the SR-IOV operator. A caller that intentionally wants a
cluster without virtualization passes `{"kubevirt": {"enabled": false}}`.
