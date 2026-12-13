# Changelog

All notable changes to AI Agent Stack are recorded here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project follows
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

- OS、节点包和 Agent Pod 镜像统一收进 OS images 页，由云控侧 `local_runner` 镜像工厂构建；不再要求 EPH/Target Agent 在线，镜像先于物理机纳管和 Target 集群部署生成。

### Fixed
- Workflow schedule dispatch now casts the due timestamp on PostgreSQL instead of comparing a `TIMESTAMP` column to a text bind, and the claim update casts both timestamps, so the worker no longer logs `operator does not exist: timestamp without time zone <= text`.
- Password login on PostgreSQL could fail with `The sign-in throttle could not be read`: the throttle read an `INTEGER` into `i64`, and the conflict update compared a `BIGINT` epoch to `NOW()`. The queries now cast failures to `BIGINT` and use `EXTRACT(EPOCH FROM NOW())::BIGINT`, so HTTPS login and lockout accounting work on PostgreSQL.
- The migration ledger stores `checksum` as `VARCHAR(64)` and upgrades an existing PostgreSQL `CHAR(64)` column to `VARCHAR(64)`, because `sqlx::Any` cannot decode `bpchar` into a Rust string and a restart failed after the first boot.

### Security
- Post-login navigation no longer trusts the `next` query value. The console accepts only same-origin absolute paths with printable ASCII and rejects absolute URLs, protocol-relative URLs, backslashes and control characters, closing an open-redirect path through `window.location.assign`. Session-expiry redirects now preserve the full current path, so an invitation link survives a re-authentication without accepting an external destination.

### Changed
- KubeVirt and Kube-OVN are no longer separate Fleet pages. They now sit in a single Addons view alongside Rook-Ceph and SR-IOV summaries, because all four are target-cluster addons. Legacy `?fleet=kubevirt` and `?fleet=kubeovn` links open the Addons view.
- The product name shown in the console and browser title is now Nova Agent Studio / Nova 智能体工作室 instead of AI Agent Studio.
- Node bundles now live inside the OS images tab instead of a separate Fleet tab, matching the model where node-files are baked into the node OS artifact. The OS image cards keep the one-click build as the default path: optional node-files, publish, registry and signing overrides moved into a collapsed advanced section, and `?fleet=bundles` still opens the combined OS images view.

### Added
- Workspace-wide Doubao and Qwen providers are now the built-in default models. On boot the API registers `PLATFORM_DOUBAO_KEY` and `PLATFORM_QWEN_KEY` as `platform_pool` providers, seeds their preset model lists, links Doubao's primary model to Qwen as the fallback, and ranks Doubao first and Qwen second when a conversation has no explicit model. The keys stay in the environment as `env://` references, so no secret is written to the database. A missing key simply leaves that provider unavailable until the next restart.
- Streamable-HTTP MCP responses are consumed incrementally and an interrupted read-only request is retried with `Last-Event-ID` at most twice, preserving the pooled session. Mutating calls are never replayed, so `tools/call` cannot execute twice after a dropped stream.

- Tenant capability policy adds a deny-first rule layer before connector execution. Rules can scope by project, connector definition and exact capability, explicit deny always wins, deny-by-default requires a matching allow, policy store failures fail closed, and service identities cannot change the policy that constrains them. The Governance Center can inspect and replace the policy atomically, with project and connector scope selectors.

- Tenant service identities add non-interactive machine credentials for CI, scripts and external agents. Each identity owns a `svc_` bearer token stored only as a SHA-256 hash, inherits the existing tenant and project memberships for authorization, supports optional expiry, role updates, project grants, rotation and revocation, and is managed from the organization console with a one-time token reveal. Integration tests cover creation, bearer authentication, rotation invalidating the previous token, project grant validation, owner-role refusal and revocation.

- Tenant administrators can create email-bound, single-use invitation links. Only the SHA-256 token hash is stored, links expire after seven days, acceptance requires the signed-in user's email to match, the invitation row is claimed with a conditional update so replicas cannot both accept it, and acceptance inserts the ordinary membership plus an audit event in one transaction. The console lists pending invitations and shows the one-time link; recipients accept it at `/accept-invitation`.
- The system overview now reports a redacted MCP Streamable-HTTP session pool snapshot (enabled, TTL, entries and capacity) and the backend console shows it next to the MCP protocol version.

### Added
- OpenID Connect SSO with authorization code + PKCE. Discovery, JWKS and token endpoints use the shared public-target policy; state is a single-use database row bound to an HttpOnly cookie; RS256 ID tokens require issuer, audience, expiry, nonce and verified email; existing active users are linked by verified email and SSO sessions go through the same audited session issuer as password login. The console exposes the SSO button only when OIDC is configured.

### Security
- Public-target SSRF checks now have one implementation. `plugin_host_guard::is_global_ip` delegates to `safe_http::usable_ip`, so plugin registration and invocation inherit the same IPv4-mapped, RFC 6052 NAT64, documentation, discard and reserved-prefix rules instead of maintaining a second predicate that had already drifted and still accepted `64:ff9b::a00:1` and `64:ff9b::7f00:1`.


### Added

- Knowledge bases accept real file uploads at `POST /api/v1/knowledge-bases/{id}/upload/`. A multipart `file` part up to 8 MB is converted to text before the existing document transaction: UTF-8 text/markdown/CSV/JSON/YAML are read directly, DOCX is parsed from `word/document.xml`, XLSX/XLS/ODS sheets become tab-separated text, and PDF text extraction runs behind `catch_unwind`. Unknown binary formats are refused, and the extracted title, format and original filename are carried in document metadata. The console now offers a file picker next to the text form, shows the selected file, defaults the title to its stem and calls the same upload endpoint. A generated PDF fixture is extracted in unit and multipart integration tests, and a compressed office archive that would expand beyond 32 MB is refused before parsing.

- Connector `multipart/form-data` operations now accept one base64 file object per field (`{"filename":"...","content_type":"...","base64":"..."}`) up to 384 KiB decoded, reject path separators, control characters, non-plain MIME types and oversized parts, and the console renders a file picker for those arguments. OpenAPI `format: binary` properties are imported as this object schema instead of an unusable string.

- MCP streamable-HTTP sessions are pooled per tenant, project, installation, endpoint and credential hash, so repeated tool calls skip the initialize handshake for up to `MCP_SESSION_POOL_TTL_SECONDS` (default 120, maximum 600, zero disables). A cached session rejected with a 4xx status is discarded and the call retries once with a fresh handshake. The pool is bounded to 64 entries and stores only the server-issued session id.
- Workflow loop nodes now accept an HTTP body, so a run can poll an endpoint up to ten times. The loop stops early when the HTTP response's parsed JSON body carries `continue: false`; missing or malformed flags keep polling rather than ending the loop silently.

### Fixed

- Coding Workbench reads and writes failed on PostgreSQL because `sqlx::Any` cannot decode `TIMESTAMPTZ` and rejects text binds into it. A new PostgreSQL migration converts the repository, run and run-event timestamp columns to RFC 3339 text with a `USING` conversion that preserves existing rows; the API keeps its string binds, and a PostgreSQL integration test creates a repository, queues and claims a run, appends an event and reads the stored timestamp.
- Workflow run-log inserts bound an RFC 3339 string to a `TIMESTAMP` column. SQLite accepted it, PostgreSQL rejected the statement, and the error was discarded, so `core_workflowrunlog` stayed empty on PostgreSQL even though the console polls it. The insert now uses `CURRENT_TIMESTAMP`, which both backends type correctly, and a failed append is logged instead of silently ignored. A PostgreSQL integration test inserts a log and reads the stored timestamp back.

