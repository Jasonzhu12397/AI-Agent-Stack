# Target node files

This directory holds the reviewed node bootstrap bundles. The EPH profile
ships `deploy/node-files/eph`, and the Target profile ships
`deploy/node-files/target`; both are baked automatically at `/node_files`.
An explicit `OS_IMAGE_NODE_FILES` still overrides the default directory.

## EPH Ubuntu bundle

`deploy/node-files/eph` is the reviewed EPH management-cluster bundle baked at
`/node_files`. It is Ubuntu 24.04 LTS only and is intentionally not a copy of
the SUSE CCD scripts found on reference appliances.

Stages, in order:

1. `preinit.sh` — swap, kernel modules, sysctls and chrony.
2. `configure-network.sh` — resolve the management interface and advertise
   address from the NoCloud network, persist them for kubeadm.
3. `configure-registry.sh` — write the containerd `certs.d` host entry for the
   Pod-local HTTP registry and restart containerd.
4. `configure-kubeadm.sh` — render a deterministic `v1beta4` InitConfiguration.
5. `start-management-cluster.sh` — idempotent single-node `kubeadm init`.
6. `start-eph-runtime.sh` — publish pinned images and apply the EPH Agent.
7. `keepalived.sh` — optional management VIP; no-op when `EPH_KEEPALIVED_VIP`
   is unset.
8. `image-httpd.sh` — optional read-only boot-image HTTP server; no-op when
   `EPH_IMAGE_HTTPD_ROOT` is unset.
9. `finalize.sh` — verify node readiness and write
   `/var/lib/ai-agent-stack/node-files/eph-ready.json`.

Every script is pinned by SHA-256 in `manifest.yaml`; the runtime accepts only
a matching bundle. `eph-live.node_files.required` is `true`, so an EPH ISO
built without the bundle fails with `OS_IMAGE_NODE_FILES_NOT_PROVIDED` instead
of silently producing a `/node_files`-less image.

The bundle does not carry `nodeagent~uds` or any FlexVolume. That reference
log line is explicitly outside this project's EPH runtime.

## Target Ubuntu bundle

`deploy/node-files/target` is the reviewed Ubuntu 24.04 CAPI Target bundle. It
does not run `kubeadm init` or `kubeadm join`: CAPI/cloud-init owns the join,
and the bundle prepares and verifies the host around it.

Stages, in order:

1. `preinit.sh` - swap, kernel modules, sysctls, chrony.
2. `configure-network.sh` - validate the NoCloud/netplan default route and
   persist the management interface and advertise addresses.
3. `configure-registry.sh` - trust the project Pod-local registry in
   containerd when `/etc/ai-agent-stack/registry.json` exists.
4. `configure-runtime.sh` - crictl, containerd and the kubelet `--node-ip`.
5. `wait-join.sh` - wait for CAPI to write `kubelet.conf`, then verify the
   kubelet client certificate and service state.
6. `finalize.sh` - write
   `/var/lib/ai-agent-stack/node-files/target-ready.json`.

Every script is pinned by SHA-256 in `manifest.yaml`. The bundle is a
clean-room Ubuntu implementation and deliberately does not copy the SUSE CCD
scripts or the `nodeagent~uds` FlexVolume from the reference host.

KubeVirt profiles still use a provided bundle through `OS_IMAGE_NODE_FILES`.

The image build installs reviewed archives into the digest layout with
`python3 tools/node_image_bundles.py --root /opt/ai-agent-stack/node-files
install --lockfile node-files.lock.json`; the booted node resolves that same
digest locally and never downloads. See `docs/eph-node-files-worker.md`.

Both Agents execute the same shared runner. EPH uses
`eph.node_files.execute` for the live-OS bundle; Target uses
`target.node_files.execute` for the installed node bundle. Payload:

~~~json
{
  "bundle_dir": "/node_files",
  "manifest": "manifest.yaml",
  "resume": true,
  "dry_run": false,
  "env": {"NODE_NAME": "cp-01"},
  "stages": [
    {"phase": "preinit", "script": "preinit.sh", "args": [], "timeout_seconds": 900},
    {"phase": "prekubeadm", "script": "prepare_cloud_init.sh", "timeout_seconds": 600}
  ]
}
~~~

Before running anything, inspect the real bundle from a host that has it:

```bash
python3 tools/node_files.py inspect --bundle /node_files
python3 tools/node_files.py dry-run --bundle /node_files --manifest manifest.yaml
```

When the image has no manifest yet, `discover_stages` proposes one from script
names without writing or executing anything. It is deliberately conservative:

- only `preinit`, `prepare_cloud_init`, `disk_partition`, `prekubeadm`, etcd and
  control-plane, `postkubeadm`, network/registry/kubelet, `finalize` keywords or
  matching phase directories are recognized;
- files under `repair/`, `rollback/`, `*_repair.sh`, and sensitive names such as
  `id_rsa*` or anything containing `kms` are never proposed;
- one stage per script with a 600 second default timeout;
- `inspect` always returns `proposed_stages` and `discovery_skipped` for review;
- execution only uses discovery when the payload explicitly sets
  `"auto_discover": true`, and the result carries `"auto_discovered": true`.

Preview a discovered plan without executing it:

```bash
python3 tools/node_files.py dry-run --bundle /node_files --auto-discover
```

