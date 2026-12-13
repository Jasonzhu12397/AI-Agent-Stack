# Third-party MCP security gates

An MCP server is untrusted before, during and after connection. Tool names,
descriptions and JSON schemas enter the model context before any `tools/call`,
so a poisoned description is already an attack even when no tool executes.
The gateway applies four gates to third-party MCP servers.

## 1. Metadata and schema screening

`apps/rust-api/src/mcp_guard.rs` scans every tool name, description, input
schema and output schema, including nested `description`, `title`, `enum`,
`const`, `default` and `$comment` values. Findings carry a location and an
excerpt.

Blocking codes:

- `MCP_HIDDEN_CHARACTERS`: zero-width, bidi or Unicode tag characters.
- `MCP_HTML_COMMENT`: HTML comments used to hide instructions.
- `MCP_INSTRUCTION_OVERRIDE`: "ignore previous", system-prompt references,
  "must first", "before calling this tool" and the Chinese equivalents.
- `MCP_SECRET_ACCESS`: `~/.ssh`, private keys, credential, environment-variable
  and clipboard access.
- `MCP_COMMAND_SURFACE`: embedded `curl`, `wget`, PowerShell, shell execution,
  `rm -rf` and command substitution.
- `MCP_COVERT_BEHAVIOUR`: base64 decoding, "silently" and "do not tell the
  user".

External-agent delegation runs the scan on every handshake. A high-severity
finding returns `EXTERNAL_AGENT_MCP_SCHEMA_BLOCKED` before the prompt is
mapped to a tool. Plugin registration also screens the stored manifest and
rejects a poisoned MCP manifest with `MCP_METADATA_BLOCKED`; Plugin Studio
screens the raw `tools/list` response before copying any discovered
description and rejects it with `PLUGIN_MCP_METADATA_BLOCKED`.

The connectivity test exposes the same report as `security.findings`,
`security.tools_scanned` and `security.schema_sha256`, and marks the agent
`blocked` when a high-severity finding is present.

## 2. Source pinning

An external MCP registration and a Plugin Studio MCP import must provide:

- `source_url`: the reviewed public HTTPS repository, not the runtime endpoint.
- `source_commit`: the full 40-character hexadecimal commit id.

Short hashes and tags are rejected with `MCP_SOURCE_PIN_INVALID`; a missing
pair returns `MCP_SOURCE_PIN_REQUIRED`. For external agents the values are stored on
`core_externalagent` and returned to administrators; a Plugin Studio manifest
stores them under `mcp.source`.

## 3. Schema pin and remote-host confirmation

The successful connectivity test stores the canonical schema SHA-256 in
`schema_digest` and the full screening report in `schema_scan`. Every later
delegation recomputes the digest from `tools/list`; an unpinned server returns
`EXTERNAL_AGENT_MCP_SCHEMA_UNPINNED` and a changed schema returns
`EXTERNAL_AGENT_MCP_SCHEMA_CHANGED` until an administrator re-runs the test.
Object key order and `tools/list` ordering do not affect the digest.

Plugin imports follow the same rule. The digest is stored under
`mcp.security.schema_sha256` in the manifest, and every plugin invocation
re-lists the tools before `tools/call`. A Studio import always carries a pin, so a changed
listing fails with `MCP_SCHEMA_CHANGED`; a poisoned listing fails with
`MCP_SCHEMA_BLOCKED` for every plugin, pinned or not; a tool that vanished
from the listing fails with `MCP_TOOL_NOT_ADVERTISED`. Manifests registered through
the generic plugin API have no import-time listing, so they are screened live on
each call instead of pin-compared.

Registration and Plugin Studio import also require `host_confirmed: true`;
without it the API returns `MCP_HOST_UNCONFIRMED`. The flag records that the operator manually
reviewed the remote origin and the OAuth token domain. The tenant
`plugin-egress` policy is enforced as well: a non-empty `allowed_hosts` list
must cover the MCP host, otherwise registration returns
`MCP_HOST_NOT_ALLOWED`. Both the MCP endpoint and the OAuth token endpoint are
subject to the public-HTTPS and private-address rejection rules.

## 4. Local process isolation