### Security

- A PostgreSQL token-budget test now starts two 80-token reservations at once against a 100-token daily limit and asserts exactly one succeeds, the other receives `TENANT_TOKEN_BUDGET_EXCEEDED`, and the reserved total remains 80.
- Tenancy tests now exercise a workflow id across tenants: detail, draft update, validate, publish and run listing all answer 404 to an owner of a different tenant, while that owner can still list the workflows of their own tenant.
- Every cookie-authenticated unsafe request now passes a router-level CSRF guard before any handler runs. A `sessionid` cookie without a matching masked `x-csrftoken` is refused with `403`, while bearer-only callbacks, agents, runners and webhooks carry no session cookie and stay exempt. Admin forms keep their hidden-field check. Tests cover a missing header, a valid masked token and a bearer request without a session cookie.
- External AI probes, OAuth token exchange, A2A polling and delegation now connect to the exact public addresses validated for the URL. `safe_http::PublicTarget` pins the hostname with `ClientBuilder::resolve_to_addrs`, refuses redirects and ignores proxies, closing the DNS-rebinding window between validation and connection. OAuth token endpoints get their own pinned client.
- Browser responses now carry `X-Content-Type-Options: nosniff`, `X-Frame-Options: DENY`, a same-origin referrer policy, a permissions policy, COOP and a strict CSP that only permits same-origin scripts. `/api/` and `/admin/` responses are `no-store`, and HSTS is added only for HTTPS traffic. The admin confirmation dialogs moved to a same-origin script because the CSP no longer allows inline handlers.
- Outbound URL checks now unwrap IPv4-mapped and RFC 6052 NAT64 IPv6 addresses before applying private and metadata rules, strip IPv6 literal brackets before parsing, and reject IPv6 literals consistently in the secure HTTP and BMC endpoint validators.
- Plugin HTTP, MCP and protocol calls no longer skip the public-host guard in debug builds. Loopback connectors require an explicit `AI_AGENT_STACK_ALLOW_PRIVATE_PLUGIN_ENDPOINTS=1` opt-in, so an accidentally exposed debug binary is not an SSRF proxy.
- Admin and audit CSV exports neutralise spreadsheet formulas before quoting, covering values that begin with `=`, `+`, `-`, `@` or whitespace-prefixed variants.
- Chat attachment uploads now reject empty, oversized or control-character multipart boundaries, and parse an empty file part without slicing a range backwards and panicking.
- All external HTTP response bodies are read through one streaming limiter. The cap is checked on every chunk before buffering, so missing or forged `Content-Length` cannot force an oversized response into memory. OAuth token exchange, probe, delegation, A2A polling, plugin/MCP calls, OpenAPI import, lab probes and model provider verification share the same reader.

- Day-2 worker scale-down now drains before it shrinks. The Target Agent lists the CAPI Machines owned by the MachineDeployment, maps them to Node names, refuses control-plane nodes, cordons and drains each selected worker with `kubectl drain --ignore-daemonsets --delete-emptydir-data`, then patches `spec.replicas`. A failed drain uncordons previously drained nodes and never patches; simulation plans report `drain_required`.
- KubeVirt VM networks now use a namespace-local Kube-OVN `NetworkAttachmentDefinition` plus a matching attachment subnet (`provider: <name>.<namespace>.ovn`), so a VM NIC allocates an overlay address instead of pointing at a bare subnet name. VM creation verifies that the selected attachment exists in the VM namespace before applying the manifest and reports `kube_ovn_network_attachment_not_found` otherwise.
- Kube-OVN defaults to a VXLAN overlay: `tunnel_type: vxlan` (or `KUBE_OVN_TUNNEL_TYPE=vxlan`) rewrites `TUNNEL_TYPE` on `ovs-ovn` and `--network-type` on the controller and CNI server, so KubeVirt VMs attach an OVN subnet over VXLAN. Geneve remains selectable. The vendored manifest is also VXLAN, and the installer rewrites any explicit Geneve manifest to the requested tunnel. The Metal3 Kube-OVN tab can create and safely delete VPCs and can create or delete namespace-local VM networks, the VM form selects a discovered network attachment, and the console reports the live overlay tunnel so a non-VXLAN cluster is visible before VM networks are added. VPC deletion refuses the default VPC and any VPC still referenced by a subnet.
- Metal3 deployment accepts a site LLD network design (YAML, JSON or CSV), normalizes it server-side, and falls back to a built-in VLAN profile when no LLD exists.
- Image Management now exposes the built target OS images as a project catalog; the deploy wizard selects a published image URL and passes it as `image_url`, closing the CAPI boot-image gap.
- Cluster deployment creation now validates `image_url` server-side and rejects missing or credential-bearing boot URLs before queueing work.
- Site LLDs that omit storage are now accepted: control/data-only profiles render without a storage role, while explicitly declared storage networks still require a storage host binding.
- Metal3 deploy wizard now reads saved network, NTP, Ironic and eligible-fleet defaults from a native server endpoint instead of reconstructing them in the browser.
- Offline OS image factory: `deploy/os-image/profiles.json` defines Ubuntu
  24.04 LTS profiles for EPH live ISO, bare-metal Target nodes, KubeVirt Target
  nodes and KubeVirt VNF guests. `packages/os_image_factory.py` bakes kubeadm,
  kubelet, kubectl, containerd, runc, crictl and CNI plugins from the single
  `deploy/offline/images.json` lock, installs the profile packages, writes
  containerd/kubelet/CNI configuration and checks the result before writing a
  SHA256 release manifest. Identity, kubeconfig, certificates and EPH bootstrap
  material are rejected at build time and arrive only at boot.
- Metal3 now has a four-step **Deploy cluster** wizard in the Fleet console:
  cluster basics, infrastructure defaults, bare-metal fleet confirmation and
  review. One click creates the deployment, reuses the project network profile
  and the last deployment's NTP/Ironic values, then tracks the automatic
  eight-stage pipeline from the real deployment and command ledger. The
  advanced Ironic workload editor stays collapsed unless the project needs it.
- Cloud Control, EPH and Target Agent Pod images can be built from the Metal3
  Fleet console in one click. The new Pod images tab dispatches
  `eph.pod_image.build` or `target.pod_image.build`; the Agent invokes the
  Python image builder, derives kubectl and clusterctl versions from the offline
  lock, builds all three images for `linux/amd64`, verifies each sha256 digest
  and writes digest-pinned archives plus `pod-images.manifest.json`. Mutable
  `latest` tags and relative output paths are rejected. An optional **Push the
  three images to the registry** switch loads each archive, pushes the immutable
  tag and records the registry digest, so the console returns references ready
  for `deploy_agents.py`. The obsolete manual `os-image-build.yml` dispatch
  workflow is removed; the console is the only supported image-build entry
  point.
- EPH and Target OS images can be built from the Metal3 Fleet console in one
  click. The Agent runs `eph.os_image.build` or `target.os_image.build`, which
  fetches locked Ubuntu assets, builds and verifies the image, and persists the
  artifact digest and release manifest in the command ledger.
- KubeVirt VMs can use a persistent CDI root disk instead of only
  `containerDisk`. `root_disk` supports registry, HTTPS, existing PVC and blank
  DataVolume sources, plus an optional `cloudInitNoCloud` volume; creation
  waits for the DataVolume and VMI Guest Agent before reporting ready. The
  legacy container-disk payload remains available.
- KubeVirt VMs can be deleted with `target.kubevirt.delete`; the operation
  deletes the `VirtualMachine`, uses `--ignore-not-found` so a retry converges,
  and requires approval like the other mutating VM commands.
