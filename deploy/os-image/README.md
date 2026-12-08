# Offline OS image factory

This directory builds the OS images that the platform boots. It is the build
time half of the delivery contract: the OS, kernel modules, container runtime,
Kubernetes node binaries, CNI plugins and reviewed `/node_files` are already
inside the image. Boot time only injects node identity, network, DNS, NTP,
certificates and cluster registration.

Ubuntu 24.04 LTS (`noble`) is the only enabled family because it is a free,
open-source distribution with no per-node subscription. SUSE is intentionally
not part of the build matrix; the factory refuses an unknown family instead of
silently producing an unverifiable image.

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

## Build from the console

Open **Metal3 Fleet → OS images** and select an online EPH or Target Agent.
Clicking Build EPH image or Build Target image sends `eph.os_image.build` or
`target.os_image.build`. The Agent performs the whole pipeline:

1. fetch and SHA256-check the Ubuntu base image and all locked binaries;
2. install packages, bake the Kubernetes/runtime binaries and reviewed
   node-files;
3. write containerd, kubelet, CNI, module and sysctl configuration;
4. run the guest postflight checks;
5. write the artifact, SBOM, release manifest and optional signature;
6. when `publish_dir` and `public_base_url` are supplied, copy the artifact
   into the HTTP-served directory, write its `.sha256` sidecar and return the
   published `image_url` in the command result. A request may supply only one
   of the two and the missing value is read from `OS_IMAGE_PUBLISH_DIR` /
   `OS_IMAGE_PUBLIC_BASE_URL`; when neither the request nor the environment
   defines a complete pair, publishing is skipped.

The release manifest path and artifact SHA256 are persisted in the Agent command
result. Builds are no longer a manual `workflow_dispatch` operation. On an Agent
whose source tree is read-only, set `OS_IMAGE_ASSETS_DIR` and
`OS_IMAGE_OUTPUT_DIR` and `OS_IMAGE_PUBLISH_DIR` to writable directories. The
Agent images install `qemu-utils`, `libguestfs-tools`, `live-build`, `xorriso`
and `squashfs-tools`; the build host also needs network access to the pinned
Ubuntu and Kubernetes URLs.

## Operator CLI fallback

The console is the only supported production build entry point. The same
factory also exposes a CLI for diagnostics and recovery on the build machine;
it is not a second production workflow. The build machine is the only networked hop. It needs Python 3.12,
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
`kubeadm` and `kubelet`; there is no runtime download or web upload path. The
`eph-live` profile sets `node_files.required: true` and
`default_dir: deploy/node-files/eph`, so the console build always carries the
reviewed Ubuntu bundle at `/node_files` even when the operator supplies no
directory. `OS_IMAGE_NODE_FILES` still overrides it for a site-reviewed bundle.
If `node_files.required` is true and neither an override nor the default exists,
the build fails with `OS_IMAGE_NODE_FILES_NOT_PROVIDED`; a bundle without
`manifest.yaml` fails with `OS_IMAGE_NODE_FILES_MANIFEST_MISSING`.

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
