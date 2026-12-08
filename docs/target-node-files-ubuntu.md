# Target node-files on Ubuntu 24.04

`deploy/node-files/target` is the Target node bundle baked into the
`target-node` image at `/node_files`. It is the Ubuntu 24.04 counterpart of the
Target appliance scripts listed in the reference MobaXterm session, not a copy
of them.

## Boundaries

- Ubuntu 24.04 LTS only. No `zypper`, YaST, SUSE CA paths or `wicked`.
- No `nodeagent~uds` FlexVolume and no `/usr/libexec/kubernetes/kubelet-plugins`.
- No `kubeadm init` and no `kubeadm join`. CAPI/cloud-init owns the join; the
  bundle prepares the host and waits for `/etc/kubernetes/kubelet.conf`.
- No netplan rewrite. The NoCloud seed and netplan own addresses; the bundle
  validates the default route and records the management interface and
  advertise addresses for kubelet.
- No runtime download. Every stage is in the image and pinned by SHA-256.

## Stages

| Phase | Script | Effect |
| --- | --- | --- |
| preinit | `preinit.sh` | swap off, modules, sysctls, chrony |
| prekubeadm | `configure-network.sh` | validate route, persist interface and IPs |
| prekubeadm | `configure-registry.sh` | containerd `certs.d` when a registry exists |
| prekubeadm | `configure-runtime.sh` | containerd, crictl, kubelet `--node-ip` |
| postkubeadm | `wait-join.sh` | wait for CAPI join, verify kubelet certificate |
| finalize | `finalize.sh` | write `target-ready.json` |

## Inputs

| Variable | Required | Meaning |
| --- | --- | --- |
| `TARGET_MANAGEMENT_INTERFACE` | no | interface used for the node IP; defaults to the default-route interface |
| `TARGET_ADVERTISE_ADDRESS_V4` | no | IPv4 advertised by kubelet; defaults to the interface address |
| `TARGET_ADVERTISE_ADDRESS_V6` | no | optional IPv6 advertised by kubelet |
| `TARGET_NTP_SERVERS` | no | comma-separated NTP hosts |
| `TARGET_JOIN_TIMEOUT` | no | seconds to wait for CAPI join, default `900` |
| `TARGET_CONFIGURE_KUBELET_NODE_IP` | no | set to `false` to leave kubelet args untouched |

## Build and inspect

The `target-node` profile has `node_files.required: true` and
`default_dir: deploy/node-files/target`, so an image build with no
`node_files_dir` still bakes the reviewed bundle. An explicit
`OS_IMAGE_NODE_FILES` overrides the default.

```bash
NODE_FILES_ALLOWED_ROOTS="$PWD/deploy/node-files" \
  python3 tools/node_files.py inspect --bundle "$PWD/deploy/node-files/target"
python3 -m pytest -q tests/test_target_node_files_bundle.py
```

The bundle has been inspected and syntax-checked. It has not been executed on
a physical Target node.