- Kube-OVN now creates networks as well as observing them:
  `target.kubeovn.create_vpc` and `target.kubeovn.create_subnet` apply
  `Vpc`/`Subnet` CRDs with server-side apply. Subnet CIDR, protocol, gateway
  address family and containment, and provider are validated before the API
  call, so an invalid request cannot create a half-configured network.
- SR-IOV networks can declare `data_plane: dpdk`. The contract normalizes it to
  `vfio-pci` and renders `SriovNetworkNodePolicy.spec.deviceType` accordingly,
  so the SR-IOV operator binds VFs for userspace DPDK instead of handing them
  back to the kernel; `dpdk` on a non-SR-IOV role is rejected.
- Plugin `max_concurrency` is now cluster-wide. Every capability invocation
  takes a short database lease, counted under a lock on the plugin coordinator
  row, so multiple API replicas cannot each run the configured limit. Expired
  leases are pruned and a lost lease store fails closed with
  `CAPABILITY_CONCURRENCY_UNAVAILABLE`.
- Third-party MCP security gates: tool names, descriptions and nested schemas
  are screened for instruction injection, hidden characters, secret access and
  command surfaces on every handshake and at plugin registration. External MCP
  registration requires a reviewed repository URL and full commit id, an
  explicit remote-host confirmation, and tenant egress-policy coverage. The
  successful connectivity test pins the canonical schema digest, and a later
  `tools/list` that differs is rejected until an administrator re-tests.
  `mcp_stdio_supervisor --container-image` additionally runs a local stdio
  server with no network, a read-only root filesystem, dropped capabilities,
  no-new-privileges, PID/memory/CPU caps and one workdir bind mount; an
  integration test records the exact runtime arguments through a shim, while a
  live container launch remains unverified because the deployment has no
  container runtime. Plugin Studio import screens the raw MCP `tools/list`
  response before storing any discovered description, and publishing an MCP
  import now requires the same repository URL, full commit pin and explicit
  host confirmation as the external-agent registry. Every MCP plugin invocation
  re-lists the remote tools, screens them, and compares the canonical digest
  with the import pin before calling. Container mode now refuses a mutable image
  tag unless `--allow-mutable-image` is explicitly supplied. When no container
  runtime exists, `mcp_stdio_supervisor --namespace-isolation` execs the server
  under private user, PID, network, IPC, UTS and mount namespaces; it fails
  closed without `unshare`, skips the host-wide `RLIMIT_NPROC` (which breaks
  `unshare --fork` on a busy host), and does not hide the host filesystem tree.
- Agent-node LLM tool calls now run as the run creator and return the
  `approval_id` of a parked high-risk call instead of failing anonymously.
  An approved approval can also be consumed automatically by a later call with
  the same requester, capability, installation and canonical argument hash,
  so a workflow or agent retry no longer has to resend the id; explicit
  `approval_id` remains supported and a consumed approval still cannot replay.
- Chat and scheduled-chat calls now execute the configured
  `fallback_model_id` chain when the primary provider returns 408, 425, 429 or
  a 5xx response. A fallback may use a different provider and credential, the
  chain is capped at three hops with cycle detection, token reservations remain
  per attempt, and the assistant usage records `fallback_attempts` and
  `fallback_from`. The model test endpoint stays on its selected model.
- Workflow `tool` and marketplace-agent nodes no longer dead-end on a
  high-risk capability. They invoke as the run creator, surface the 15-minute
  `approval_id` in the node error, and accept `config.approval_id` on a later
  run once a second tenant administrator approves the exact argument hash. The
  agent-node LLM tool-call loop still passes no requester and remains
  fail-closed.
- The backend console now probes the authenticated KMS status route when the
  master key comes from KMS. It reports reachability, the wrapped-key version
  and the truncated KEK/data-key fingerprints, never key material, so the
  Key custody card can confirm a rotation from the running API.
- HTTP MCP connectors now keep the session created by `initialize`: the
  `Mcp-Session-Id` response header is validated and sent on the initialized
  notification and on `tools/call`, so stateful Streamable HTTP servers no
  longer reject the second request. The client advertises both JSON and
  `text/event-stream`, extracts the final JSON-RPC event from an SSE response,
  and accepts 202/204 notification acknowledgements without trying to parse an
  empty body.
- The local KMS exposes an authenticated `GET /v1/status` endpoint that reports
  the wrapped-key version plus truncated SHA-256 fingerprints of the active
  KEK and data key. It returns no key material, so an operator can confirm a
  rotation or compare replicas without reading secrets.
- Capability approvals now notify the other tenant administrators when a
  high-risk call is parked, and notify the requester when the call is approved
  or rejected. Governance gained a Pending/History switch, a status column and
  an expired badge for approvals whose 15-minute window closed before anyone
  acted, so a parked call is neither silent nor endlessly "pending".
- Capability approvals now retain the requested arguments sealed with the
  platform master key, so an approving administrator can review the exact
  target instead of only a hash. Token, secret, credential, password, API-key
  and private-key fields are redacted before the request is shown, the
  encrypted payload is never returned to the requester, and payloads above
  16 KiB are not retained. Migration `0031_capability_approval_arguments`
  adds the column.
- The backend console now loads its system-overview route and reports key
  custody: the configured master-key source, whether a key is configured and
  whether online KEK rotation applies. Migration timestamps are cast for the
  SQLite Any driver so the migration ledger is no longer empty on SQLite.
- High-risk connector calls are no longer an unconditional dead end. The first
  call creates a 15-minute approval bound to the requester, connector
  installation and canonical argument hash; a second tenant administrator
  approves or rejects it from Governance, and the original caller retries once
  with `approval_id`. Consumption is atomic, so an approval cannot be replayed
  against a different argument body. REST and MCP callers use the same gate;
  workflow and agent-runner calls stay fail-closed until they can carry an
  approval id.
- Audit CSV exports are now streamed row by row instead of buffered behind a
  100,000-event rejection cap, and spreadsheet formula prefixes (`=`, `+`,
  `-`, `@`, tab and carriage return) are neutralised. The audit console and the
  global authentication chain both support text, outcome and date filters with
  pagination, and export reuses the active filters.
- `docker compose --profile kms` starts a local Rust KMS service: the KMS keeps
  a KEK and a wrapped 48-byte data key, and the API receives the unwrapped key
  over an authenticated request instead of mounting it. Empty environment
  placeholders no longer conflict with a file or KMS source. This is software
  key custody, not an HSM or cloud KMS control plane. The authenticated
  `rewrap` endpoint and one-shot `kms-rotate` Compose profile rotate the KEK
  online: the data key is re-wrapped without changing its value, so the API
  keeps running. Data-key rotation still needs re-sealing and an API restart.
- Plugin `max_concurrency` is enforced as admission control, and audit chains
  can be anchored with signed external checkpoints via `tools/audit_anchor.py`.
- Bare-metal nodes now follow one explicit time and offline contract. EPH and
  target agents are labelled and configured as Pod runtime workloads. The EPH
  Live OS synchronizes only approved external NTP, control-plane nodes serve
  worker networks from four network planes (Kubernetes init, data/external,
  Rook-Ceph storage init and storage external), and workers accept a list of
  Ironic internal NTP addresses instead of exactly one. Chrony scripts rely on
  binaries baked into the node image and fail closed when `chronyd` is missing.
  CAPI templates check `kubeadm`, `kubelet`, `containerd`, `kubectl` and
  `chronyd` before kubeadm and embed the rendered chrony configuration. One
  shared topology validator now rejects missing, duplicate, overlapping or
  mis-paired worker planes for both CAPI rendering and Target Agent NTP
  attestation. The
  target-agent image now bundles `clusterctl`, and pivot runs with
  `CLUSTERCTL_DISABLE_VERSIONCHECK=true` so an air-gapped deployment never
  contacts GitHub. KubeVirt VM inventory and virt-launcher usage are reported
  by both local and external K8s agents, and the workbench aggregates the
  latest snapshot per node instead of showing only one node's VM count.
