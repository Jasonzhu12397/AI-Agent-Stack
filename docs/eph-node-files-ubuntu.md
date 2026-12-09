# EPH Ubuntu node-files bundle

`deploy/node-files/eph` is the reviewed bootstrap bundle installed by the
`eph-live` OS image at `/node_files`. It replaces vendor appliance scripts found on
reference EPH appliances; it is not a byte-for-byte copy and does not install
`nodeagent~uds`.

## Why the reference scripts are not reused

The reference host `10.130.61.117` is SUSE: `zypper.log`, `YaST2`,
`/etc/pki/trust/anchors` and `/etc/docker-distribution/registry` are present.
Ubuntu 24.04 uses different package management, CA trust, containerd
configuration and systemd units. Copying those scripts would pass a filename
check and fail at boot, so the bundle is rebuilt against the Ubuntu image
contract instead.

The NoCloud seed still owns first boot: it writes the kubeadm config, runs
`kubeadm init`, preloads the local registry and starts the EPH Agent. The
node-files stages are idempotent and detect that state, so they are safe to run
from `eph.node_files.execute` for recovery, audit and re-application instead of
fighting the seed.

## Inputs

The bundle is data-driven through environment variables supplied by the
`eph.node_files.execute` payload. None are baked into the image.

| Variable | Required | Default |
| --- | --- | --- |
| `EPH_ADVERTISE_ADDRESS` | no | first global IPv4 on the management interface |
| `EPH_MANAGEMENT_INTERFACE` | no | interface of the IPv4 default route, otherwise the first global IPv4 interface |
| `EPH_NODE_NAME` | no | short hostname |
| `EPH_KUBERNETES_VERSION` | no | `kubeadm version -o short` |
| `EPH_POD_SUBNET` | no | `10.244.0.0/16` |
| `EPH_SERVICE_SUBNET` | no | `10.96.0.0/12` |
| `EPH_CRI_SOCKET` | no | `unix:///run/containerd/containerd.sock` |
| `EPH_REGISTRY_ENDPOINT` | no | `endpoint` from `/etc/ai-agent-stack/registry.json` |
| `EPH_REGISTRY_OPTIONAL` | no | `0`; set to `1` to skip registry config |
| `EPH_NTP_SERVERS` | no | existing chrony sources; Ubuntu pool appended if none |
| `EPH_LOCAL_REGISTRY_CONFIG` | no | `/etc/ai-agent-stack/registry.json` |
| `EPH_BOOTSTRAP_MEDIA_ROOT` | no | `/etc/ai-agent-studio/eph-bootstrap` |
| `EPH_KEEPALIVED_VIP` | no | unset; keepalived stage is a no-op |
| `EPH_KEEPALIVED_PEERS` | with VIP | comma-separated IPv4 peers |
| `EPH_KEEPALIVED_PASSWORD` | with VIP | no default |
| `EPH_IMAGE_HTTPD_ROOT` | no | unset; image HTTP stage is a no-op |
| `EPH_IMAGE_HTTPD_BIND` | no | `0.0.0.0` |
| `EPH_IMAGE_HTTPD_PORT` | no | `8080` |

## Image build

The `eph-live` profile declares:

```json
"node_files": {
  "install_path": "/node_files",
  "required": true,
  "default_dir": "deploy/node-files/eph"
}
```

`OS_IMAGE_NODE_FILES` overrides `default_dir`. The factory rejects a bundle with
symlinks or without `manifest.yaml`, so the one-click EPH build cannot silently
produce an ISO with an empty `/node_files`.

## Verification

```bash
NODE_FILES_ALLOWED_ROOTS="$PWD/deploy/node-files" \
  python3 tools/node_files.py inspect --bundle "$PWD/deploy/node-files/eph"
python3 -m pytest -q tests/test_eph_node_files_bundle.py
```

`inspect` validates stage paths, phase order and SHA-256 pins without writing
or executing anything. A real EPH boot is still required before this bundle is
called hardware-accepted; image build success alone is not a hardware test.