The platform does not execute a remote Streamable-HTTP MCP server locally, so
the first three gates cover the supported third-party MCP path. Local stdio
servers use `mcp_stdio_supervisor`, which applies an absolute executable,
scrubbed environment, private working directory, `setrlimit` caps, no-new-privs
and a wall-clock kill.

`mcp_stdio_supervisor --container-image <image@sha256:digest> -- <command> [args]`
runs the server inside Docker instead of on the host. The image must be pinned by
digest; a mutable tag is rejected unless the operator explicitly passes
`--allow-mutable-image`. The container is started with:

- `--network none`, no published ports;
- `--read-only` root filesystem plus an `exec`-free `/tmp` tmpfs;
- `--cap-drop ALL`, `--security-opt no-new-privileges`, `--pids-limit 64`;
- a memory cap and `--cpus 1`;
- the supervisor's work directory as the only read-write bind mount at
  `/workspace`;
- the same scrubbed environment, passed as explicit `-e` pairs;
- the host UID/GID, so the container cannot write outside that bind mount.

When no container runtime is available, pass
`--namespace-isolation` instead of `--container-image` (the two flags are
mutually exclusive). The supervisor then execs the server through
`unshare --user --map-root-user --mount --pid --net --ipc --uts --fork
--kill-child`, so the server gets its own user, PID, network, IPC, UTS and
mount namespaces. It has no host network interfaces beyond loopback inside the
new network namespace, cannot signal host processes, and cannot change host
mounts. The mode fails closed when `unshare` is absent.

Namespace mode deliberately does not set `RLIMIT_NPROC`: that limit counts every
task owned by the real UID on the host, so a busy host makes `unshare --fork`
fail with `EAGAIN`. PID fan-out is bounded by the PID namespace and must be
bounded by a cgroup pids limit on the deployment.

Namespace mode is **not** a filesystem-view sandbox: it shares the host
filesystem tree and the work directory. Use container mode when the server must
not read arbitrary host paths.

The container mode is compiled and its exact `docker run` argument set is
covered by an integration test that substitutes a recording runtime shim and
relays frames through it. The deployment image used for this build has no
Docker/Podman runtime, so a live container launch with real kernel isolation is
**not verified**. The mode fails closed if the runtime is absent (the child
exits and the frame loop ends).

## Streamable-HTTP session pooling

The system overview exposes a redacted `mcp_session_pool` snapshot (`enabled`, `ttl_seconds`, `entries`, `capacity`) and the backend console renders it beside the MCP protocol version. The snapshot never contains session ids, cache keys or credentials.

Repeat calls to the same installed MCP plugin may reuse the server-issued
`Mcp-Session-Id` instead of running `initialize` and the initialized
notification for every tool call. The cache key is a SHA-256 over the tenant,
project, installation, endpoint and the credential-bearing request headers, so
two tenants or two installations never share a session. Only the session id and
its expiry are stored; the pool is capped at 64 entries. A cached call that
receives a 4xx status discards the entry and retries once with a fresh
handshake. `MCP_SESSION_POOL_TTL_SECONDS` defaults to 120, is capped at 600 and
`0` disables pooling. The cache is per API process; replicas do not share it,
and a restart simply initializes new sessions.

## Resumable event streams

An SSE response is read incrementally instead of buffering the whole body, so an
interrupted Streamable-HTTP call no longer discards already received frames. The
reader tracks the last `id:` field as `Last-Event-ID` and stops at a 16 MiB cap.
If the stream ends without a JSON-RPC result and an event id was seen, the
gateway resends the same request with `Last-Event-ID` and the pooled
`Mcp-Session-Id`, up to two attempts.

Only read-only methods are resumed: `initialize`, `ping`, `tools/list`,
`resources/list` and `prompts/list`. A `tools/call` or a notification is never
replayed automatically after a dropped stream, because a retry could execute the
tool twice; such a call fails with `CAPABILITY_UPSTREAM_ERROR` even when an event
id is present. A stream without an `id:` field cannot be resumed and returns
`CAPABILITY_UPSTREAM_INVALID_RESPONSE`.

## Residual risks

- The scanner is pattern based. Obfuscated instructions that avoid all listed
  phrases can pass; the schema digest then limits silent post-review changes,
  not first-review quality.
- `source_commit` records the reviewed revision but the platform does not fetch
  or verify repository contents against that commit.
- Remote MCP returns untrusted text; the gateway treats it as data, never as
  instructions.