- The console overview is now one product dashboard: platform health, project
  metrics, recent execution, infrastructure agents and entry points share a
  single full-width surface behind a control-plane banner that carries the
  live engine state, project scope, the primary run action and refresh. The
  infrastructure panel now explains how to enrol the first EPH or target
  agent instead of leaving an empty illustration. It also reports
  execution quality (success rate, median end-to-end latency, settled and
  in-flight counts) and draws the latency of the last eight finished runs from
  the task records, so operators can see throughput and tail latency without
  a separate metrics store. A resource strip adds host, cloud VM and K8s
  cluster KPIs from the Fleet, Cloud VM and ClusterDeployment APIs, with zero
  values shown as zero rather than replaced by sample data. Agent nodes now
  report host CPU, memory and disk samples plus K8s node readiness and usage
  to the control plane, and the overview cards show the latest measured
  percentages instead of static counts. Local agent enrolment also writes an
  empty client-certificate fingerprint so SQLite no longer rejects node
  registration. Host cards now draw CPU, memory and network trends from the
  last 50 agent samples, and when a virtual NIC does not expose a link speed
  the card reports measured throughput instead of inventing a percentage.
- The Metal3 surface gains a BMC Management tab and a dedicated `/bmc` entry:
  endpoint, credential and trust references, TLS policy, identity and power
  state are visible per persisted machine, with register/edit, power and
  firmware actions reusing the audited MCP dispatcher. Empty projects get an
  explicit BMH-inspection ingestion path instead of a fabricated BMC row.
- Kubernetes gets a first-class inventory at `/kubernetes`. Managed
  ClusterDeployments and external clusters enrolled as `target_cluster` Agents
  share one view, with node readiness, CPU and memory trends. External
  onboarding issues a one-time enrollment token and a read-only collector
  command; the collector never stores a kubeconfig and cannot execute writes.
  The workbench K8s KPI now counts external clusters, while bare-metal host
  counts only persisted machine records rather than agent nodes.
- Remove the retired OpenStack Nova cloud VM integration end to end: the Rust
  provider client and `/cloud-vms/` routes, the web console page and rail
  entry, the API client types, the provider configuration surface and the
  `core_cloudvminstance` table. The workbench VM card now derives its counts
  and trends exclusively from Agent telemetry, and KubeVirt VM operations stay
  in the Metal3/Kubernetes surfaces.
- Self-service registration accepts an email address or a phone number. A new
  member receives an owner tenant and a default project in the same
  transaction, together with the connector catalogue and enabled built-in
  connectors, and the console exposes `/register` beside the sign-in form.
  `PLATFORM_ALLOW_SELF_REGISTRATION=0` closes the endpoint for managed
  deployments.
- Doubao is a first-class model provider preset (Ark OpenAI-compatible
  endpoint, `PLATFORM_DOUBAO_KEY`), so it appears in Platform accounts next to
  Qwen and the other providers.
- The plugin catalog lists Amap, Baidu Maps, China Railway 12306, DiDi, mainland
  public services and the WeChat Official Account connector. Each declares its
  capabilities and endpoint environment; a deployment supplies the connector
  endpoint to enable live calls. Personal WeChat accounts have no official API
  and are not marketed as supported.
- The control-plane overview uses larger type and spacing across its banner,
  metrics, panels and task rows, and the shell widens to 1560px.

- Payment credentials can be validated offline and probed against the live
  provider: a signed query for a random trade number proves that the merchant
  key, serial number and platform certificate are accepted without charging.
  The console exposes both checks in the credentials dialog.
- Staff permissions are Rust-native and per table. `rust_admin_grant`
  replaces Django's `auth_permission` rows, `/admin/permissions/` grants
  view/change/delete access, and a staff account without rows keeps the legacy
  full-access behaviour.
- A2A agent cards expose one capability per declared skill, and invocation
  forwards the selected skill in the message metadata.
- Password sign-in is rate limited through the durable `rust_login_throttle`
  table: ten failures per username or thirty per client IP inside five minutes
  return `429 AUTH_RATE_LIMITED` with `Retry-After`. Every replica shares one
  budget, and a successful login clears both rows.
- The task worker marks token reservations past their lease as `expired`
  instead of leaving abandoned work in `reserved` forever; historical reserved
  counts stay intact while quota and dashboards stop treating them as open.
- A provider-paid order is settled even when its callback was lost: status
  polling and the expiry sweeper re-query the provider, verify the amount and
  apply the grant once (`billing.order.reconciled`).
- A background sweeper closes abandoned unpaid orders after a configurable
  TTL. It queries the provider before closing, never touches a paid trade, and
  records `billing.order.expired` in the audit chain.
- HTTP clients trust the host's native CA store instead of a bundled Mozilla
  list, so deployments behind a corporate or cluster TLS proxy can reach
  geocoding, routing, weather and payment endpoints. Connector errors now
  include the full source chain, and the public-service integration test passes
  locally as well as in CI.
- `/metrics` serves low-cardinality Prometheus counters, in-flight requests and
  average latency; a nightly workflow runs the ignored public-service tests.

### Removed

- The legacy Python API, ASGI server, task worker and Python Compose
  schedulers are removed. Every platform API, migration and background
  dispatcher now runs in the Rust service; there is no Python fallback,
  proxy mode or rollback target. Offline tooling reads the platform database
  directly through `tools/platform_state.py` and resolves BMC credentials
  through `tools/bmc_credentials.py` instead of importing the Python API.

### Fixed

- PostgreSQL startup reached `0026_node_bundles` and aborted because the
  migration used SQLite/MySQL `datetime`; the column type is now portable
  `TIMESTAMP`, and migrations `0026` through `0032` were scanned for the same
  dialect leak.
- `chat_api.rs` still called the refactored model fallback helper with the old
  positional arguments, so the Rust API did not compile and Clippy stopped
  before tests. Chat and scheduled turns now build `ModelFallbackRequest`.
- The node-bundle upload tests sent a JSON body without
  `content-type: application/json`, so the `Json` extractor returned 415. The
  tests now send the declared media type.
- Task list responses now expose `created_at`, `available_at`, `heartbeat_at`,
  `started_at`, `finished_at` and `updated_at`. The timestamp expressions were
  selected without column aliases, so the API returned null for every task
  timestamp even though the rows stored them.
- The landing overview collapsed its module workspace to a clipped heading:
  the workspace was a flex child of a 100dvh shell that also held the hero and
  platform status. The overview page now grows and scrolls as one column, so
  the live metrics and task panels are visible.
- A worker upgrade that failed after `kubectl drain` left the node cordoned. The
  executor now records the drain as a possible mutation before the command
  returns, and on any later failure runs `kubectl uncordon` and reports the
  recovery result in `upgrade_steps[workers].release`.
- A partial upgrade reported `upgrade_performed: false` because the worker
  stage was only recorded after every step succeeded. Any accepted package,
  kubeadm or drain mutation now marks the run as performed, so an interrupted
  upgrade cannot be mistaken for a no-op.
- A multi-worker upgrade overwrote the previous worker's command list, leaving
  the report with only the last node. Commands now accumulate per worker.
