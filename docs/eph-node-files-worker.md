# EPH node-files runtime worker

`apps/eph_agent/runtime_worker.py` is the host-side process that turns a
reviewed node bundle into an executed command. It is deliberately separate
from the long-running EPH control loop: the control loop owns Kubernetes
bootstrap, while this worker owns the node-files and memory command surface.

## Contract

- Enrolls with the one-time `AgentNode` token through
  `POST /api/v1/agent-runtime/heartbeat/`; no mTLS client certificate is used.
- Declares only `eph.node_files.*` and `eph.memory.*`. The runtime API skips
  any queued command outside a non-empty declaration, so a node-files worker
  never consumes cluster, network or bootstrap work.
- Polls `POST /api/v1/agent-runtime/commands/poll/`, then downloads the
  short-lived ticket attached to the claimed command.
- Executes through `packages.node_files_runner` with `agent="eph"` and reports
  to `POST /api/v1/agent-runtime/commands/{id}/result/` with `X-Agent-Lease`.
  A successful report omits `error`; the API rejects `error: null` because the
  field must be a JSON object when present.
- Mutating actions (`execute`, memory import/forget) still require a second
  administrator to approve the plan hash before the worker can claim them.

## Running

From the repository root:

```bash
export NODE_FILES_STATE_DIR=/var/lib/ai-agent-stack/eph-node-files
export NODE_FILES_ALLOWED_ROOTS="$NODE_FILES_STATE_DIR"
export NODE_FILES_BUNDLE_ORIGINS=https://console.example.com
export AGENT_MEMORY_DIR=/var/lib/ai-agent-stack/eph-memory
python3 -m apps.eph_agent.runtime_worker \
  --base-url https://console.example.com \
  --node-id <agent-node-id> \
  --token-file /etc/ai-agent-stack/eph-node.token
```

`--once` handles at most one poll cycle, which is useful for a systemd timer
or a smoke test. `--poll-seconds` defaults to five seconds.

## Verification boundary

A local EPH worker executed an uploaded two-stage bundle end to end and the
command persisted `succeeded` with `exit_code: 0` and the script stdout. This
proves enrollment, capability filtering, ticket download, archive
verification, runner execution, lease-bound reporting and idempotent replay.
It does not prove a Metal3/Ironic/BMC hardware boot, and the bundle used in
that run contained only a harmless preflight echo.
