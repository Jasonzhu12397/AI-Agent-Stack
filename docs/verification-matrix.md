# Verification matrix

> **Current status lives in [`capability-status.md`](capability-status.md).**
> The tables below are the historical record from the FastAPI/React and early
> Rust migration period. Several rows say "not implemented" or "route table not
> yet implemented"; those statements are superseded and must not be quoted as
> current. New evidence goes into `capability-status.md` with the five-level
> status vocabulary defined there.

## Current baseline

Commit `91ab91ea` on `main`: GitHub Actions run `49067175231` is the
current baseline. The historical rows below predate it and are not current
evidence.
(Compose and mTLS ingress, Rust platform API, static analysis, Web unit tests
and build, studio image, Metal3/SR-IOV CRD integration, agent images, Compose
smoke, required quality gate).


Evidence is tied to immutable commits and CI runs. A file existing is not proof of behavior.

## Current main status snapshot (2026-12-03)

> Current capability status is maintained in [`capability-status.md`](capability-status.md). Historical CI runs below remain historical evidence only and do not establish the current HEAD status.

### Status vocabulary

| Status | Meaning |
|---|---|
| `PLANNED` | Design only; no complete implementation evidence |
| `IN_PROGRESS` | Partial implementation; material behavior remains |
| `CODE_COMPLETE` | Code path appears complete; required tests or integration evidence are incomplete |
| `TESTED` | Relevant automated tests passed for the stated scope |
| `VERIFIED` | Required real integration, production or hardware acceptance evidence exists |
| `BLOCKED` | A named dependency, credential or environment prevents acceptance |

### Current acceptance matrix

| Capability | Current documentation status | Required evidence before `VERIFIED` |
|---|---|---|
| Rust/Axum SaaS API | Current backend architecture | Current-main build/tests, migration checks and deployment smoke; no Python API fallback |
| Project templates and custom projects | `IN_PROGRESS` / UI parity re-audit | Template selection, create, persistence, switch, refresh recovery, tenant isolation and browser tests |
| Chat/Composer parity | `IN_PROGRESS` | Running-app screenshots and Playwright coverage for independent Project/Execution Target selectors and all composer actions |
| External AI and five Execution Targets | `IN_PROGRESS` / live health re-audit | Real target health/identity, server-side capability isolation, provider protocol tests and audit |
| Model endpoint security | `IN_PROGRESS` | HTTPS/local allowlist, DNS pinning/rebinding, redirect, SSRF, size/time limits and credential-redaction tests |
| Agent Teams | Scope-dependent `CODE_COMPLETE` / `IN_PROGRESS` | Per-strategy concurrency, cancellation, idempotency, member-level permissions and budgets |
| Skills lifecycle | `IN_PROGRESS` | Create/validate/version/publish/install/grant/execute/revoke/uninstall tests |
| Plugins and MCP | `IN_PROGRESS` by transport/provider | Real provider/MCP contract tests, OAuth lifecycle, SSRF, race and audit tests |
| Workflow editor/runtime | `IN_PROGRESS` | UI/runtime parity, approval resume, bounded loops, parallel joins, restart recovery and failure injection |
| Token Budget | Code baseline; concurrency/provider accounting pending | Concurrent reservation/settlement, provider usage reconciliation, cancellation and overage tests |
| Subscription billing | `PLANNED` / incomplete | Sandbox payments, signed webhooks, entitlements, invoices and reconciliation |
| Knowledge/RAG | Code baseline; production lifecycle pending | Live vector store, ACL isolation, reindex/deletion and object-store tests |
| Realtime events | Partial; full run/log coverage pending | Reconnect/replay, ordering, backpressure and access-control tests |
| EPH → Target handoff | Code baseline in individual phases; real end-to-end acceptance pending | Real EPH/Target clusters, Ironic/IPA/BMC, CAPI Pivot, BMH migration, EPH cleanup and Worker join |
| Multi-CNI / SR-IOV / DPDK | Configuration/adapter baseline; physical dataplane pending | Supported NIC/driver/firmware lab, VF, MTU, routing, packet and throughput tests |
| Day-2 operations | Incomplete acceptance | Upgrade, scale, repair, rollback and disaster-recovery exercises |
| Production readiness | Incomplete acceptance | Live OIDC provider round trip, cloud KMS/HSM, mTLS rotation, backup/restore, HA, SLO and security review |

### Evidence policy

- A green CI run verifies only the jobs and commit named by that run. It does not prove live external provider behavior or physical hardware behavior.
- A mock, kind test, dry-run, manifest render or adapter unit test is not a physical deployment.
- Every `TESTED` or `VERIFIED` row must link to a current commit and the exact test/CI/integration/hardware evidence.
- Keep credential-required and hardware-lab-required items visible as blockers; do not convert them into successful status.
- Keep historical migration evidence below for context, but do not use it as current-stack evidence.

## Historical verification: FastAPI + React