- The EPH Agent read-only runner accepted no `stdin`, while the shared
  `cluster.manifest.validate` and `k8s.resource.read` handlers pass a manifest
  body through that keyword. Validation raised `TypeError` instead of parsing
  the document; the runner now forwards `stdin` to `kubectl`.
- `TestRole` assigned its repair callback to `self.repair`, shadowing the
  `repair()` method. The callback is stored as `repair_callback`, so the role's
  repair loop is callable again.
- Post-move Metal3Machine readiness accepted only a `Ready` condition. CAPM3
  also reports `status.ready` (v1beta1) and `status.initialization.provisioned`
  (v1beta2), so a healthy cluster could be rejected after a provider upgrade.
- The Target Clusters page described Kubernetes upgrades as simulation-only
  even after Execute mode shipped; the note now states that Execute runs
  kubeadm, package upgrades and drain/uncordon after approval.

### Added

- The Target Agent now verifies a CAPI pivot after the move, not just after
  `clusterctl move` returns. `apps/target_agent/capi_post_move.py` re-reads the
  moved Machines, Metal3Machines, BareMetalHosts and Nodes and fails closed
  unless every machine keeps its controller owner reference, a canonical
  `metal3://<namespace>/<bmh>/<m3m>` provider ID, a `provisioned`/`OK` BMH,
  a `Running` Machine and a Ready Node advertising the same provider ID.
- The SR-IOV device-plugin editor now exposes an editable pool name. Pool keys
  are validated as Kubernetes-style lowercase names instead of being restricted
  to `pool<number>`, and a new configuration no longer opens on a reserved
  `pool4`.
- `eph.target.agent.bootstrap`: the EPH Agent installs the Target Agent from a
  sealed `target-agent-bootstrap` Secret over the Pivot target kubeconfig, waits
  for the `target-agent` rollout, and verifies the Target cluster UID and live
  ready replica count before advancing to `target_agent_ready`.
- Target write actions now run a `kubectl auth can-i` preflight for every
  required rule before the first side effect. Missing permissions return
  `TARGET_RBAC_INSUFFICIENT:<verb>:<resource>` with zero writes.

### Removed

- The legacy connector stack is gone: `PluginDefinition`, `PluginTool`,
  `PluginInstallation`, `PluginConnection` and `ToolApprovalRequest` are
  dropped by migration `0066_delete_legacy_connector_stack`, together with the
  `/api/v1/connectors/` API, plugin-installation/connection/tool-approval
  routes, MCP tool discovery, the settings connectors page and the per-call
  high-risk tool approval checkpoint.
- `tool_allowlist` is retired. Agents, workflow tool nodes, the catalog and the
  worker now use `capability_allowlist` and invoke capabilities through
  `invoke_capability`; high-risk capabilities are rejected at publish time and
  fail closed at run time.

### Added

- The Integration Hub now reads agent-plugin definitions instead of the legacy
  plugin table, so it lists the connectors chat actually has and can install,
  disable and uninstall them.
- Published agents can allow connector capabilities by name; the worker
  resolves them through the chat capability resolver instead of legacy plugin
  tool rows.
- The connector catalog now carries categories and vendors (office, finance,
  e-commerce, content, legal and more), filters by category in the hub, and
  marks unprovisioned providers as needing an endpoint instead of offering a
  broken install.
- Secure-session failures now report the HTTP status and say the workspace may
  be starting or its public port offline.
- The Integration Hub can run an installed capability with declared arguments
  and show the result, through the same resolver and adapter a chat turn uses.
- The hub can rotate the credential reference of an installed connector.
- Connector definitions expose `capability_definitions`; `capabilities` is a
  name list for every client.
- The chat console requires sign-in on every workspace route, reloads the
  route after sign-in, and no longer shows "session expired" for the
  unauthenticated probe a fresh browser makes.
- The offline demo model selects the connector the instruction is about and
  answers from its result.
- `cargo run --manifest-path apps/rust-api/Cargo.toml -- install-builtin-connectors` installs enabled built-in connectors
  into every project through the Rust operator CLI after the catalog sync.
- Built-in map and weather connectors (`open_data` protocol): place search via
  the Open-Meteo geocoder, driving routes via OSRM, current conditions and
  forecast via wttr.in. They need no endpoint or API key and declare typed
  input/output schemas, so the chat tool passes real arguments.
- `X-Session-Token` session authentication plus `session_token` in the login
  response: consoles behind an access proxy or a partitioned webview no longer
  report "登录已过期" for every call after sign-in.

- `stack_plan_deployment` now takes `cluster_name`, `kubernetes_version` and
  optional replica counts instead of a nested spec, and falls back to the
  newest online EPH node when no node id is named.
- `declared_capabilities` now accepts capability rows stored as declarations
  (dicts) as well as legacy bare names; the catalog writes dicts, and a plugin
  whose manifest was empty looked capability-less.
- `stack_get_deployment`: read one deployment's status, plan hash, preflight
  (network readiness, Ironic warnings) and plan phases from a chat turn.
- `stack_create_command` now validates the command against the node's role
  (EPH, Target, local runner) instead of queueing work its agent cannot poll.
- `stack_plan_deployment`: a chat turn can file a bare-metal cluster deployment
  for an online EPH node, validated by the same spec validator and network
  readiness gate the deployment form uses, with the preflight stored on the
  record.
- Local execution: `Local computer` threads run real read-only probes on the
  enrolled `local_runner` node (`apps/local-agent`), with the command, lease
  and result recorded by the platform. Tasks: `local.system_info`,
  `local.disk_usage`.
- Connector catalog: `deploy/agent-plugins/catalog.json` plus
  `cargo run --manifest-path apps/rust-api/Cargo.toml -- sync-plugin-catalog` registers 企业微信 / 地图 / 天气 connectors,
  and the composer installs them once their endpoint variable is set.
- Chat tool calls: the console now executes the skills and plugins selected in
  the composer (platform control-plane tools plus connector capabilities),
  persists every call on the assistant message and renders one status chip per
  call. Scheduled turns use the same tool loop.

### Added

- **Chat workspace** — the Control Agent console is now a mainstream chat
  surface: one left rail (new task / new conversation / workbench / scheduled
  tasks / plugins · skills · partners / knowledge / more, project and
  conversation lists, account) and one full-width conversation column with
  Markdown, code and an Agent execution state. Task details open in a drawer,
  never a permanent third column. `AgentChatThread` gained `execution_target`,
  `effort`, `goal` and `plan_first`; `effort=low` really caps output tokens.
  `AgentChatAttachment` adds thread-scoped file uploads (20 MB, 10 per turn).
  `ScheduledChatJob` adds hourly/daily/weekly turns executed by the worker,
  with pause/resume and run-now. Interactive and scheduled turns share one
  `core/chat_runtime.py`, so a scheduled turn behaves like a typed one. See
  `docs/chat-workspace.md`.
- **Central Container Image Registry** — a mandatory platform capability for the
  image supply chain. `RegistryImage` / `RegistryEvent` model the catalog; the
  API refuses mutable tags, gates readiness on a passed security scan, requires
  a signature before production, walks `dev → staging → production` without
  skipping, and returns a digest-pinned pull plan on
  `PLATFORM_REGISTRY_HOST` (default `registry.ai-agent-stack.internal`). Web
  Studio exposes it as `Image Registry`. See `docs/container-image-registry.md`.
- **Workflow canvas viewport engine** — the canvas is now a real viewport: a
  single `translate(x, y) scale(k)` transform over a fixed-size plane, pointer
  anchored zoom, drag panning, `fitView()` with dock insets, minimap slice
  derived from the transform, per-workflow persistence, fullscreen and a
  bottom floating dock holding node creation, validate and the definition
  drawer. The app shell is a fixed-height flex layout, so the canvas fills the
  worksheet instead of being measured and resized from JavaScript.

