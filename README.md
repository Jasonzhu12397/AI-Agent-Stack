# AI Agent Stack

A **multi-tenant, multi-Agent AI SaaS platform** for building, publishing, orchestrating and governing AI Agents — with a built-in three-Agent infrastructure control plane for deploying real bare-metal Kubernetes clusters.

AI Agent Stack is not a single chatbot or a collection of disconnected Agent demos. It combines a SaaS application runtime for AI Agents with an infrastructure runtime that can turn approved physical servers into a working Kubernetes control plane and data plane.

**Current release: `v1.1.0`** — see [docs/release-v1.1.0.zh-CN.md](docs/release-v1.1.0.zh-CN.md) / [docs/release-v1.1.0.en.md](docs/release-v1.1.0.en.md), [CHANGELOG.md](CHANGELOG.md) and [LICENSE](LICENSE) (Apache-2.0).

## Development documentation

The current product direction, architecture boundaries, Chat UI interaction contract,
Project templates and creation flow, execution modes (including External AI),
model endpoint security, Agent/Workflow/Plugin governance, infrastructure Agent
lifecycle, and verification requirements are maintained in
[AI Agent Stack Development Plan 2.0](docs/development-plan-2.0.zh-CN.md).

The 2.0 plan explicitly separates implemented code, tested behavior, pending
work, and hardware/E2E acceptance. In particular, the Project selector and
Execution Environment selector are separate concepts: a Project scopes data
and permissions; an execution target selects the runtime. External AI must not
receive infrastructure-control tools by default. Do not treat UI templates as
created Projects or a configured connector as a working integration.

## Key custody and local KMS

The platform master key that seals connector, payment and model credentials is
resolved from exactly one source: a local KMS unwrap endpoint, a private file, an
environment value or a systemd credential. KMS takes precedence; ambiguous
sources are rejected.

The optional `kms` Compose profile runs a Rust KMS with a 32-byte KEK and a
wrapped 48-byte data key. The API receives only the unwrapped data key in memory.
KEK rotation is online and transactional through the authenticated `rewrap`
endpoint and the one-shot `kms-rotate` service; the data key value and the API
process stay unchanged. The backend overview probes the authenticated KMS status
route and shows whether it is reachable plus the truncated KEK fingerprint, so
an operator can confirm a rotation without reading a key. Data-key rotation still
requires re-sealing and an API restart. This is software key custody, not an HSM or a cloud KMS control plane.

Read [docs/master-key-custody.md](docs/master-key-custody.md) and
[deploy/kms/README.md](deploy/kms/README.md) before operating it.

## Current delivery status (2026-12-11)

