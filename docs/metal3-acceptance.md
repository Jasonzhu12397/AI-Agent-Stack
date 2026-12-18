# Metal3 physical acceptance

`tools/metal3_acceptance.py` is a **read-only evidence collector**. It does not
power-cycle BMCs, create BMHs, apply manifests or change Ironic state. A passing
run proves only that the supplied checks passed on the supplied environment.

## Stages

1. `preflight` reads the platform `AgentMachine` projection and checks planning
   input: BMC address, boot NIC MAC, credential reference, CPU, RAM, duplicate
   addresses and skipped machines.
2. `redfish` resolves BMC credentials and reads
   `/redfish/v1/Systems/1` plus `EthernetInterfaces`, then compares the platform
   boot MAC with the BMC-reported MAC.
3. `cluster` reads BMH, CAPI Cluster, Machine, KubeadmControlPlane and
   MachineDeployment objects. With a target kubeconfig it also checks Nodes Ready,
   the `calico-node` `FELIX_BPFENABLED=true` setting and the absence of
   `kube-proxy`.
4. `verify` combines structural and cluster checks, optionally adding Redfish.

## One-command release run

`tools/metal3_release_run.py` is the automatic path. It executes preflight,
Redfish, cluster and aggregate verification in order, writes each stage JSON and
log, then seals `release-manifest.json`. No stage is run or merged by hand.

```bash
python tools/metal3_release_run.py \
  --project <project-id> \
  --kubeconfig /secure/eph.kubeconfig \
  --target-kubeconfig /secure/target.kubeconfig \
  --control-plane-replicas 3 --worker-replicas 4 \
  --evidence-dir evidence \
  --out evidence/release-manifest.json
```

If a stage exits non-zero, its evidence is still collected, but the manifest is
forced to `fail`; the command exits `1`. `--skip-redfish` omits the BMC stage and
removes it from the required kinds.

## Individual stages

These commands remain available for debugging only:

```bash
python tools/metal3_acceptance.py preflight --project <project-id> \
  --out evidence/01-preflight.json

python tools/metal3_acceptance.py redfish --project <project-id> \
  --out evidence/02-redfish.json

python tools/metal3_acceptance.py cluster \
  --kubeconfig /secure/eph.kubeconfig \
  --target-kubeconfig /secure/target.kubeconfig \
  --control-plane-replicas 3 --worker-replicas 4 \
  --out evidence/03-cluster.json

python tools/metal3_acceptance.py verify --project <project-id> \
  --kubeconfig /secure/eph.kubeconfig \
  --target-kubeconfig /secure/target.kubeconfig \
  --control-plane-replicas 3 --worker-replicas 4 \
  --redfish --out evidence/04-acceptance.json
```

Every command prints JSON and exits `1` when any check is `fail`. Evidence files
contain machine names, MAC addresses and state, never BMC usernames or passwords.

## Release gate

`tools/metal3_release_run.py` calls the same release gate automatically.
`tools/metal3_release_evidence.py` remains available to re-seal an existing
evidence directory; it turns the individual files into a fail-closed release
manifest. It requires `metal3-preflight`,
`metal3-redfish-evidence` and `metal3-cluster-evidence` by default, rejects any
evidence whose `status` is `fail` or whose checks contain a failure, and refuses
to pass when a required kind is missing. The manifest records each file's
SHA-256, size, evidence kind and timestamp plus the git commit, so the release
can be audited later without trusting mutable files on disk.

```bash
python tools/metal3_release_evidence.py \
  --evidence-dir evidence \
  --out evidence/release-manifest.json
```

Add `--require metal3-acceptance` to also require the aggregate verification
report. The command exits `1` whenever the manifest is not `pass`; attach the
manifest, not just the raw evidence, to the release record.

## Apply-time preflight

`eph.metal3.bmh.apply` now refuses to mutate before the BareMetalHost CRD and
the `baremetal-operator-controller-manager` Deployment are ready. If
`IRONIC_API_URL` is configured, it also requires the Ironic API to answer `401`
without credentials; `200` is rejected as an unauthenticated endpoint and no
response is rejected as unavailable. The Ironic result is recorded under
`ironic_api` in the apply evidence.

Set `METAL3_BMC_PREFLIGHT=report` to record BMC TCP reachability per host
without blocking, or `METAL3_BMC_PREFLIGHT=strict` to fail before apply when a
BMC does not accept a connection. The default is `off`: a BMC may be reachable
from the Ironic provisioning network but not from the EPH, so the EPH probe is
not treated as authoritative unless the operator asks for it.

When a deployment carries `infra_network_profile`, the EPH derives its own
required links with `eph_host_links(plan_infra_networks(profile))` and checks
them through `ip -j link show` before BMH registration. A missing link fails
with `METAL3_HOST_LINK_MISSING:<link>`; a link that exists but is
administratively down, has no carrier, or is `notpresent` fails with
`METAL3_HOST_LINK_NOT_UP:<link>`. Where the profile declares an MTU, the EPH
link must carry at least that value, or apply fails with
`METAL3_HOST_LINK_MTU_TOO_SMALL:<link>:<actual>:<required>`; if `ip` cannot
report the MTU the check fails with
`METAL3_HOST_LINK_MTU_UNVERIFIED:<link>`. Target-host bonds and VLANs are
deliberately not checked here: cloud-init creates them after provisioning.

The EPH agent must observe the *host* network namespace. The bundled
`deploy/agents/eph-agent.yaml` therefore runs with `hostNetwork: true` and sets
`EPH_HOST_LINK_NETNS=host`. If an installation cannot use the host network, it
must write `ip -j link show` output (or the equivalent list of
`{name, operstate, flags, mtu}`) to a file and point
`EPH_HOST_LINK_INVENTORY` at it; `EPH_HOST_LINK_INVENTORY_MAX_AGE` (seconds,
default 300) rejects stale files. A pod without either source fails with
`METAL3_HOST_LINK_INVENTORY_ISOLATED_NETNS` instead of reading pod interfaces
and reporting a misleading missing link.

When the profile declares a provisioning segment with a CIDR, the EPH must
already hold an IPv4 address inside that CIDR on the provisioning link before
any BMH is registered; otherwise PXE/DHCP has no serving address and the apply
fails with
`METAL3_EPH_PROVISIONING_ADDRESS_MISSING:<link>:<cidr>`. The matching addresses
are recorded in the apply evidence.

## What still requires real hardware

The repository unit tests mock Redfish and kubectl responses. They do not prove:

- BMC reachability, Redfish credentials or certificate trust in the lab.
- Ironic inspection, cleaning, IPA boot, BMH provisioning or power control.
- CAPI Pivot, BMH registry migration or EPH cleanup.
- Target control-plane readiness, worker join or Calico eBPF data-plane health.
- SR-IOV, DPDK or multi-NUMA scheduling.

Store the evidence JSON with the change record for the deployment, then attach
the acceptance result to the release. Do not mark a deployment complete from mock
tests.