[GitHub Actions run 41404656581](https://github.com/Jasonzhu12397/AI-Agent-Stack/actions/runs/41404656581), commit `71d3ae6684902befc8ca851ebe98705571af83c3`, passed the former FastAPI/React stack. This does not verify the current stack.

## Latest verified commit

[GitHub Actions run 45125794420](https://github.com/Jasonzhu12397/AI-Agent-Stack/actions/runs/45125794420), commit `dd6dfd4517a861c5fe15f848a59f791b1a9a2fc7`, is the newest verified commit on `main`. It is later than the `v1.1.0` release baseline and carries no version tag: the etcd backup work after v1.1.0 is developed on `main` without releases.

- Pytest: **2052 passed, 15 skipped** (four shards, all green).
- Ruff and mTLS ingress checks: passed.
- Compose full-stack smoke (API + Worker + Web + PostgreSQL + Redis build, start and probe): passed.
- Metal3 and SR-IOV CRD integration against a real kind cluster: passed.
- Vue unit tests (59) and production build: passed.
- Agent images (cloud-control, cloud, eph, target, platform API): built.

The `v1.1.0` release baseline remains [run 45015159500](https://github.com/Jasonzhu12397/AI-Agent-Stack/actions/runs/45015159500), commit `cc970a71`, with 1699 passed; the `v1.0.0` baseline was [run 44979582251](https://github.com/Jasonzhu12397/AI-Agent-Stack/actions/runs/44979582251), commit `20a807fd`.

The version reported by `/api/v1/`, `pyproject.toml`, `apps/web-studio/package.json` and the release manifest is asserted to be one value by `tests/test_health.py` and `tests/test_metal3_release_evidence.py`.

## Retired Python API migration (historical)

| Area | Target | Status |
|---|---|---|
| Backend | Rust API (Axum + SQLx) | Current stack |
| REST API | Rust Axum handlers | Tenant/project APIs, session auth, durable task APIs, Agent/Workflow APIs and node enrollment/command/approval/runtime routes |
| Realtime | Rust WebSocket | Session-authenticated task and audit streams |
| Production configuration | Reject default SECRET_KEY and DEBUG=true | Negative test passed in run 41406654505 |
| Database | PostgreSQL via dj-database-url | Migration drift check and PostgreSQL migrations passed in run 41407102851 |
| Health | Liveness and database readiness | Both endpoints passed in Compose smoke test, run 41407102851 |
| Worker | Separate Python process / durable PostgreSQL queue | Atomic `select_for_update(skip_locked)` claim, attempt counter, lease owner/token, lease expiry recovery, heartbeat renewal, bounded retries, cooperative cancellation and persisted terminal states. Demo, single-turn LLM Agent and basic Workflow Run handlers are connected; Workflow execution evidence is in run 41420838331 |
| Frontend | Vue 3 + TypeScript + Vite | Vue navigation for Overview, Model Manager, Agent Studio, Workflow DAG and Infrastructure Agents; dual-agent console and dashboard reference port added. Core navigation build passed in run 41423617275; DashboardView changes are pending newer CI |
| UI components | Element Plus | Installed and registered |
| State management | Pinia | Installed and registered |
| Routing | Vue Router | Dependency selected; route table not yet implemented |
| Compose | API, Worker, PostgreSQL, Redis and Vue | Build/start and API/Web/Worker smoke tests passed in run 41407102851 |

## Not yet implemented or verified

| Area | Target | Current status |
|---|---|---|
| Identity and authorization | Server-derived Principal, tenant/project RBAC | Partial: Rust session login/logout/current-user, CSRF protection, tenant/project RBAC, membership administration, last-owner/last-project-admin protections and membership revocation tested. OIDC SSO is implemented and unit-tested, including single-use hashed state plus cookie binding, PKCE, RS256 JWKS validation, verified-email account linking and the shared audited session path; a live provider round trip remains unverified. Email-bound single-use tenant invitation links are implemented and integration-tested, with manual link delivery rather than an email provider. Tenant-scoped service identities are implemented and integration-tested: a non-interactive platform user owns one `svc_` bearer token stored only as SHA-256, authentication is centralized, expiry/revocation/inactive users are rejected, tokens can be rotated, and authorization still flows through the existing tenant/project memberships. Automated invitation email, password reset and fine-grained resource policies beyond capability call rules remain unimplemented; capability tool policy is implemented with deny-first project/connector/capability rules, deny-by-default allowlisting, fail-closed evaluation, service-identity change refusal and atomic replacement tested. |
| Durable task queue | Atomic claim, lease, heartbeat, expiry recovery, idempotency | Implemented for safe demo tasks and text-only Agent Runs; tests cover idempotent enqueue, role authorization, completion, stale lease rejection, lease recovery, retryable failure path and cancellation. No external side-effect handlers or Workflow Engine integration yet |
| Agent runtime | Run snapshots, model routing, Tool Router, durable steps | Partial: published Agent versions and asynchronous single-turn LLM runs work. Multi-step tool calling, model routing/fallback, memory and tool policy integration remain unimplemented |
| Workflow engine | Versioned DAG, branches, recovery | Partial: immutable versions; start/LLM/condition/end nodes; DAG validation; branch skip; persisted node steps; idempotent run creation. No drag/drop canvas, loop/parallel/join, human approval, HTTP/Code nodes, scheduler/webhook triggers or fault-injection proof of process restart recovery |
| Policy and approval | Default deny, hash-bound one-time approval | Partial: infrastructure provisioning/bootstrap commands require a second tenant administrator and canonical plan-hash match before dispatch. General Tool Router policy, expiry/revocation checks at every tool call and complete approval UI remain unimplemented |
| Real MCP | SDK, transport, negotiation and protocol tests | Partial: Streamable-HTTP client covers initialize, notifications/initialized, tools/list and tools/call, session pooling and incremental SSE reads. A dropped read-only stream resumes with `Last-Event-ID` at most twice, mutating calls are never replayed and an id-less stream fails closed; local axum SSE integration tests cover resume and replay refusal. No live third-party MCP endpoint has been exercised. |
| Plugin isolation / SSRF | Sandboxed executor and network egress controls | Not implemented |
| RAG / Memory | ACL-filtered ingestion, retrieval and deletion | Not implemented |
| Vendor connectors | GitHub/Jira/Graph/Maps/Weather and others | Not implemented / no live API verification |
| Kubernetes/CAPI/Metal3/Ironic | Target CRD/API versions and test-cluster operations | Partial: node-agent enrollment, heartbeat, command leasing, read-only inspection, EPH CAPI/Metal3 apply, sealed Target Agent bootstrap from the Pivot target kubeconfig and Target Worker/network/storage apply are implemented with fail-closed RBAC preflight before writes. No live management or Target cluster has executed the full sequence, Ironic/IPA/BMC lifecycle remains unverified and end-to-end postconditions have no production evidence |
| Production readiness | Live OIDC provider round trip, cloud KMS/HSM, backup/restore, HA, SLO and security scans | OIDC SSO code and unit tests exist; live provider, cloud KMS/HSM, HA and security review not verified |

## Evidence policy

- Link verified items to immutable commits and CI runs or reproducible local command output.
- Tests that are skipped or absent remain unverified.
- Simulations are labeled as simulations, not live integrations.
- A successful migration CI run is required before this stack is called validated.


## Dual-agent infrastructure slice (branch: feature/dual-agent-control-plane)

| Capability | Implementation | Evidence / limitation |
|---|---|---|
| EPH and target node enrollment | Tenant/project-scoped AgentNode records; one-time random token returned once; only SHA-256 hash stored; revoke cancels queued commands | Code and API tests added; awaiting PR CI |
| Remote command queue | PostgreSQL AgentCommand, idempotency key, node binding, attempts, lease token and 90-second lease; stale lease results rejected | Code and API tests added; awaiting PR CI |
| Approval gate | Cluster provision and target-agent bootstrap begin in WAITING_APPROVAL; separate tenant admin approves canonical payload hash | Self-approval and hash mismatch protection added; awaiting PR CI |
| Retired Node Agent runner | Historical implementation only; superseded by independent Cloud Control, EPH and Target runtimes | Not part of current runtime; old package, image and deployment path must remain absent |
| EPH safe operations | Host preflight; cluster-plan validation for provider versions, network/image references, BMH role capacity, boot MAC, root-device hints, network-data and credential references; dynamic CAPI Cluster/Machine and Metal3 BareMetalHost read-only inspection | Logic/contract tests added; no live management cluster tested |
| Target cluster safe operations | In-cluster ServiceAccount GET requests for Kubernetes version, nodes, namespaces, pods/events/services; sanitized resource summaries, readiness and warning-event summaries | Unit tests added; no live target cluster tested |
| CAPI/Metal3/Ironic provisioning | Version-aware declarative adapter, resource writes, Ironic/BMC lifecycle and target-agent bootstrap | Not implemented; must wait for exact target version/CRD and credential verification |
| Production agent identity | mTLS or short-lived workload identity, certificate rotation and external secret delivery | Development one-time bearer token only; production deployment not verified |
| Vue infrastructure console | Reference-style dark navigation, project-scoped dashboard, EPH/Target enrollment, heartbeat, typed command dispatch, command history, approval hash and EPH cluster-plan wizard | Dashboard and navigation passed run 41423783202; cluster-plan wizard and pod rollout additions are awaiting newer CI |

| Cluster delivery orchestration | Persistent ClusterDeployment; EPH preflight → automatic cluster.plan; plan result/hash persistence; cancellation and idempotency | 5 API orchestration tests passed in run 41425741918. Workflow intentionally stops at PLAN_READY; no provisioning write is issued |
| Kubernetes agent deployment | Separate EPH/Target Deployments, ServiceAccounts, read-only RBAC, non-root security context, readiness/liveness checks | Templates and probes passed repository CI; YAML/application not yet tested against a real management or target cluster |

| Plugin registry | Versioned tenant connector catalog, closed tool schemas, admin review, project installation, explicit permission grants, version pinning and credential-reference connections | 8 registry API tests passed in run 41426913466. Metadata and connection references only; executor and real connectors are not implemented |
| Plugin executor / SDK | Isolated execution, network policy, tool router, schema validation at invocation | Not implemented; registry installation does not execute plugin code |