The authoritative current gap register and acceptance rules are in
[Development Plan 2.0](docs/development-plan-2.0.zh-CN.md#2026-12-03-documentation-status-update)
and [Verification Matrix](docs/verification-matrix.md#current-main-status-snapshot-2026-12-03).
The reviewed baseline is the latest `main`; exact capability status and its
automated-versus-real-environment boundary live in
[`capability-status.md`](docs/capability-status.md).

Do not read a planned UI item, template, adapter, mock, dry-run or unit test as
proof of a complete integration. Project creation and persistence, all five
Execution Targets, External AI protocol integrations, model endpoint security,
Agent/Skills/Plugin/Workflow lifecycle, token-budget concurrency, subscription
billing, real CAPI/Metal3/Ironic handoff and physical SR-IOV/DPDK acceptance
must be reported using the shared status vocabulary and evidence policy in the
development plan. The infrastructure lifecycle is not considered physically
verified until the EPH-to-Target sequence and postflight have run against the
required real cluster and hardware environment.

The SaaS API remains Rust/Axum-only. Python Agent/tooling code is not a Python
web API fallback; historical Django/FastAPI migration notes are not the current
runtime architecture.

## Platform overview

| SaaS capability | What the platform provides | Current state |
| --- | --- | --- |
| Agent management | Agent definitions, versions, publishing and run records | Code baseline |
| Multi-Agent teams | Team definitions, specialists, coordinator synthesis, parallel fan-out and router dispatch | Code baseline; sequential, coordinator, parallel and router strategies |
| Multi-step orchestration | Workflow nodes: `start`, `llm`, `agent`, `condition`, `knowledge_search`, `tool`, `approval`, `loop`, `end` | Parallel any/all joins, single-approver approval resume and bounded checkpointed loops implemented |
| Coding Workbench | Repository-scoped runner tokens, queued coding objectives, atomic runner leases, a human review gate and retry, with evidence (diff, tests, commit, pull request) | Code baseline; internal replacement for the external Qoderwork lifecycle, see [docs/coding-workbench.md](docs/coding-workbench.md) |
| Model access | OpenAI-compatible model gateway, chat and embeddings | Code baseline; configured chat fallback chains execute through a different provider, automatic routing beyond that chain pending |
| Tools and integrations | HTTP, OpenAPI and MCP Streamable HTTP tools with session and SSE handling, OAuth refresh, review and permission grants; MCP metadata screening, source-commit pinning, schema-digest pinning, manual host confirmation and tenant egress enforcement | Code baseline; local stdio container mode is implemented but not live-verified without a container runtime, and per-process Streamable-HTTP session pooling is implemented while cross-replica pooling is pending. See [docs/mcp-security.md](docs/mcp-security.md) |
| Knowledge and RAG | One shared project vault across every agent; knowledge bases are storage shards; Qdrant collections versioned per embedding model and dimension | Shared vault API, MCP tools and external-agent grounding implemented; real Qdrant chain pending validation. See [docs/shared-knowledge-vault.zh-CN.md](docs/shared-knowledge-vault.zh-CN.md) |
| Asynchronous execution | PostgreSQL-backed Worker claims, leases, heartbeats, retries and cancellation | Code baseline |
| SaaS tenancy | Tenants, projects, `admin/editor/viewer` roles and server-side isolation | Code baseline |
| Usage governance | Per-tenant token budget reservation, settlement and overspend protection | Pending validation under real concurrency |
| Key custody | Source-selected platform master key, local Rust KMS, authenticated unwrap and online KEK rotation | Code baseline; software custody, no HSM/cloud KMS control plane |
| Audit | Tenant and global chained-hash audit records with verification APIs | Code baseline |
| Infrastructure delivery | Cloud Control, EPH and Target Agents for CAPI/Metal3/Ironic bare metal, plus KubeVirt VM workloads inside the target cluster; provider-backed remote VMs are out of scope | Pending real hardware validation |
| Image supply chain | Central Container Image Registry: digest-only registration, scan and signature gates, staged promotion, digest-pinned pull plans for EPH and Target | Code baseline; registry is a mandatory capability, see [docs/container-image-registry.md](docs/container-image-registry.md) |
| BMC firmware lifecycle | Redfish `UpdateService` inventory, administrator-only `SimpleUpdate`, idempotent jobs, task-monitor polling and audit | Code baseline; physical BMC validation pending |
| Control workspace | Installation-scoped projects with versioned skills, referenced plugins, tasks, DAG workflows and leased work claimed by Agents | Code baseline; control plane stores manifests, Agents execute |
| Software engineering agent | Static project understanding, approved multi-file patches, review, static and measured (cProfile) performance, tests, debugging, git, security, OpenAPI, docs, deployment drafts, schema-validated model planning and concurrent role collaboration | Code baseline; provider calls require explicit environment configuration |

Subscription billing and plan management are implemented: plans, orders, tax, invoices, refunds, renewal mode, dunning and grace-period expiry. Provider-side automatic charging with stored payment tokens is **not implemented**, so a lapsed auto-renewal becomes `past_due` and enters dunning instead of being charged silently. The platform does not claim to be a production-complete commercial SaaS.

## Multi-Agent architecture

AI Agent Stack has two cooperating multi-Agent runtime families.

### 1. Application multi-Agent runtime

- **Platform API** (`apps/rust-api`): the sole SaaS HTTP/API runtime, implemented in Rust with Axum. It owns authentication, tenant/project authorization, Agents, Workflows, models, knowledge, connectors, deployments, approvals, token budgets and audit. The legacy Python API is retired and is not supported as runtime or fallback.
- **Web Studio** (`apps/web-studio`): Vue 3 operator workspace with a persistent
  left rail and a full-surface Control Agent chat column — thread-level
  execution target, reasoning effort, goal and plan-first settings, file and
  knowledge-base attachments, and scheduled turns.
   The chat executes what the composer selects: the control-plane
  tools and the capability of every chosen skill or plugin are offered to the
  model, run through the real connector transport, and recorded per call on the
  assistant message. `Cloud computer` / `Local computer` selects where the
  tools run: local turns lease read-only probes on an enrolled local runner
  (`apps/local-agent`), and the plugin menu lists the connector catalog
  (企业微信 / 地图 / 天气) with the endpoint each one still needs. See
  `docs/chat-workspace.md`. The rail and the column together
  cover Agent Studio, Workflow Studio (visual DAG canvas with node inspector and
  edge editor), Model Manager, Integration Hub, Knowledge Base, Infrastructure
  Agents, Metal3 Fleet with a four-step one-click cluster deploy wizard, Redfish firmware management, Image Registry,
  Governance, Audit, Organization and Scheduled tasks. The whole SaaS interface switches between
  English and Chinese through the central locale engine, persisted per browser
  and backed by Element Plus locale packs.
- **Agent Teams**: a project-scoped team publishes a versioned roster and one strategy: `sequential`, `coordinator`, `parallel` fan-out or `router` dispatch. Publishing materializes an immutable Workflow version made of `agent` and routing nodes, so every team run reuses the same lease, token-budget, retry and audit machinery as ordinary Workflows. Runs are idempotent by `Idempotency-Key` and expose per-member step records. See `docs/agent-teams.md`; members with plugin tools are rejected until per-member tool approvals exist.
- **Model gateway**: OpenAI-compatible chat and embeddings endpoints with retry classification. `fake` exists only for tests.
- **Integration Hub**: connector catalog, project installation, explicit grants, credential references, HTTP/OpenAPI tools and MCP tool discovery/import. Newly discovered MCP tools remain disabled until reviewed.
- **Coding Workbench**: a project editor adds an HTTPS repository and receives a one-time runner token. Coding objectives queue with an idempotency key; a runner such as Pi agent claims one run under a 15-minute lease, appends logs and reports a diff, test report, commit and pull request. Expired leases requeue work, and a rotated token immediately revokes the old runner. A succeeded run stays pending until a project editor approves or rejects it; rejected, failed and cancelled runs can be retried exactly once without rewriting the original evidence. See `docs/coding-workbench.md`.
- **Knowledge/RAG**: document ingestion, embeddings and Qdrant retrieval. Collections are versioned by embedding model and dimension; `reindex_knowledge` supports dry-run and targeted re-embedding.

Platform Agents and Workflows execute in the Platform Worker. They are separate from the three infrastructure Agents that operate clusters and physical servers.

### 2. Infrastructure multi-Agent control system

0. **Software engineering agent** — a CLI/library in `apps/dev_agent` that reads a repository, proposes and applies approved patches, runs tests, analyses crashes and prepares git/security/docs/deployment artefacts; see `docs/dev-agent.md`. Both EPH and Target Pods run it as a default `dev-agent-worker` sidecar over a shared `software-workspace` PVC, and it claims only `kind: "software"` work.
1. **Cloud Control Agent** — runs in the cloud management environment. Owns durable command state, approvals, scheduling, dispatch, status aggregation and failure coordination. It also hosts installation-scoped project workspaces (projects, versioned skills, referenced plugins and leased work items) and single-approver patch approvals bound to a work item and SHA-256 payload digest; approvals never gate autonomous EPH/Target deployment work. See `docs/cloud-control-workspace.md`.
2. **EPH Agent** — runs in the temporary EPH Live OS / single-node Kubernetes cluster. Renders bootstrap configuration, applies CAPI/BMO/Ironic/CAPM3, creates BMH and target-CAPI resources, and records source-side identity evidence.
3. **Target Agent** — runs as three replicas on the target Control Plane with Kubernetes Lease leader election. Owns Target takeover, CAPI Pivot (`clusterctl move`), BMH migration, EPH cleanup, worker provisioning, NTP attestation and data-plane readiness.

There is no per-Worker Agent and no Network Inventory Agent DaemonSet. Worker facts come from Kubernetes, CAPI, Metal3 and approved infrastructure APIs.

## End-to-end architecture

```text
Users / Operators
       |
       v
Vue Web Studio  --->  Rust Platform API (Axum: tenants, Agents, Workflows, models, tools, audit)
                              |
                              +--> PostgreSQL
                              |
                              +--> Platform Worker
                                     |--> Model Gateway
                                     |--> HTTP / OpenAPI / MCP tools
                                     |--> Knowledge / RAG / Qdrant
                                     |--> Agent and Workflow runs

Cloud Control Agent
       |
       v
EPH Agent (Ubuntu 24.04 LTS Live OS, single-node Kubernetes)
       |
       +--> CAPI + CAPM3 + BMO + Ironic + IPAM
       |
       v
Target Control Plane (Ubuntu 24.04 LTS by default)
       |
       v
Target Agent ---> CAPI Pivot / BMH migration / EPH cleanup
       |
       v
Target Workers ---> Calico eBPF data plane / CNI / SR-IOV
```

## Bare-metal delivery lifecycle

`eph_single_node_ready -> control_stack_ready -> bmh_registered -> bmh_ready -> target_control_plane_applied -> target_control_plane_ready -> target_agent_ready -> capi_pivot_verified -> bmh_registry_migrated -> eph_cleanup_verified -> worker_provisioning -> workers_ready -> network_ready -> completed`

- The EPH preflight reasons about the discovered fleet, records every control-plane/worker assignment with its justification, and derives the BMH host plan plus CAPI cluster spec. Those planning artifacts are allow-listed across checkpoints so later phases do not re-infer roles from a truncated list.
- Cloud Control Agent automatically plans and queues the next command after every successful result whose checkpoint has advanced; retries are deduplicated by phase-scoped idempotency keys.
- A one-minute `cloud-control-reconcile` CronJob replays interrupted auto-advance decisions, starts deployments whose EPH Agent registered late, and never races a queued or leased command.
- Target Control Plane masters become ready before Target Workers are provisioned.
- Target Agent restores its durable checkpoint after CAPI Pivot.
- BMH migration requires exact source/target equality of namespace, name and stable hardware identity, plus verified Target Metal3 ownership.
- EPH cleanup is blocked until CAPI ownership, BMH registry, controller health and credential revocation are positively verified.
- Every external side effect requires idempotency, a durable checkpoint and postflight evidence. Missing or ambiguous evidence fails closed.
- Kubernetes runs with Calico eBPF and kube-proxy replacement; kube-proxy is not installed.
- Target Workers synchronize time only from the Target Control Plane's Ironic internal IP/VIP over UDP/123; external NTP pools and fallback are prohibited.
- Kubernetes Control Plane management uses ordinary NIC connectivity. Pod traffic uses a separate Data Plane, with Multus and SR-IOV/DPDK where required.
- The optional Rook-Ceph storage addon keeps storage traffic off both the control and data planes: Ceph replication uses an `internal` Multus network, Ceph public/client traffic uses an `external` Multus network, and all storage CIDRs and NICs must be disjoint from the control and data contracts.
- Rook-Ceph v1.17.4 manifests and Ceph v19.2.2 images are vendored for offline target installation; the Target Agent installs the operator, waits for a `Ready` CephCluster, then creates the requested block (`ceph-rbd`) and filesystem (`cephfs`) StorageClasses.
- MetalLB and FRR-K8s are a platform Network Fabric addon, not part of the Metal3 bootstrap path. The contract checks both sides of the eBGP peering (Local ASN, peer ASN and peer IP must cross-match), assigns LoadBalancer VIP pools and BGP advertisements only to the ordinary business Bond (bond-data), while keeping bond-control, bond-dpdk and bond-roce isolated, and never puts the Kubernetes API VIP or Registry bootstrap behind MetalLB. The Target Agent applies pinned offline manifests only after SHA-256 verification and keeps the deployment gate closed until every configured BGP session is `Established` and assigned VIP routes appear in successful FRRNodeState running configurations on every eligible node. See `docs/network-fabric.md`.

The complete lifecycle is implemented at code-baseline and mock-test level. Real Live ISO, BMC, IPA, CAPI Pivot, physical Worker and Calico eBPF end-to-end acceptance remain outstanding.

## Open-source operating systems and package repositories

The EPH Live OS, Target control-plane/worker images and KubeVirt guest images all use **Ubuntu 24.04 LTS**. They can be deployed at scale without a paid operating-system subscription or per-node license; Ubuntu Pro is not required. The default package selection uses open-source components only: Ubuntu `main` and `universe`, without `restricted` or `multiverse`.

OS and Kubernetes repositories are required **only while building EPH/Target OS images on a connected build machine**. Pin and mirror or snapshot them with the image build inputs:

```text
# Ubuntu 24.04 LTS (EPH, Target and KubeVirt guest)
deb https://archive.ubuntu.com/ubuntu noble main universe
deb https://archive.ubuntu.com/ubuntu noble-updates main universe
deb https://security.ubuntu.com/ubuntu noble-security main universe

# Kubernetes v1.37 packages (image build only)
deb https://pkgs.k8s.io/core:/stable:/v1.37/deb/ /
```

EPH and Target images are built from the **Metal3 Fleet → OS images** console in
one click. The selected Agent runs the locked fetch/build/verify pipeline and
records the artifact digest and release manifest in its command ledger; no
operator shell step or manual workflow dispatch is required. The OS images must already contain compatible containerd, kubeadm, kubelet and kubectl binaries at Kubernetes **`v1.37.2`**. EPH cloud-init and Target CAPI verify and enable them; they never execute online `apt update` or `apt install`. Bare-metal deployment, cluster expansion and remote image pulls do not depend on public OS repositories or an external container registry.

## Central image registry

Every image the platform runs is catalogued in one internal registry, and
deployments consume digest-pinned references from it. Agents and Kubernetes
clusters never resolve images from the public internet in place.

- **Registration** requires an immutable `sha256` digest; tags are refused.
- **Gates**: a passed security scan makes an image `ready`; production
  promotion additionally requires a signature; promotion walks
  `dev → staging → production` with no skipping.
- **Pull plan**: `pull-plan` lists only ready images as
  `<PLATFORM_REGISTRY_HOST>/<name>@<digest>`, so EPH bootstrap and the target
  control plane resolve one internal host.
- **Ownership**: Cloud Control Agent coordinates build and release, EPH-Agent
  and Target-Agent report usage state for their stage.
- **Configuration**: `PLATFORM_REGISTRY_HOST` (default
  `registry.ai-agent-stack.internal`).

Operator-facing surface: `Image Registry` in Web Studio, backed by
`/api/v1/tenants/<tenant>/projects/<project>/registry/`. Full contract and gates:
[docs/container-image-registry.md](docs/container-image-registry.md).

Architecture deck (two pages: overall architecture and image supply chain):
[docs/media/ai-agent-stack-overall-architecture-v2.pptx](docs/media/ai-agent-stack-overall-architecture-v2.pptx).

## Offline image delivery

The [offline image factory](deploy/offline/README.md) builds repository-owned Cloud Control, EPH and Target Agent images and packages every Metal3, IPA, Kubernetes and Calico image needed at runtime.

```bash
# On a connected build machine
python3 tools/offline_images.py fetch

# With the network disconnected
python3 tools/offline_images.py build --offline
```

- Versions and upstream references live in `deploy/offline/images.json`.
- `fetch` resolves image digests and records SHA256 for archives, binaries, wheels and IPA.
- `build --offline` uses `--pull=false` and `--network=none`; Agent Dockerfiles contain no apt/curl/wget installation path.
- EPH imports all archives into containerd, starts the registry Pod, publishes images and verifies digests before deploying the remaining workloads.
- Remote nodes pull only from the EPH local registry. No Docker Compose infrastructure stack and no external registry are used on EPH or Target nodes.

## Local application development

The Rust API is the only supported SaaS API runtime. Start it directly for local development:

```bash
cd apps/rust-api
cargo run
```

- Rust API: http://localhost:8080/api/v1/
- Liveness: http://localhost:8080/health/live
- Readiness: http://localhost:8080/health/ready — queries the database and
  answers `503` with `{"status":"degraded","database":"unavailable"}` when the
  pool cannot answer, otherwise `{"status":"ready","database":"ok",
  "database_dialect":"postgresql"|"sqlite"}`

The API requires PostgreSQL in production: `APP_ENV=production` refuses any
`DATABASE_URL` that is not `postgres://` or `postgresql://`. SQLite exists only
for the local preview bundle and the Rust test harness. The remaining
environment variables are documented by `apps/rust-api/src/config.rs`. Start Vue Studio separately using its
development instructions. Provision the initial administrator through the
Rust-native identity/bootstrap workflow; there is no legacy Python admin or management command.

**Rust-only cutover:** the legacy Python API, ASGI server, task worker and
Compose schedulers have been removed. The root `Dockerfile` no longer exists. Codespaces start
the Rust API on 8001 and proxy `/api` and `/health` through Vue Studio on
8000. There is no Python fallback or rollback target.

## Three-Agent deployment

See [Three-Agent deployment](deploy/agents/README.md) for image builds, secret requirements, mTLS certificate identities, Kubernetes manifests and rollout checks. See the [Target CAPI Pivot contract](docs/capi-pivot-contract.md) for approval, provider compatibility, controller placement and postflight gates.

Deployment requires three distinct Kubernetes contexts:

- Cloud management cluster (Alibaba Cloud or Tencent Cloud).
- Temporary EPH single-node Kubernetes cluster.
- Target Kubernetes cluster.

Build three independent Agent images and pin each by immutable SHA-256 digest. Apply Cloud Control Agent to the cloud management context, EPH Agent to the temporary EPH cluster and Target Agent to the Target cluster. Target Agent requires three schedulable Control Plane masters.

The Cloud Control API uses PostgreSQL and mTLS. The cloud load balancer must provide TCP/L4 TLS passthrough unless a separately trusted client-certificate identity propagation design is implemented.

## Validation and production status

BMC firmware inventory and `SimpleUpdate` are implemented for HPE, Dell, Inspur, H3C and Lenovo machines with a configured BMC endpoint; other vendors are rejected with `422` before any Redfish call. See [`docs/firmware-management.md`](docs/firmware-management.md). The platform API enforces administrator-only submission, explicit confirmation, HTTPS image URLs, idempotency keys, private BMC IPs and same-origin Redfish task monitors.

Implemented foundations include tenant/project isolation, membership roles, token budgets, chained audit, Agent/Workflow APIs, connector approval, MCP streamable-HTTP runtime, Qdrant collection bootstrap and the three infrastructure Agent state machines. Metal3 physical acceptance runs end to end with `tools/metal3_release_run.py`, which executes every evidence stage, seals a fail-closed release manifest and blocks the release on any failure.

Not yet production-complete:

- Provider-side automatic subscription charging with stored payment tokens. Plan management, orders, tax, invoices, refunds, renewal mode, dunning and grace-period expiry are implemented.
- Third-party MCP stdio server filesystem/network namespace isolation and cross-replica MCP session pooling. Metadata/schema screening, source-commit and schema-digest pinning, manual host confirmation, tenant egress enforcement, the stdio bridge, supervisor resource limits and Streamable HTTP session/SSE support are implemented; a local stdio container mode is implemented with no network, a read-only root filesystem, dropped capabilities and a single workdir bind mount, but it has not been live-verified because this deployment lacks a container runtime.
- Automatic multi-provider routing beyond an explicitly configured chat fallback chain.
- Redis-backed cache/queue coordination; pgvector and S3-compatible object storage.
- Real CAPI/Metal3/Ironic deployment, CAPI Pivot, BMH migration, EPH cleanup and physical Worker acceptance.
- Real SR-IOV/DPDK data-plane traffic validation and Day-2 scale/upgrade/repair operations.

The authoritative code-backed checklist is [Architecture Inventory (English)](docs/architecture-inventory.en.md) / [架构盘点（中文）](docs/architecture-inventory.zh-CN.md). Unit or mocked tests do not constitute proof of physical deployment success.

## Local checks

```bash
python -m pip install -e ".[dev]"
ruff check .
pytest
cargo fmt --manifest-path apps/rust-api/Cargo.toml -- --check
cargo clippy --manifest-path apps/rust-api/Cargo.toml --all-targets -- -D warnings
cargo test --manifest-path apps/rust-api/Cargo.toml
```

Frontend:

```bash
cd apps/web-studio
npm install
npm run build
```

The built bundle can be served from the API listener instead of a separate dev
server, which keeps the browser on one origin (cookies, CSRF and CORS behave as
they do behind the deployment nginx):

```bash
RUST_API_STATIC_DIR=apps/web-studio/dist cargo run -p ai-agent-stack-api
```

`/api`, `/admin`, `/health` and `/metrics` never fall back to the SPA: a mistyped
endpoint keeps returning the JSON 404 instead of HTML.

For a one-container deployment use the `with-studio` image target; the default
target stays API-only and keeps the nginx image from `Dockerfile.web-studio` as
the production web tier:

```bash
docker build -f apps/rust-api/Dockerfile --target with-studio -t agent-stack:single-port .
docker run --env-file .env -p 8000:8080 agent-stack:single-port
```

The cloud compose file already builds that image (`target: with-studio`) and
points `RUST_API_STATIC_DIR` at it, so `api` alone can answer the browser. To
publish its port and skip the nginx sidecar, add the overlay:

```bash
docker compose --env-file .env.cloud \
  -f deploy/docker-compose.cloud.yml -f deploy/docker-compose.single-port.yml up -d
```

The overlay parks `web` behind the `nginx` profile, so the default path above
never runs two web tiers or binds the same host port twice.

## Repository layout

- `apps/rust-api`: Rust/Axum SaaS API, authentication, tenancy, Agents, Workflows, audit and deployment APIs.
- `apps/cloud_control_agent`: cloud-side infrastructure control plane.
- `apps/eph_agent`: temporary EPH bootstrap Agent.
- `apps/target_agent`: Target takeover, CAPI Pivot and data-plane Agent.
- `packages/agent_contracts`: versioned Agent identity, command, lease, checkpoint and result contracts.
- `packages/agent_transport`: mTLS control transport.
- `apps/web-studio`: Vue 3 SaaS operator workspace.
- `deploy/agents`: three-Agent images and Kubernetes deployment assets.
- `deploy/offline`: offline image factory and version manifest.
- `deploy/os-image`: Ubuntu 24.04 LTS EPH, Target and KubeVirt guest OS image factory.
- `eph-iso`: Ubuntu 24.04 LTS EPH Live OS bootstrap assets.
- `docs`: architecture, Agent Teams, image registry, threat model, verification matrix and delivery plans.

## Security baseline

The Rust API enforces authenticated-by-default access, explicit public-route opt-in, server-derived tenant/project scope and role checks. Client-supplied tenant identifiers are untrusted. Model output, retrieved content, Skills, MCP responses and plugin data are untrusted.

No production CAPI Pivot, BMH mutation, EPH cleanup or Worker provisioning is enabled until its adapter, approval boundary, compatibility matrix and physical acceptance evidence are complete.

## Infrastructure network profile

The SaaS UI (`InfrastructureAgentsView`) stores one network profile per project
through `GET/PUT /api/v1/tenants/{tenant}/projects/{project}/infrastructure-networks/`.
Each segment declares its role (`control`, `data`, `storage-internal`,
`storage-external`, `sriov`, `provisioning`), VLAN, MTU, IPv4 CIDR, gateway,
Metal3 IP pool, bond members and host-role bindings.

On save the backend validates that control, data and storage CIDRs do not
overlap, that interface/bond definitions are present, and that every host role
is bound. It then generates:

- role-specific Metal3 cloud-init `networkData` for `control_plane`, `worker`
  and `storage` hosts (`bonds` + `ipv4` entries using `ipAddressFromIPPool`);
- one `ipam.metal3.io/v1alpha1 IPPool` per addressed segment;
- `SriovNetworkNodePolicy` manifests that bind `rootDevices` to VF
  `resourceName`s, including `numVfs`;
- the Target Agent `network_spec` and, when Rook-Ceph is enabled, the
  internal/external storage network mapping.

The cluster deployment payload carries `infra_network_profile`. EPH applies the
generated IPPools and SR-IOV policies together with the CAPI/Metal3 manifests,
so BMH provisioning receives the OS network configuration before the host
boots, while the Target Agent reuses the same control/data separation contract.