### Fixed

- The backup disk verdict ignored bytes already held by in-flight `*.db.partial`
  staging files, so a volume that fit the database alone could be refused only
  after a half-written snapshot filled it. The pre-write check now counts staging
  occupancy (partials plus pending-publish records registered for this cluster)
  alongside the database size and the `min_free_bytes` floor, reports
  `free_bytes` / `occupancy_bytes` / `required_bytes` / verdict in the `disk`
  block, and re-measures the free floor after the write; a post-write shortfall
  fails with `ETCD_BACKUP_DISK_POST_WRITE_LOW` before any pruning. A zero floor
  remains measure-only. Cleanup failures are no longer swallowed: a `rm` the pod
  refused is recorded in `cleanup_failures` with path and error, left on disk for
  the next sweep to retry, while successful removals still report only through
  `swept_partials`.
- The mutating backup command did not check its command lease while executing: a
  lease lost mid-run could still publish a snapshot and then prune old ones. The
  executor now receives the same `lease_lost_event` the other mutating actions
  use, checks it before saving, before publishing, and before pruning, and stops
  with `COMMAND_LEASE_LOST_DURING_EXECUTION` once it is lost. After the loss it
  neither deletes nor overwrites anything: an interrupted verified snapshot keeps
  its staging file and a `pending_publish` sidecar for the next republish, and an
  already-published snapshot stays put with retention skipped. The dispatch path
  forwards the event instead of dropping it.
- Two backup runs of the same cluster in the same second collided on the
  second-resolution stamp, and the publish rename could silently overwrite an
  existing final snapshot. The staging path now carries a per-run id; the final
  name keeps the legacy stamp name when it is free and otherwise takes a
  suffixed, non-colliding name, so an existing final is never overwritten. The
  suffixed name still parses back to its cluster and stamp, and republish of a
  pending snapshot keeps the recorded final name, so retries do not accumulate
  garbage.
- The reactive backup slot after a cluster change is now bound to the mutation
  command that triggered it instead of a coarse per-hour `:change` label. The
  slot identity distinguishes the recurring hourly slot from the change slot;
  the change key carries the source command id
  (`etcd-backup:<deployment>:<hour>:change:cmd:<command-id>`), so a repeated
  delivery of the same command reuses one slot while two distinct mutations in
  the same hour keep two slots. The failed-slot retry chain (`:retry:N`) still
  hangs off the same key. Legacy hourly rows keep their original key scheme and
  are still reused; legacy coarse `:change` rows are historical records only and
  are never reused, so they cannot become ghost duplicates.
- The "who must be kept" protect set is now built in exactly one place:
  `core.etcd_backup_policy.protected_entries` returns source-tagged snapshots
  (`rollback_active`, `rollback_outcome_unknown`, `upgrade_reported`), and the
  backup payload, panel assessment, executor prune, and executor status report
  all derive from it instead of recomputing the list separately. A failed
  rollback releases its snapshot only when the restore consumed it
  (`rolled_back` is true) or the failure code proves the snapshot was unusable;
  unknown-outcome and never-executed failures (manual reconciliation required,
  approval expired, approval hash mismatch, ownership fenced, role forbidden,
  lease expired) keep protecting, and unknown failure codes fail safe by
  keeping the file. A verified snapshot reported by a settled upgrade enters the
  protect set, and the panel marks it unconfirmed with a reason when it is not
  present in the recent listing or no listing exists yet, instead of pretending
  it was confirmed on disk. In the executor, prune and assessment consume one
  protect variable read once at run entry, rather than two independent reads of
  the request payload.
- An approved rollback whose Target Agent went offline before ever claiming the
  lease no longer protects its snapshot indefinitely. Protection is now a
  bounded lease: an approved, unclaimed rollback past the deployment's
  protection horizon (default 24 hours, overridable through
  `spec.kubernetes.etcd_backup_rollback_protection_minutes`) is swept once into
  the terminal `expired` state, writes one
  `cluster.kubernetes.rollback.protection.released` audit event, and releases
  the snapshot; running or claimed rollbacks keep protecting. The sweep is
  idempotent (`select_for_update`, status re-check under lock, one audit event
  per transition), and a backup command's `protect` set is recomputed fresh
  when the agent claims it, so a rollback created after the backup was enqueued
  is still covered instead of relying on the frozen enqueue-time copy.
- Snapshots left in a retired backup directory no longer leak or disappear
  from the panel. Retention and the state view derive the candidate location
  set from the cluster's own records (current spec directory, past backup/status
  command directories, upgrade snapshot parent directories, and policy-update
  audit events) instead of reading only the current spec single value. Each
  entry is tagged with its own directory and pruned at its absolute path; the
  report carries `pruned_entries` with name and directory, and an unconfirmed
  restore point is marked as such.
- Commands created through the node command endpoint no longer leave their
  deployment link empty: the deployment the Target Agent serves is resolved at
  creation and persisted on the command. Rollback snapshot protection, the
  reported restore point and the post-change backup trigger all read that link,
  so an open rollback actually holds the snapshot it named instead of relying
  on an empty filter that could never match. A one-off migration backfills legacy
  unattributed commands from the same node-to-deployment chain; read-time code
  does not guess a deployment as a fallback.
- The etcd backup scheduler heartbeat was recorded once per tenant, so one
  queued cluster lent its freshness to every other cluster in that tenant:
  agentless, policy-disabled and never-queued clusters looked evaluated, and the
  watchdog could not tell a stopped scheduler from a quiet hour. The heartbeat
  is now written per deployment, carrying the cluster's own evaluation outcome
  (`queued` with its command id, or `skipped` with its reason), and the state
  reader trusts only that deployment's own record; legacy tenant-level rows are
  ignored on read.
- Pre-upgrade snapshots (`snapshot-pre-<version>-<stamp>.db`) were invisible to
  the backup contract, so the recurring retention pass never pruned them and one
  file piled up per upgrade forever. They are now recognised (both the new
  `snapshot-pre-<cluster>-<version>-<stamp>.db` naming and the older file names
  that carry no cluster), kept by their own
  `pre_upgrade_keep_max_age_hours` window (default 168h), and the newest one is
  never deleted because that is what an undo of the last change restores.
- The upgrade executor writes the cluster name into the snapshot file name so a
  file in the backup directory can be attributed to the cluster that owns it.

- A rollback holds the snapshot it will restore: the scheduler passes that file
  name as `protect` so the retention pass can never delete it, and the read-only
  view shows the protected set. A rollback that failed or was cancelled stops
  protecting its file.
- A verified etcd snapshot whose publish rename failed used to be kept under
  its `.partial` name with no state record, so the 24h mtime sweep eventually
  deleted it and no run ever republished it. It now carries a sidecar state
  record written at verify time (`pending_publish` / `published` / `abandoned`,
  with cluster, final name, directory, verify time, attempt count and last
  failure); the sweep and the republish pass read that state instead of the
  mtime. Pending snapshots inside the republish window (default 24h, up to 3
  publish attempts) are kept and republished by the next run, idempotently and
  without overwriting a newer final file; past the window or after the attempt
  limit the record turns `abandoned` and only then the file is removed, listed
  in the report. Partials without a readable record still follow the age sweep.

### Added

- Alerting: `check_etcd_backups` POSTs its problems to
  `ETCD_BACKUP_ALERT_WEBHOOK` (one JSON body with a readable summary, no page for
  a healthy fleet, dry runs or `--no-alert`), reports whether delivery worked
  without echoing the target, and compose runs it hourly as
  `etcd-backup-watchdog`.