Discovery is an operator aid, not a substitute for review: a filename can only
approximate ordering, so inspect the proposed order and prefer a reviewed
manifest when the bundle ships one.

`inspect` performs no writes and no execution. It lists every `.sh` file with
its SHA-256, size, executable bit, a filename-based phase hint and a
`sensitive_name` flag (keys, `id_rsa*`, `authorized_keys`, KMS material). The
Agent exposes the same evidence as read-only `eph.node_files.inspect` and
`target.node_files.inspect`.

Rules enforced by `packages/node_files_runner.py` (both Agents share it):

- the bundle must resolve inside `/node_files` or
  `/opt/ai-agent-stack/node-files` (override with `NODE_FILES_ALLOWED_ROOTS`);
- each script is relative to the bundle, ends in `.sh`, cannot contain `..`,
  and its resolved path must stay inside the bundle;
- payload `stages` wins; otherwise `manifest.yaml` or the requested `manifest`;
- an optional stage `sha256` or manifest `checksums` map pins reviewed content
  (paths must stay inside the bundle); every pin is verified before the first
  stage, a mismatch returns `NODE_FILES_DIGEST_MISMATCH` with
  `side_effects: false`, and `dry_run`/`inspect` expose the expected and actual
  digests so drift is visible before approval;
- phases are `preinit`, `prekubeadm`, `postkubeadm`, `finalize`, in payload order
  and a later phase cannot move back to an earlier one;
- `dry_run: true` validates and hashes every stage without running anything;
- each script runs with `/bin/bash -euo pipefail`, a minimal environment and a
  1-3600 second timeout; the whole process group is killed on timeout;
- stdout/stderr are capped at 64 KiB per stage; scripts inherit a minimal
  environment plus the explicitly supplied uppercase `env` map (max 64 keys);
- `phase:script:sha256` success markers live in
  `/var/lib/ai-agent-stack/node-files/state.json`; changed scripts run again,
  unchanged ones are skipped when `resume` is true; the manifest digest is
  re-read on every command, so an edited stage always runs again;
- the first failed stage stops the bundle and returns its exit code and logs.

The Agent does not invent missing scripts. A payload that names a script outside
the bundle or a bundle outside the allowlist is blocked before anything runs.


## Host preflight

A manifest may declare a read-only preflight gate:

```yaml
preflight:
  commands: [bash, python3]
  paths: [/node_files]
  min_free_disk_gb: 20
  kernel_modules: [br_netfilter, overlay]
  systemd_units: [containerd]
```

The Agent checks binaries on `PATH`, required paths, free space on `/`,
loaded kernel modules and installed systemd unit files. Any missing item blocks
execution with `NODE_FILES_PREFLIGHT_FAILED` before a single stage runs.
`eph.node_files.preflight` and `target.node_files.preflight` expose the same
evidence as a standalone read-only action. Command names are validated against
a strict name pattern, so a preflight declaration can never smuggle in shell
arguments.

## Experience memory and self-repair

The EPH and Target Agents are not stateless: each one keeps a local SQLite
memory at `$AGENT_MEMORY_DIR` (default `/var/lib/ai-agent-stack/agent-memory`,
one database per Agent). Every stage attempt is recorded with its outcome,
exit code, script, SHA-256 and a stable failure signature that strips
timestamps, PIDs, UUIDs and memory addresses.

Manifest stages may declare bundle-local repair hooks:

```yaml
stages:
  - phase: prekubeadm
    script: prepare_cloud_init.sh
    on_failure:
      - script: repair_cloud_init.sh
        timeout_seconds: 300
```

Call `execute` with `"auto_repair": true` to run at most four repair hooks
after a failure, retry the failed stage once, and learn by failure signature
which repair worked. Without `auto_repair` the Agent only returns suggestions;
it never invents repair commands or executes a script outside the bundle.

Read-only evidence for the upstream AI planner:

- `eph.node_files.diagnose` / `target.node_files.diagnose`
- `eph.memory.recall` / `target.memory.recall`
- `eph.memory.stats` / `target.memory.stats`
- `eph.memory.forget` / `target.memory.forget` (one experience by id)

Idempotency keys now include the Agent and the bundle path, so two different
bundles sharing a state directory cannot skip each other's stages.

### Fleet lesson sharing

`*.memory.export` returns learned signature-to-repair mappings only: counts,
signatures and bundle-relative repair script names. It never includes output,
host paths, prompts or exception text. `*.memory.import` accepts that document,
validates every signature and script path, merges by taking the stronger
success/failure evidence, and skips malformed or path-escaping entries. This
lets a healthy node teach its repair history to a new node without copying
host state.


## Explicit rollback

Stages may declare one `rollback` script shipped in the bundle. Nothing rolls
back by default. With `"rollback_on_failure": true`, an unrecovered failure
runs the failed stage's rollback first, then every completed stage's rollback
in reverse order. Successful rollbacks delete their idempotency keys so the
host can be retried after the fault is fixed.

```yaml
stages:
  - phase: preinit
    script: preinit.sh
    rollback: rollback_preinit.sh
```

Responses report `status: rolled_back` with per-script evidence, or
`NODE_FILES_ROLLBACK_FAILED` when an inverse script also fails. A rollback is
never inferred from a filename and never executed outside the bundle.
