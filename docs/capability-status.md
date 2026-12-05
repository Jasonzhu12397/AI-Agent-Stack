# Capability status

One status vocabulary for every capability. Evidence is tied to a commit and
a CI run; a file existing is not proof of behaviour.

| Status | Meaning |
|---|---|
| PLANNED | Design only, no code |
| IN_PROGRESS | Partial code, known gaps |
| CODE_COMPLETE | Code paths exist, not sufficiently tested |
| TESTED | Automated tests cover the behaviour |
| VERIFIED | Exercised against the real integration, production or hardware |

This snapshot records the code on `main` after the 2026-12-04 completion pass.
It separates local automated evidence from real-environment verification; a
passing unit test is never a hardware or live-provider result.

## Platform core

| Capability | Status | Evidence and remaining gap |
|---|---|---|
| Rust API replaces Django | VERIFIED | No `manage.py`, Django settings or ASGI/WSGI entry remains; `apps/rust-api` is the only HTTP API and owns its SQL migrations. CI static analysis fails on a retired Python web runtime. Python remains only in the agent processes by design. |
| SQL migrations (SQLite + PostgreSQL) | TESTED | Startup ledger test pins every migration and proves a second startup is idempotent; Compose smoke runs PostgreSQL. Upgrade rollback on PostgreSQL is still unexercised. |
| Project create, persist, switch, reload | TESTED | Tenancy integration tests create projects and memberships, persist the selected template, expose the four server-owned templates and enforce tenant roles. Templates record the intended capability preset; they do not fabricate connectors or connected resources. |
| Five execution targets | TESTED | `tests/execution_targets.rs` proves live availability listing, refusal to select an offline environment, persistence across reload and server-side tool gating per boundary. Concurrency and cross-tenant isolation are not proven. |
| Chat tool boundary | TESTED | Tool definitions are filtered per target and `chat_tools::execute` refuses tools outside the selected boundary. |
| Model endpoint policy | TESTED | One validator serves provider creation and chat preflight: HTTPS plus remote allowlist, HTTP plus local allowlist, no embedded credentials, query, fragment or non-443 HTTPS port. Workflow and agent model calls re-validate at request time, resolve the public address once and pin the connection to it, disable redirects and proxy use, and cap response bodies at 16 MiB. |
| Token budget | TESTED | Reservation, expiry and settlement paths have SQLite and PostgreSQL tests. High-concurrency reservation contention and settlement rollback are still unproven. |
| OAuth token refresh | TESTED | Plugin OAuth refreshes serialise per credential. PostgreSQL takes a session advisory lock so replicas sharing the database cannot rotate the same refresh token twice; SQLite uses a process mutex. A caller that acquires the lock after another refresh reuses a token with more than 60 seconds left instead of exchanging it again. Login throttles are durable in `rust_login_throttle` and shared across replicas. |
| Subscription and payment | IN_PROGRESS | Billing API, credentials and reconciliation exist; recurring renewal, downgrade, refund, tax and dunning are not closed. |

## Agent platform