- A change-triggered backup queues under its own key suffix instead of reusing
  the hour's scheduled command, whose snapshot describes the state before the
  change.
- Queueing the snapshot after a change runs in a savepoint, so a collision
  cannot cost the platform the report of a change that really happened; the
  failure is audited as `cluster.etcd_backup.queue_failed`.
- The staging-file sweep only removes `*.db.partial` files it can attribute to
  this cluster, so a run still writing under another cluster name in a shared
  backup directory is not deleted halfway.
- A change that could not queue its snapshot for any reason other than the
  policy being off is audited as `cluster.etcd_backup.change_not_queued`, so a
  missing post-change backup is explainable later.
- The scheduler queues one backup per cluster (same tenant, project, Target
  Agent and name), newest succeeded deployment first, so a reinstalled cluster
  no longer takes two snapshots an hour or lets two retentions prune each other.
- The scheduler and the watchdog now share one definition of "which deployment
  speaks for this cluster" (`core/installed_clusters.py`), so a superseded
  reinstall record cannot be queued twice or watched as a dead cluster.
- A cluster whose only snapshots are pre-upgrade ones now reports the files its
  retention policy would delete, instead of reporting nothing to prune because
  no recurring backup exists yet.
- The newest backup run is read from its own query, so a dozen "check now"
  commands can no longer push a successful run out of the shared history
  window and make the panel say the cluster was never backed up.
- `enabled` must be a boolean: a policy request carrying `"false"` is refused with
  `ETCD_BACKUP_ENABLED_INVALID` instead of switching backups on through
  `bool("false")`, and a hand-edited spec value is reported and skipped rather
  than guessed.
- The verification matrix points at run 45090647438 (`ac42474d`, 1814 passed).
- A restore point reported only by an upgrade is labelled `listed: false` in the
  Delivery table, so its path is not mistaken for a file a listing has seen.
- The read-only check follows the same retry rule: a failed check no longer
  answers "already queued" for its ten-minute bucket.
- The watchdog entry also carries `enabled`, so a disabled cluster is visible in
  the dump without reading its state.
- The verification matrix points at run 45088400861 (`9fff2092`, 1812 passed).
- A pre-upgrade snapshot counts as a restore point even before the first
  recurring backup exists (`assess` no longer returns `restore_point: null`
  when only pre-upgrade files are present).
- The watchdog report entry carries `last_run_failed` and `run_stuck_hours`
  alongside the existing codes.
- `keep_count` counts recurring snapshots only: recent pre-upgrade files no
  longer use up those slots and push a periodic backup out of retention.
- A rollback that already succeeded releases the snapshot it restored from,
  so retention is no longer told to hold that file forever.
- A cluster with backups switched off reports `enabled: false` and no findings
  rather than looking like a cluster that never backed up.
