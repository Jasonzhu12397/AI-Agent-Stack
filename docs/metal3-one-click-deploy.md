# Metal3 one-click deployment

The Metal3 Fleet console exposes **Deploy cluster** as a four-step wizard. The
operator never edits a CAPI, Metal3 or Ironic manifest by hand.

## Four steps

1. **Cluster** — cluster name, Kubernetes version, control-plane count and
   worker count. Ubuntu 24.04 LTS and the platform baseline are fixed.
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
  provisioning network with CIDRs.
- Enough BMC-configured BMH records for the requested control-plane plus worker
  count.
- NTP sources reachable from the control plane and the Ironic/worker network.
- An Ironic workload CR, either prefilled from the last deployment, entered in
  Advanced, or already present in the offline control-stack bundle.
