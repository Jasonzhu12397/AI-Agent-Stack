# Offline OS image factory

This directory builds the OS images that the platform boots. It is the build
time half of the delivery contract: the OS, kernel modules, container runtime,
Kubernetes node binaries, CNI plugins and reviewed `/node_files` are already
inside the image. Boot time only injects node identity, network, DNS, NTP,
certificates and cluster registration.

Ubuntu 24.04 LTS (`noble`) is the default and only enabled family because it is a
free, open-source distribution with no per-node subscription. SUSE is a
supported alternative in principle, but it is not enabled until a separate
profile and package lock are validated; the factory refuses an unknown family
instead of silently producing an unverifiable image.

## Profiles

| Profile | Artifact | Purpose | Kubernetes node binaries |
| --- | --- | --- | --- |
| `eph-live` | live ISO | EPH single-node bootstrap, runs in RAM | yes |
| `target-node` | qcow2 | bare-metal Target control plane/worker booted by Ironic/CAPI | yes |
| `kubevirt-node` | qcow2 | KubeVirt virtual Target node imported through CDI | yes |
| `kubevirt-guest` | qcow2 | VNF/CNF guest OS, no Kubernetes identity | no |

Every profile is defined in `profiles.json`. The base Ubuntu cloud image and
Kubernetes/runtime binaries are pinned by SHA256. Binary versions live in
`deploy/offline/images.json`, so EPH, Target and KubeVirt images share one
release lock and cannot drift apart.

## Build

The build machine is the only networked hop. It needs Python 3.12,
`qemu-utils`, `libguestfs-tools` (`virt-customize`, `virt-sysprep`) and, for the
EPH ISO, `live-build`. A connected build machine can fetch the locked assets:

```bash
python3 tools/os_image_factory.py fetch --profile target-node
python3 tools/os_image_factory.py build --profile target-node
```

The factory verifies the base image SHA256, unpacks the pinned binaries,
installs the profile's open-source Ubuntu packages, writes containerd/kubelet
configuration, copies CNI plugins to `/opt/cni/bin`, enables the required
services, runs the in-image postflight and removes machine identity with
`virt-sysprep`. The output directory contains the qcow2, its SHA256 manifest,
the SBOM and a postflight record. Set `OS_IMAGE_SIGNING_KEY` to an operator
private key to also emit `<artifact>.sig` and record its digest in the manifest.

For the EPH Live ISO:

```bash
python3 tools/os_image_factory.py fetch --profile eph-live
python3 tools/os_image_factory.py build --profile eph-live
```

`live-build` assembles a bootable ISO and installs the same runtimes. The ISO
carries no `/etc/kubernetes`, no kubeconfig, no EPH identity and no client
certificate; those arrive only through the NoCloud seed at boot.

Reviewed node scripts are baked from `OS_IMAGE_NODE_FILES`, exactly like
`kubeadm` and `kubelet`; there is no runtime download or web upload path. If
`node_files.required` is true and the directory is absent, the build fails with
`OS_IMAGE_NODE_FILES_NOT_PROVIDED`.

## Boot contract

- Target bare metal: CAPI `KubeadmConfig`/cloud-init writes `/etc/kubernetes`,
  kubelet credentials and network configuration; the image remains generic.
- KubeVirt: the Target Agent imports the qcow2 through CDI into a DataVolume, then
  creates a `VirtualMachine` with a `cloudInitNoCloud` volume. The VM gets its
  own identity and never reuses the EPH bootstrap identity or keys.
- EPH: the NoCloud seed writes `/etc/ai-agent-studio/eph-bootstrap`; the generic
  ISO never bakes it.

The postflight script refuses a booted node if any required binary, service,
kernel module or forbidden baked path is wrong. Building an artifact on a
connected machine is not a hardware boot test; the image still needs a real
Ironic/KubeVirt boot before it is called accepted on hardware.
