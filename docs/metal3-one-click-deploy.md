# Metal3 one-click deployment

The Metal3 Fleet console exposes **Deploy cluster** as a four-step wizard. The
operator never edits a CAPI, Metal3 or Ironic manifest by hand.

## Four steps

1. **Cluster** — cluster name, Kubernetes version, target OS image, control-plane
   count and worker count. Ubuntu 24.04 LTS and the platform baseline are fixed.
   The target OS image comes from the Image Management catalog: a successful
   `local.os_image.build` with `role=target` records the published `http/https` URL supplied when
   the image was built, and the wizard sends that URL as `image_url` so the
   CAPI `Metal3MachineTemplate` can boot the image. The create API rejects a
   `cluster_spec` without a valid credential-free `http/https` `image_url`, so
   an invalid deployment cannot be queued.
2. **Infrastructure** — choose an online EPH Agent, review the saved project
   network profile and enter the two NTP sources. The browser asks the
   `cluster-deployments/defaults/` endpoint for the saved profile, the last
   deployment's NTP/Ironic values and the eligible fleet count; it does not
   derive these defaults locally. The Ironic workload editor is collapsed under
   Advanced and is only required when no existing workload CR applies.
3. **Nodes** — confirm that the project has enough BMH records for the selected
   control-plane and worker counts. The table shows BMC readiness and leaves
   reserve machines unassigned.
4. **Review** — one **Create cluster** action submits the deployment. The API
   performs the authoritative boot-NIC and network eligibility checks before it
   hands the plan to Cloud Control.

## Network source and LLD import

The infrastructure step resolves the network profile from one of three sources:

1. **Saved project profile** — the operator already validated and saved it.
2. **Site LLD** — upload `.yaml`, `.yml`, `.json`, or `.csv` exported from the
   site design, or paste the network section. The server normalizes VLAN, CIDR,
   gateway, bond members, IP pools and host roles, validates the result through
   the same network contract as manual entry, then saves it. The wizard reloads
   the saved profile before it enables **Create cluster**.
3. **System default VLAN profile** — used when no LLD exists. It creates
   `bond-control` (untagged `172.18.0.0/24`, VLAN 70 provisioning
   `172.18.37.0/24`) and `bond-data` (tenant `10.0.10.0/24`, VLAN 3200 storage
   `10.130.60.0/24`). Default member NIC names are `eno1/eno2` and
   `ens1f0/ens1f1`; review them against the site wiring before deployment.

The import endpoint is read-only and requires project editor permission:

`POST /api/v1/tenants/{tenant}/projects/{project}/infrastructure-networks/lld/`

It accepts `{"mode":"lld","format":"auto|yaml|json|csv","content":"..."}` or
`{"mode":"default"}` and returns the normalized profile plus generated
cloud-init networkData and Metal3 IPPools. The console saves the normalized
profile through the existing profile endpoint, so deployment and later
revisions read one source of truth.

## Automatic eight-stage pipeline

Cloud Control advances the deployment without another operator click:

1. Environment preflight
2. EPH single-node ready
3. Metal3 / BMH registered
4. Target control plane ready
5. Pivot and EPH cleanup
6. Workers provisioned
7. Network and addons ready
8. Deployment complete

The wizard polls the real deployment and command ledger every ten seconds. A
stage stays pending when its owning Agent is offline and resumes when the Agent
reports back; it is not marked successful from a timer.

## Prerequisites

- At least one online EPH Agent enrolled in the project.
- A saved project infrastructure network containing a control network and a
  provisioning network with CIDRs, or an imported LLD, or the system default
  VLAN profile.
- Enough BMC-configured BMH records for the requested control-plane plus worker
  count.
- NTP sources reachable from the control plane and the Ironic/worker network.
- An Ironic workload CR, either prefilled from the last deployment, entered in
  Advanced, or already present in the offline control-stack bundle.

Host distribution scope is recorded in
[OS image distribution decision](./os-image-distribution-decision.md): Ubuntu
24.04 LTS only for EPH, bare-metal Target and KubeVirt node/guest images.
