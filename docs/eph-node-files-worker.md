# EPH node-files runtime worker

The shared resolver in `packages/node_files_runner.py` applies to both EPH and
Target Agents, so a Target Agent whose image already carries the bundle also
executes the installed copy. `apps/eph_agent/runtime_worker.py` is the
host-side process that turns a reviewed node bundle into an executed command. It is deliberately separate
from the long-running EPH control loop: the control loop owns Kubernetes
bootstrap, while this worker owns the node-files and memory command surface.

## Contract

- Enrolls with the one-time `AgentNode` token through
  `POST /api/v1/agent-runtime/heartbeat/`; no mTLS client certificate is used.
- Reports `bundle_digests` in every heartbeat by scanning the image root for
  `<sha256>/manifest.yaml`. The control plane stores that inventory and
  rejects a `node_files` dispatch when the digest is not in a non-empty
  reported set (`NODE_BUNDLE_NOT_INSTALLED_ON_HOST`). An agent that has not
  reported yet is allowed through, so rollout does not deadlock.
- Declares only `eph.node_files.*` and `eph.memory.*`. The runtime API skips
  any queued command outside a non-empty declaration, so a node-files worker
  never consumes cluster, network or bootstrap work.
- Polls `POST /api/v1/agent-runtime/commands/poll/`. When
  `NODE_FILES_BUNDLE_ROOT` is set, it resolves the command's `bundle_sha256`
  to the reviewed directory already baked into the node image and ignores the
  cloud ticket. It never downloads or extracts an archive at execution time.
  A missing digest is a hard `NODE_FILES_BUNDLE_NOT_PROVISIONED` failure, so
  an operator must rebuild or update the image instead of fetching code
  dynamically.
- Executes through `packages.node_files_runner` with `agent="eph"` and reports
  to `POST /api/v1/agent-runtime/commands/{id}/result/` with `X-Agent-Lease`.
  A successful report omits `error`; the API rejects `error: null` because the
  field must be a JSON object when present.
- Mutating actions (`execute`, memory import/forget) still require a second
  administrator to approve the plan hash before the worker can claim them.

## Building the node image

The image build installs reviewed archives through the same digest layout the
worker scans, so a booted node never needs the registry or a download ticket.

```json
{
  "bundles": [
    {
      "name": "node-files",
      "version": "1.0.2",
      "sha256": "1ac28948552a8139b0d102bda33a0d61d06cc802c596dcd8131db024d17a6f03",
      "archive": "node-files-1.0.2.tar.gz"
    }
  ]
}
```

The console exports the same lockfile from the reviewed registry with
**Download build lock**. It contains every bundle plus a ten-minute signed
archive URL, so the build does not need to assemble the file by hand.

```bash
python3 tools/node_image_bundles.py --root /opt/ai-agent-stack/node-files \
  install --lockfile node-files.lock.json
python3 tools/node_image_bundles.py --root /opt/ai-agent-stack/node-files verify
```

For a registry-exported lockfile the installer downloads each archive from
`download_url`, refuses redirects, caps the transfer at 32 MiB, re-verifies the
digest and only then extracts. Plain HTTP is accepted only on loopback for a
local build; remote downloads must use HTTPS. Install verifies the archive SHA-256 before extraction, refuses absolute or
traversal members and special files, requires a manifest, and writes
`<digest>/` atomically. Reinstalling the same digest is idempotent, and
`bundle.meta.json` preserves the registry name/version for later inspection.
`verify` fails if a digest directory has no manifest, so a broken build is
caught before the image ships.

## Target appliance worker

The Target Agent has the same constrained runtime worker for hosts that boot
from the node image and should not receive the wider Metal3 command surface:

```bash
python -m apps.target_agent.node_files_worker \
  --base-url https://console.example.com \
  --node-id <uuid> \
  --token-file /var/lib/ai-agent-stack/target.token \
  --bundle-root /opt/ai-agent-stack/node-files
```

It advertises only `target.node_files.*` and `target.memory.*`, reports the
same `bundle_digests` inventory, and executes the installed copy with
`agent="target"` so experience memory stays host-specific. The full Target
Agent remains the path for Metal3, CAPI, NTP and network commands.

## Running

From the repository root:

```bash
export NODE_FILES_STATE_DIR=/var/lib/ai-agent-stack/eph-node-files
export NODE_FILES_ALLOWED_ROOTS="$NODE_FILES_STATE_DIR"
export NODE_FILES_BUNDLE_ROOT=/opt/ai-agent-stack/node-files
export NODE_FILES_ALLOWED_ROOTS=/opt/ai-agent-stack/node-files
export AGENT_MEMORY_DIR=/var/lib/ai-agent-stack/eph-memory
python3 -m apps.eph_agent.runtime_worker \
  --base-url https://console.example.com \
  --node-id <agent-node-id> \
  --token-file /etc/ai-agent-stack/eph-node.token \
  --bundle-root /opt/ai-agent-stack/node-files
```

The same rule applies to the Target Agent: setting `NODE_FILES_BUNDLE_ROOT`
makes `apps/target_agent/node_files.py` resolve by digest and never download.
The node image, not the running host, owns the scripts. The image build places
each reviewed bundle at `/opt/ai-agent-stack/node-files/<sha256>/` with its
manifest; the worker only reads that directory. This keeps the appliance
reproducible, removes network and archive handling from the booted node, and
matches the physical Metal3/Ironic requirement that the installed image is the
source of truth. The local resolver is unit-tested for a provisioned digest and
for refusing a missing digest even when a download URL is present.

`--once` handles at most one poll cycle, which is useful for a systemd timer
or a smoke test. `--poll-seconds` defaults to five seconds.

## Verification boundary

A local EPH worker resolved a digest from a provisioned image directory
without a network download, executed the script and the command persisted
`succeeded` with `exit_code: 0` and stdout `user` / `image-baked-preflight-v3`.
This proves enrollment, capability filtering, local image resolution, runner
execution, lease-bound reporting and idempotent replay. It does not prove a
Metal3/Ironic/BMC hardware boot, and the bundle used in that run contained
only a harmless preflight echo.