- Scheduler overrides default to unset instead of 0 (an unset flag no longer
  overwrites the deployment's policy), and an explicit `--min-free-bytes 0`
  reaches the command as a real value.
- A failed backup command no longer blocks the hour: a retry is queued under
  `<key>:retry:<n>`, while a live retry or a successful command is still
  returned instead of duplicated.
- The pre-upgrade snapshot is staged: written as `*.db.partial`, verified there,
  and renamed only afterwards; a failed save or verify deletes it so an
  unreadable file can never be offered as a restore point.
- Abandoned staging files are removed: a failed save or verify deletes its
  `.partial`, a verified file that failed to be renamed is reported as
  `staging_kept`, and `prepare` sweeps staging files older than 24h inside the
  backup directory (`swept_partials`). Failure reports now also carry what was
  measured (`verdict`) instead of dropping it.
- A queued backup no agent ever ran is reported: after six hours the state
  reports `run_stuck_hours` and `ETCD_BACKUP_RUN_STUCK` — found by querying
  unfinished commands, not by scanning the twelve-entry history — and the
  watchdog includes it in its problems.
- A failed newest backup attempt is visible: the state reports
  `last_run_failed` and a `backup.last_run` finding instead of judging the
  cluster healthy on an older snapshot, and the watchdog reports it.
- A scheduler heartbeat: `queue_etcd_backups` writes one
  `cluster.etcd_backup.scheduler.run` event per tenant per hour bucket, the view
  reports `scheduler_last_run` / `scheduler_age_hours`, the Delivery table shows
  it, and `check_etcd_backups` reports `ETCD_BACKUP_SCHEDULER_SILENT` (rather
  than plain staleness) when old backups are combined with no heartbeat for two
  hours.
- A backup is queued automatically after a command that really changed the
  cluster (a successful upgrade with `upgrade_performed: true`, a rollback with
  `rolled_back: true`), in the same transaction that records the result. A
  simulation queues nothing, and the hourly idempotency key still applies.

### Fixed

- The pre-upgrade snapshot and the recurring backup could write to two different
  directories, so retention could not see the upgrade's file and a rollback
  could not find it. The upgrade request now carries `snapshot_directory`
  (filled by the platform from `kubernetes.etcd_backup_directory`, validated to
  be under `/var/lib/etcd`), and the executor measures the database against the
  volume's free space before writing: a snapshot that does not fit is refused
  with `ETCD_BACKUP_DISK_LOW` before the node changes, and an unreadable
  measurement refuses with `ETCD_BACKUP_DISK_CHECK_FAILED`.

### Added

- A disk check between `prepare` and the save: the run reads `dbSize` from
  `endpoint status` and free space from `df`, refuses to write when the database
  plus `min_free_bytes` (default 512MiB, `ETCD_BACKUP_DISK_LOW`) does not fit,
  and fails closed with `ETCD_BACKUP_DISK_CHECK_FAILED` when either measurement
  cannot be read. The floor is policy (`kubernetes.etcd_backup_min_free_bytes`)
  and is editable from the policy dialog in GiB.
- `POST .../etcd-backup/check/` and a Check now button: queue the read-only
  `cluster.kubernetes.backup.status` command (ten-minute bucket) so an operator
  can learn what is actually on the disk between two runs. The read-only view
  now consumes status listings as well as run listings and reports
  `reported_by` / `reported_at`, while keeping `ETCD_BACKUP_NOT_RUN_YET` when no
  scheduled run has ever reported.
- A `restore_point` on the read-only backup view: the newest pre-upgrade snapshot
  (or, on a cluster never upgraded, the newest recurring backup) with its path,
  kind, version, age and a `listed` flag that separates "a run saw this file"
  from "only a succeeded upgrade reported it". The rollback form can fill its
  snapshot path from it instead of asking an operator to recall a file name.
- `POST .../etcd-backup/run/` and a "Back up now" button: an operator can queue
  a run without waiting for the hourly tick. The scheduler and the button share
  one queueing module and one idempotency key, so an hour the scheduler already
  covered returns that command (`ETCD_BACKUP_ALREADY_QUEUED`) instead of taking
  a second snapshot. `ETCD_BACKUP_DISABLED` / `ETCD_BACKUP_NO_TARGET_AGENT`
  refuse it with 409.
- `check_etcd_backups`: reports every installed cluster with a missing, stale or
  never-run backup, writes a `cluster.etcd_backup.problem` audit event for each
  and exits non-zero, so a cron entry or monitoring probe can alarm without a
  human watching the table. `--dry-run` reports without auditing, and a cluster
  that opted out with `kubernetes.etcd_backup: false` is reported as disabled
  rather than as a problem.

- `POST /api/v1/cluster-deployments/<id>/etcd-backup/policy/` and a policy dialog
  in the delivery table: the contract validates the change before it is written
  into `spec.kubernetes`, every accepted change is audited, and unknown keys are
  refused instead of dropped.

- KubeVirt is now an addon of the Metal3 target stack, not an assumed
  prerequisite. `target.network.apply` deploys the vendored v1.4.0 operator
  manifests with server-side apply, waits for the CRD to be Established and
  `virt-operator` to be ready, applies the `KubeVirt` CR and waits for
  `phase: Deployed`. `target.kubevirt.deploy` exposes the same installer with
  approval and a `kubevirt.enabled=false` opt-out. The offline addon lives in
  `deploy/offline/addons/kubevirt/`.

- Kube-OVN is deployed as part of the Metal3 target stack. The vendored
  v1.13.0 manifest is applied with server-side apply; the installer waits for
  `vpcs`/`subnets`/`ips` CRDs, labels control-plane nodes `kube-ovn/role=master`,
  renders `NODE_IPS` from live node InternalIPs, then waits for `ovn-central`,
  `kube-ovn-controller`, `ovs-ovn` and `kube-ovn-cni` readiness.
  `target.kubeovn.deploy` exposes the same installer with approval and a
  `kube_ovn.enabled=false` opt-out. The offline addon lives in
  `deploy/offline/addons/kube-ovn/`.

### Changed

- `queue_etcd_backups` honours the retention policy a deployment declares in
  `spec.kubernetes` (`etcd_backup_keep_count`, `etcd_backup_keep_max_age_hours`,
  `etcd_backup_pre_upgrade_keep_max_age_hours`, `etcd_backup_max_age_hours`,
  `etcd_backup_directory`); command-line flags remain the override. A policy the
  contract refuses is reported as a skip reason instead of being queued.

### Changed

- Node-files are now strictly OS-image content, like `kubeadm` and `kubelet`.
  `packages/node_files_runner.py` resolves only the installed digest under
  `/node_files` or `NODE_FILES_BUNDLE_ROOT/<sha256>/`; a missing digest fails
  with `NODE_FILES_BUNDLE_NOT_PROVISIONED`. The runtime download, archive
  extraction and `bundle_url` fallbacks were removed.
- The image builder installs only local archives staged beside its lockfile and
  rejects a `download_url` entry with `NODE_IMAGE_REMOTE_ARCHIVE_FORBIDDEN`, so
  an image build cannot fetch whatever a registry serves at build time.
- The Rust API keeps the project bundle catalog and adds a metadata-only
  `POST .../node-bundles/register/` for a release pipeline to record the digest
  it baked into the image. Archive upload, delete, build-lock and
  archive-download routes are removed. The Metal3 view drops upload, delete,
  download and build-lock controls and keeps dispatch, digest copy and
  execution history.
- Agent command delivery names the reviewed `bundle_id` and digest but never a
  download URL or ticket, so a host with the image-baked copy executes locally.

## [1.1.0] — 2026-11-22

### Added

- Unattended etcd backups: `cluster.kubernetes.backup.run` writes
  `etcdctl snapshot save` into `/var/lib/etcd/backups/<cluster>-<UTC>.db` through a
  `.partial` file that only becomes visible after `snapshot status` verifies it,
  then prunes by count and by age while never deleting the newest backup, never
  deleting anything younger than one hour and never deleting a snapshot a
  rollback is holding. `cluster.kubernetes.backup.status` reports the newest
  backup without touching anything.
- `queue_etcd_backups` management command and an `etcd-backup-scheduler` compose
  service: every succeeded Target cluster gets one backup command per hour bucket,
  idempotent per cluster, skipping a cluster whose spec sets
  `kubernetes.etcd_backup: false` or that has no Target Agent.
- `GET /api/v1/cluster-deployments/<id>/etcd-backup/` and a Backups column on
  the Target Cluster Delivery table: declared retention policy, newest snapshot
  and its age, staleness, prunable files and contract findings, all read from
  what commands already reported.
- `docs/release-v1.1.0.zh-CN.md` and `docs/release-v1.1.0.en.md`: bilingual notes
  for this release.

## [1.0.0] — 2026-11-22

The first release that is deployable as a product: the SaaS Agent platform and
the three-Agent bare-metal delivery chain in one versioned artifact, with one
automated baseline, one offline image list and one release gate.

### Added

- Single source for the product version (`packages/version.py`), read from
  `pyproject.toml`, exposed on `/api/v1/`, stamped into the release manifest and
  overridable with `AI_AGENT_STACK_VERSION` for stripped images.
- `LICENSE` (Apache-2.0).
- `docs/release-v1.0.0.zh-CN.md` and `docs/release-v1.0.0.en.md`: feature
  inventory, deploy paths, support matrix, GA gate list and the items that still
  require a physical lab, in Chinese and English.
- `make verify` (ruff + pytest + frontend tests + frontend build) and
  `make version`.
- `tests/test_dockerfile_packages.py`: every Python image must copy the whole
  `packages/` tree, so a new shared module can never break an image again.
- Release manifest now records `product_version` beside `commit` and evidence
  hashes, so two releases cannot be confused by an identical evidence directory.

### Changed

- Every Python image copies `packages/` as a tree instead of a hand-listed
  subset of subdirectories; `.dockerignore` excludes caches and build output.
- `tests/test_health.py` asserts the version from `project_version()` instead of
  a literal, and `metal3_release_evidence` takes the same value.
- Version bumped to `1.0.0` in `pyproject.toml`, `apps/web-studio/package.json`
  and the lockfile.

### Fixed (root causes, from the v0.3.0 cycle)

- **Rollback can no longer leave a cluster down**: one `_fail` path restores
  swapped data directories, starts every stopped kubelet with the local member
  first, probes the apiserver, and returns `recovery` plus a three-branch
  `next_step`.
- **Upgrade completion compares the full version triple**: `v1.34.0` is no
  longer treated as satisfying `v1.34.3`.
- **VLAN topology renders correctly**: a profile may declare a segment by its
  sub-interface (`bond_control.70`), the contract stores the base and derives
  `<base>.<vlan>`; a role that joins only a VLAN gets the bond and its members
  rendered, and `pxe_boot_ports` walks one VLAN hop back to physical members.
- **A data bond's members can come from PXE-collected PCI addresses**
  (`pci@<addr>`), so the UI never retypes kernel names; an empty bond is still
  refused.
- **Snapshot visibility, remote sudo and IPv6 peers**: snapshot must live under
  `/var/lib/etcd`, `ssh.sudo/<node>` is a preflight check, and bracketed IPv6
  peer URLs match their members.
- **Acceptance evidence names what would change**: `local_node`, `members` and
  the five rollback stages, so an approver reviews mutations, not a summary.

## [0.3.0] — 2026-11-22

### Added

- Version read from one place, stamped into the release manifest.
- Release notes for the bare-metal delivery baseline.
- `make verify` and `make version`.

### Fixed

- Images that copied a hand-listed subset of `packages/` failed to boot with
  `ModuleNotFoundError` when a new shared module appeared.

## [0.2.0] — earlier

Initial multi-tenant baseline: multi-tenant projects and roles, Agent and
Workflow APIs, durable PostgreSQL worker, Metal3 cluster-plan validation,
EPH pre-flight orchestration, control workspace and the three infrastructure
Agents. Test baseline at that time: 103 passed.

## Earlier history

Before `0.2.0` the repository ran a FastAPI + React stack; that history stays in
the git log and in `docs/verification-matrix.md`, and is not re-versioned here.
- Published agents can allow connector capabilities by name; the worker resolves
  them through the chat capability resolver instead of legacy plugin tool rows.