| Capability | Status | Evidence and remaining gap |
|---|---|---|
| External AI (REST, OpenAI-compatible, A2A, OAuth 2.0) | CODE_COMPLETE | Gateway tests cover connection probing, delegation and untrusted response handling. A2A agents register by agent card, accept a JSON-RPC message/send and return text from a Message, Task status or artifact; a reply that is still submitted or working is polled with tasks/get. API tests cover OAuth client-credential registration, sealed secrets, private token-endpoint rejection and non-echo of credentials. No live A2A/OAuth provider has been exercised. Multi-agent routing is implemented: an unnamed delegation takes up to three connectivity-verified, enabled agents ordered by `priority DESC, created_at ASC`, while a conversation that names an agent is pinned to that agent and never silently switches. Automatic failover reuses the same `core_externalagenttask` row and task id across candidates, updates the selected agent and callback digest per attempt, and falls over on DNS/URL rejection, credential resolution failure, timeout or network error, redirects, oversized bodies, HTTP error statuses, oversized or unreadable bodies, failed A2A polling and empty output; the final failure is stored once with the last error code. Routing order and explicit-agent pinning are unit-tested; MCP delegation is exposed as the `platform_delegate_external_agent` tool, with per-request idempotency and an application-level `-32000` error carrying the gateway fault code. |
| Agent Team | IN_PROGRESS | Team definitions, versions, runs and strategies exist. A coordinator gathering independent members now triggers a real concurrent batch: those members execute in parallel, each writes its own step record, and the aggregate token usage is checked against the run ceiling. Chained members still run in order. Agent and LLM nodes can retry up to three times with a bounded backoff, then fail over to up to three alternate model configs or agent versions. A concurrent member batch reserves the remaining run budget, gives a member with `token_budget` exactly that cap and splits the rest evenly between the others, then strips each member's own reserve when it merges usage, so the batch cannot overspend between them. |
| Skills | CODE_COMPLETE | Install, upgrade, disable, uninstall, project binding and execution records exist; immutable version compatibility and per-team authorization isolation are not proven. |
| Plugin registry and executor | CODE_COMPLETE | Registration, installation, credential references, HTTP executor and OAuth refresh/disconnect exist. JSON or YAML OpenAPI 3 import is implemented for tenant administrators at `POST /api/v1/tenants/{tenant_id}/plugins/openapi-import/`: the document is fetched from a pinned public HTTPS address with redirects refused and a 2 MiB cap, up to 100 operations become manifest `http.operations`, path/query/body parameters and input schemas are derived, destructive methods are marked high risk, and credential headers from the document are never copied. Multipart bodies and security-scheme import remain unsupported; generated plugins still require the normal install and invocation review. Credential references are resolved at invocation for `plugin://`, `env://PLUGIN_SECRET_*` and Vault KV v2 (`vault://<path>`, tenant-prefixed to `tenants/<tenant>/plugins/<path>`); plugin OAuth refresh still requires a `plugin://` contract. Manifest traffic is pinned to the origin approved at installation (`CAPABILITY_EGRESS_DENIED` otherwise), and capability results are fenced by installation revision so an uninstall or reinstall during a call cannot return stale success. Sandboxing, operator-configurable per-tenant egress allowlists and KMS-backed custody remain. |
| MCP | CODE_COMPLETE | Real JSON-RPC `tools/call` and tool inventory with read-only/destructive markers. A stdio bridge (`mcp_stdio_bridge`) speaks newline-delimited JSON-RPC on stdin/stdout and forwards every frame to the authenticated project MCP endpoint, so tenant, project and session checks are unchanged; malformed frames get `-32700`, invalid requests get `-32600`, notifications produce no frame, and the stream stays open. Unit tests cover forwarding and error framing. JSON-RPC batches of up to 50 requests are supported with per-request isolation, notifications produce no response, and `notifications/cancelled` is accepted. The MCP surface also delegates one prompt to a registered external AI agent, reusing the normal priority routing and idempotency ledger. It is a client-side transport adapter, not a sandbox: arbitrary third-party stdio MCP server isolation and resumable streams remain PLANNED. |
| Workflow engine | TESTED | DAG validation, start/LLM/condition/end nodes, versioning, approvals, checkpoints and resume are covered. HTTP request nodes are implemented with public-HTTPS DNS pinning, no redirects, header credential rejection and a response byte cap; a live upstream call is not yet exercised in CI. Wait nodes pause a run for 1-120 seconds and wake on a cancel request within one second; the run card can request cancellation, which stops the run after the current step. A run can also be replayed on the exact version it used: the create-run payload accepts workflow_version_id, scoped to the same workflow. A definition may set a lower `token_budget` (1-16000) that becomes the ceiling for that run and is preserved across resume. Signed inbound webhooks are implemented: a project editor creates a one-time-visible bearer hook, only its SHA-256 digest is stored, JSON input is capped at 64 KiB, Idempotency-Key replay returns the original run, and revoking the hook or losing the creator's editor role stops triggering. A run uses the same queued task and workflow-run contract as the console. UTC five-field cron schedules are implemented: a project editor creates one for a published workflow, the worker claims each occurrence with a compare-and-swap on next_run_at (so replicas cannot double-queue), enqueues through the same shared trigger path with `schedule:{id}:{due}` idempotency, disables a schedule whose creator lost editor rights or whose expression became invalid, and a schedule can be disabled from the studio. Live run logs are implemented: the worker appends queued/node started/node succeeded/node failed/approval/run completed/run failed entries to an append-only table, the API exposes them per run behind the same project access check, and the studio polls expanded logs every two seconds while a run is active. Saga compensation is implemented: a node may declare `config.compensation` as a public-HTTPS HTTP action; when a run fails, executed nodes are compensated in reverse order (at most five), each action receives the node output as `{{input}}`, runs through the same DNS-pinned no-redirect client, is attempted once per run, and its outcome is written to the run log. Code Sandbox is implemented as a separate Linux namespace runner: workflow `code` nodes accept Python or shell source up to 32 KiB, run in private user/mount/PID/network/IPC/UTS namespaces, chroot into a rootfs that only binds the language runtime read-only, have no network or host home, write only inside `/work`, run under CPU/address-space/file/process limits, and fail closed when `unshare` or the runner binary is missing. The API never executes untrusted source in-process. A live CI run uses the runner built beside the API; the image installs `python3` and `util-linux` and ships both binaries. |
| Knowledge / RAG | TESTED | One shared project vault aggregates every knowledge-base shard. API tests cover vault overview, cross-shard recent records, agent-authored notes and project scoping; external-agent delegation grounds prompts in the same vault; MCP exposes read, search and write tools. A live Qdrant retrieval chain, Obsidian file sync and Canvas editor remain unverified. |

## Verification boundary

| Layer | Automated evidence | Not yet verified |
|---|---|---|
| Rust API and Vue console | Unit and integration tests, production build | Browser E2E against a deployed console |
| External AI | Registration and protocol parsing tests | Live third-party A2A/OAuth endpoints, failover |
| Metal3 / CAPI / Ironic | Contract tests and kind-based CRD integration | Real BMC, Ironic/IPA lifecycle, CAPI pivot, hardware network planes |
| KubeVirt / Kube-OVN / SR-IOV | API and inventory tests | KVM, OVN and physical VF/DPDK traffic |
| NTP and node images | Rendering and preflight tests | Physical chronyd convergence and vendor images |

## Infrastructure delivery

| Capability | Status | Evidence and remaining gap |
|---|---|---|
| EPH → Target orchestration | CODE_COMPLETE | Cloud control dispatch, EPH preflight, cluster plan, approval hash and Target bootstrap paths exist with contract tests. No live management cluster has run the full sequence. |
| Metal3 / CAPI / Ironic | CODE_COMPLETE | Declarative adapters and CI CRD integration against a real kind cluster. Real BMC, Ironic/IPA lifecycle, CAPI pivot and BMH ownership transfer are not verified on hardware. |
| Target worker, NTP, Multi-CNI, SR-IOV | CODE_COMPLETE | Apply paths and RBAC preflight exist. Data-plane behaviour on physical NICs and NUMA hosts is unverified. |
| Node bundle execution and Agent memory | CODE_COMPLETE | Both Agents load bundle manifests, inspect without side effects, enforce phase order and idempotency, enforce a read-only host preflight gate, record durable experience, learn repair hooks by failure signature, export/import sanitized lessons across nodes, retry once with `auto_repair`, and run declared inverse scripts on unrecovered failure with `rollback_on_failure`. Tests cover repair recovery and cross-bundle isolation. Real `/node_files` scripts were not supplied, so no live node bootstrap has been executed. |
| KubeVirt / Kube-OVN / workload pools | CODE_COMPLETE | VM create/start/stop/migrate, Kube-OVN inspection, namespace/label pool discovery and operator-defined pool definitions exist. No KVM + OVN hardware run has validated them. |

## Status rules

- CODE_COMPLETE is never reported as VERIFIED.
- A simulated or kind-based result is labelled as such.
- Hardware claims require a real BMC, management cluster and target cluster.
