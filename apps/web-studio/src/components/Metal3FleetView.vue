<script setup lang="ts">
import { t, tf } from "../i18n";
import KubernetesClustersView from "./KubernetesClustersView.vue";
import NetworkFabricPanel from "./NetworkFabricPanel.vue";
import RegistryView from "./RegistryView.vue";
import ClusterDeployWizard from "./ClusterDeployWizard.vue";
import { ElMessage, ElMessageBox } from "element-plus";
import { computed, onMounted, onUnmounted, ref, watch } from "vue";
import { useRoute } from "vue-router";
import {
  createAgentCommand,
  getAgentNodes,
  getFleetMachines,
  collectFleetNetwork,
  pxeBootFleetMachines,
  powerMachine,
  readMachinePower,
  runFleetDiscovery,
  type FleetDiscoveryResult,
  ingestFleetBmhInventory,
  type BmhInventoryIngest,
  type PxeBootResult,
  getMachineFirmware,
  getFirmwareUpdateJob,
  submitFirmwareUpgrade,
  verifyFleetMachineNetwork,
  getProjectAgentCommands,
  getAgentCommands,
  approveAgentCommand,
  cancelAgentCommand,
  getOfflineRepoBundle,
  getWorkloadPoolDefinitions,
  createWorkloadPoolDefinition,
  deleteWorkloadPoolDefinition,
  getClusterDeployments,
  checkClusterDeploymentEtcdBackup,
  getClusterDeploymentEtcdBackup,
  runClusterDeploymentEtcdBackup,
  setClusterDeploymentEtcdBackupPolicy,
  type EtcdBackupCommandSummary,
  type EtcdBackupState,
  type EtcdRestorePoint,
  getProjects,
  getTenants,
  getLabWorkflow,
  configureFleetMachineBmc,
  reviewFleetMachineLifecycle,
  type LabWorkflowReport,
  updateClusterSriovDevicePlugin,
  SUPPORTED_KUBERNETES_VERSIONS,
  type AgentCommand,
  type AgentNode,
  type FleetMachine,
  type FirmwareUpdateJob,
  type HostNetworkVerification,
  type MachineFirmware,
  type ClusterDeployment,
  type Project,
  type Tenant,
  type OfflineReproBundle,
  type WorkloadPoolDefinition,
} from "../services/api";
import InfrastructureAgentsView from "./InfrastructureAgentsView.vue";
import SriovDevicePluginEditor from "./SriovDevicePluginEditor.vue";
import {
  getKubernetesRecoveryReport,
  getKubernetesUpgradeEtcdHealth,
  getKubernetesUpgradeFailure,
  getKubernetesUpgradePreflight,
} from "../domain/kubernetesUpgrade";

type FleetTab =
  | "dashboard"
  | "fleet"
  | "bmc"
  | "kubernetes"
  | "registry"
  | "eph"
  | "clusters"
  | "addons"
  | "pools"
  | "offline"
  | "terminal"
  | "operations";

const tabs: { id: FleetTab; label: string }[] = [
  { id: "dashboard", label: "Overview" },
  { id: "fleet", label: "Fleet Inventory" },
  { id: "bmc", label: "BMC Management" },
  { id: "kubernetes", label: "Kubernetes clusters" },
  { id: "registry", label: "Image registry" },
  { id: "eph", label: "EPH Bootstrap" },
  { id: "clusters", label: "Target Clusters" },
  { id: "addons", label: "Addons" },
  { id: "pools", label: "Workload pools" },
  { id: "offline", label: "Offline repo" },
  { id: "terminal", label: "Execution Terminal" },
  { id: "operations", label: "Operations Console" },
];

const route = useRoute();
function tabFromRoute(): FleetTab {
  const requested = route.query.fleet;
  return typeof requested === "string" && tabs.some((tab) => tab.id === requested)
    ? (requested as FleetTab)
    : requested === "bundles" || requested === "images"
      ? "registry"
      : requested === "kubevirt" || requested === "kubeovn"
        ? "addons"
        : "dashboard";
}
const activeTab = ref<FleetTab>(tabFromRoute());
const deployWizardOpen = ref(false);
watch(
  () => route.query.fleet,
  () => {
    activeTab.value = tabFromRoute();
  },
);
const tenants = ref<Tenant[]>([]);
const projects = ref<Project[]>([]);
const nodes = ref<AgentNode[]>([]);
const inventory = ref<FleetMachine[]>([]);
const inventoryCount = ref(0);
const inventorySearch = ref("");
const inventoryStatus = ref("");
const inventoryNodeType = ref("");
const collectBusy = ref(false);
const collectMessage = ref("");
const pxeBootBusy = ref(false);
const pxeBootMessage = ref("");
const pxeBootResults = ref<PxeBootResult | null>(null);
const pxeChainBusy = ref(false);
const pxeChainMessage = ref("");
const powerBusy = ref("");
const powerStates = ref<Record<string, string>>({});
const bmcMachines = computed(() => inventory.value.filter((machine) => Boolean(machine.machine_id)));
const bmcConfigured = computed(() => bmcMachines.value.filter((machine) => machine.bmc_configured).length);
const bmcTlsDisabled = computed(
  () => bmcMachines.value.filter((machine) => machine.bmc_configured && !machine.bmc_tls_verify).length,
);
const bmcWithoutTrust = computed(
  () => bmcMachines.value.filter((machine) => machine.bmc_configured && !machine.bmc_trust_bundle_ref).length,
);
const bmhDialogVisible = ref(false);
const bmhDocumentText = ref("");
const bmhIngestBusy = ref(false);
const bmhIngestMessage = ref("");
const bmhIngestResult = ref<BmhInventoryIngest | null>(null);
const deployments = ref<ClusterDeployment[]>([]);
const commands = ref<AgentCommand[]>([]);
const commandCount = ref(0);
const commandOffset = ref(0);
const commandStatus = ref("");
const commandPageSize = 100;
const supportedKubernetesVersions = SUPPORTED_KUBERNETES_VERSIONS;
const selectedKubernetesVersions = ref<Record<string, string>>({});
// Simulation only describes the plan; execution really drains/applies/uncordons.
// Execution stays the deliberate choice: the default is the safe one, and it
// still needs approval before the Agent runs anything.
const selectedUpgradeModes = ref<Record<string, "simulation" | "execute">>({});
const upgradeModes = ["simulation", "execute"] as const;
// Backups run on the platform scheduler; this panel only reads what the
// Target Agent reported, so an operator can see the newest snapshot and its age.
const backupStates = ref<Record<string, EtcdBackupState>>({});
const backupBusy = ref<string | null>(null);
const backupMessages = ref<Record<string, string>>({});
const backupPolicyVisible = ref(false);
const backupHistoryVisible = ref(false);
const backupHistoryDeployment = ref<ClusterDeployment | null>(null);
const backupPolicyDeployment = ref<ClusterDeployment | null>(null);
const backupPolicySaving = ref(false);
const backupPolicyError = ref("");
const GIB = 1024 * 1024 * 1024;
const backupPolicyForm = ref({
  keep_count: 2,
  keep_max_age_hours: 8760,
  pre_upgrade_keep_max_age_hours: 168,
  min_free_gib: 0.5,
  enabled: true,
});
const readinessBusy = ref<string | null>(null);
const readinessMessages = ref<Record<string, string>>({});
const recoveryBusy = ref<string | null>(null);
const recoveryMessages = ref<Record<string, string>>({});
const rollbackSnapshots = ref<Record<string, string>>({});
const rollbackBusy = ref<string | null>(null);
const rollbackMessages = ref<Record<string, string>>({});
const versionApplyBusy = ref<string | null>(null);
const scaleCounts = ref<Record<string, string>>({});
const scaleMachineDeployments = ref<Record<string, string>>({});
const selectedScaleModes = ref<Record<string, "simulation" | "execute">>({});
const scaleBusy = ref<string | null>(null);
const scaleMessages = ref<Record<string, string>>({});
const repairBusy = ref<string | null>(null);
const repairMessages = ref<Record<string, string>>({});
const networkUpgradeVisible = ref(false);
const networkUpgradeDeployment = ref<ClusterDeployment | null>(null);
const networkPlugin = ref("calico");
const networkVersion = ref("");
const networkDocuments = ref("");
const networkUpgradeMode = ref<"simulation" | "execute">("simulation");
const networkRevision = ref("");
const networkRevisions = ref<
  Array<{
    revision: string;
    config_map: string;
    previous_version: string | null;
    target_version: string | null;
    object_count: number;
  }>
>([]);
const networkRevisionBusy = ref(false);
const networkRevisionMessage = ref("");
const networkUpgradeBusy = ref(false);
const networkUpgradeMessage = ref("");
const versionApplyMessages = ref<Record<string, string>>({});
const networkDialogVisible = ref(false);
const networkMachine = ref<FleetMachine | null>(null);
const networkHostRole = ref<"control_plane" | "worker" | "storage">("worker");
const networkVerification = ref<HostNetworkVerification | null>(null);
const networkLoading = ref(false);
const networkObserveMessage = ref("");
const networkError = ref("");
const firmwareDialogVisible = ref(false);
const firmwareMachine = ref<FleetMachine | null>(null);
const firmwareState = ref<MachineFirmware | null>(null);
const firmwareLoading = ref(false);
const firmwareError = ref("");
const firmwareImageUrl = ref("");
const firmwareComponent = ref("");
const firmwareApplyTime = ref("Immediate");
const firmwareBusy = ref(false);
const firmwareMessage = ref("");
const firmwareJobs = ref<FirmwareUpdateJob[]>([]);
const selectedTenantId = ref("");
const selectedProjectId = ref("");
const loading = ref(false);
const refreshing = ref(false);
const error = ref("");
const selectedSriovDeploymentId = ref("");
const sriovSaving = ref(false);
const sriovSaveMessage = ref("");
const sriovEditor = ref<{ validate: () => boolean } | null>(null);
const sriovPools = ref<Record<string, any>>({});
let refreshTimer: number | undefined;
let refreshGeneration = 0;

const ephNodes = computed(() => nodes.value.filter((node) => node.node_type === "eph_node"));
const targetAgents = computed(() => nodes.value.filter((node) => node.node_type === "target_cluster"));
type KubevirtVm = {
  name: string;
  namespace: string;
  phase: string;
  node: string;
  memory: string;
  created_at: string | null;
};
const kubevirtAgentId = ref("");
const kubevirtBusy = ref(false);
const kubevirtError = ref("");
const kubevirtCount = ref(0);
const kubevirtNamespaces = ref<string[]>([]);
const kubevirtVms = ref<KubevirtVm[]>([]);
const vmForm = ref({
  name: "",
  namespace: "default",
  image: "",
  root_disk_url: "",
  root_disk_size: "32Gi",
  root_disk_storage_class: "",
  cloud_init_user_data: "",
  cpu_cores: 2,
  memory: "4Gi",
  hugepages: "",
  cpu_pinning: true,
  sriov_network: "",
  kube_ovn_subnet: "",
  pool: "",
});
const vmActionBusy = ref("");
const kubeOvnBusy = ref(false);
const kubeOvnError = ref("");
const kubeOvnTunnelType = ref("");
const controlStackBusy = ref(false);
const controlStackComponents = ref<{ name: string; action: string }[]>([]);
const postPivotNamespace = ref("default");
const postPivotClusterName = ref("");
const postPivotBmhNames = ref("");
const postPivotBusy = ref("");
const postPivotError = ref("");
const postPivotResult = ref<Record<string, unknown> | null>(null);
const postPivotPools = ref<
  { name: string; previous_replicas: number; desired_replicas: number; action: string }[]
>([]);
const postPivotPoolRows = ref<{ name: string; replicas: number }[]>([{ name: "", replicas: 1 }]);
const capiBusy = ref(false);
const capiError = ref("");
const capiRows = ref<
  { kind: string; name: string; namespace: string; replicas: number | null; ready: number | null }[]
>([]);
const ntpBusy = ref(false);
const ntpError = ref("");
const ntpIronicIps = ref("");
const ntpSources = ref("");
const ntpResult = ref<Record<string, unknown> | null>(null);
const ntpJson = computed(() => (ntpResult.value ? JSON.stringify(ntpResult.value, null, 2) : ""));
const userDataNamespace = ref("metal3");
const userDataHosts = ref<string[]>([]);
const userDataClusterName = ref("");
const userDataRole = ref("worker");
const userDataAdmin = ref("aiagent");
const userDataIpFamily = ref("ipv4");
const userDataNtp = ref("");
const userDataKeys = ref("");
const userDataBusy = ref(false);
const userDataError = ref("");
const userDataResult = ref<Record<string, unknown> | null>(null);
const inventoryBmhNames = computed(() =>
  inventory.value.map((machine) => machine.bmh_name).filter(Boolean),
);
const userDataJson = computed(() =>
  userDataResult.value ? JSON.stringify(userDataResult.value, null, 2) : "",
);
const kubeOvnVpcs = ref<{ name: string; namespace: string; cidr: string }[]>([]);
const kubeOvnSubnets = ref<
  { name: string; namespace: string; cidr: string; vpc: string; provider?: string }[]
>([]);
const kubeOvnAttachments = computed(() =>
  kubeOvnSubnets.value.filter((subnet) => subnet.provider?.endsWith(".ovn")),
);
const kubeOvnVpcForm = ref({ name: "" });
const kubeOvnSubnetForm = ref({
  name: "",
  namespace: "",
  cidr: "",
  gateway: "",
});
const kubeOvnActionBusy = ref("");
type WorkloadPool = {
  name: string;
  role: string;
  vm_count: number;
  pod_count: number;
  vms: { name: string; phase: string; node: string }[];
  pods: { name: string; phase: string; node: string }[];
};
const workloadPools = ref<WorkloadPool[]>([]);
const poolBusy = ref(false);
const poolError = ref("");
const poolGroupBy = ref<"namespace" | "label">("namespace");
const poolLabel = ref("agent-stack.io/pool");
const poolDefinitions = ref<WorkloadPoolDefinition[]>([]);
const poolForm = ref({
  name: "",
  role: "VNF_VM",
  selector_type: "namespace",
  selector_value: "",
  description: "",
});
const poolFormBusy = ref(false);
const poolFormError = ref("");
const poolFilter = ref<WorkloadPoolDefinition | null>(null);

async function loadPoolDefinitions(): Promise<void> {
  try {
    poolDefinitions.value = (
      await getWorkloadPoolDefinitions(selectedTenantId.value, selectedProjectId.value)
    ).results;
  } catch (cause) {
    poolFormError.value = cause instanceof Error ? cause.message : String(cause);
  }
}

async function addPoolDefinition(): Promise<void> {
  if (!poolForm.value.name.trim() || !poolForm.value.selector_value.trim()) return;
  poolFormBusy.value = true;
  poolFormError.value = "";
  try {
    const created = await createWorkloadPoolDefinition(selectedTenantId.value, selectedProjectId.value, {
      ...poolForm.value,
      name: poolForm.value.name.trim(),
      selector_value: poolForm.value.selector_value.trim(),
    });
    await loadPoolDefinitions();
    poolForm.value.name = "";
    poolForm.value.selector_value = "";
    ElMessage.success(tf("Workload pool {0} saved.", created.name));
  } catch (cause) {
    poolFormError.value = cause instanceof Error ? cause.message : String(cause);
  } finally {
    poolFormBusy.value = false;
  }
}

async function removePoolDefinition(item: WorkloadPoolDefinition): Promise<void> {
  try {
    await ElMessageBox.confirm(
      tf("Delete workload pool {0}?", item.name),
      t("Confirm delete"),
      { type: "warning" },
    );
  } catch {
    return;
  }
  poolFormBusy.value = true;
  try {
    await deleteWorkloadPoolDefinition(selectedTenantId.value, selectedProjectId.value, item.id);
    await loadPoolDefinitions();
  } catch (cause) {
    poolFormError.value = cause instanceof Error ? cause.message : String(cause);
  } finally {
    poolFormBusy.value = false;
  }
}

function poolVms(row: WorkloadPool): string {
  return row.vms.map((item) => item.name).join(", ");
}

function poolPods(row: WorkloadPool): string {
  const names = row.pods.slice(0, 6).map((item) => item.name).join(", ");
  return row.pods.length > 6 ? `${names} …` : names;
}

function configuredPoolCount(pool: WorkloadPoolDefinition): number {
  return workloadPools.value.filter((item) => {
    if (pool.selector_type === "namespace") return item.name === pool.selector_value;
    return item.name === pool.selector_value.split("=").slice(1).join("=");
  }).reduce((total, item) => total + item.vm_count + item.pod_count, 0);
}

async function inspectWorkloadPools(): Promise<void> {
  poolBusy.value = true;
  poolError.value = "";
  try {
    const result = await runKubevirtCommand("target.workload.observe", {
      group_by: poolGroupBy.value,
      pool_label: poolGroupBy.value === "label" ? poolLabel.value.trim() : undefined,
    });
    if (!result) {
      poolError.value = kubevirtError.value;
      return;
    }
    workloadPools.value = (result.pools as typeof workloadPools.value) ?? [];
    if (result.error) poolError.value = String(result.error);
  } finally {
    poolBusy.value = false;
  }
}

async function runKubevirtCommand(
  action: string,
  payload: Record<string, unknown>,
  timeoutMs = 45000,
  requireAvailable = true,
): Promise<Record<string, unknown> | null> {
  const agent = nodes.value.find(
    (node) => node.id === kubevirtAgentId.value && node.node_type === "target_cluster",
  );
  if (!agent || agent.status !== "online") {
    kubevirtError.value = t("The Target Agent must be online before KubeVirt can be changed.");
    return null;
  }
  kubevirtBusy.value = true;
  kubevirtError.value = "";
  try {
    const submitted = await createAgentCommand(agent.id, action, payload);
    const deadline = Date.now() + timeoutMs;
    const approvalPrompted = new Set<string>();
    while (Date.now() < deadline) {
      await new Promise((resolve) => setTimeout(resolve, 1500));
      const page = await getAgentCommands(agent.id);
      const command = page.results.find((entry) => entry.id === submitted.id);
      if (!command) continue;
      if (command.status === "waiting_approval") {
        if (approvalPrompted.has(command.id)) continue;
        approvalPrompted.add(command.id);
        try {
          await ElMessageBox.confirm(
            tf("Approve command plan {0}?", command.plan_hash),
            t("Command approval required"),
            { type: "warning" },
          );
        } catch {
          try {
            await cancelAgentCommand(command.id);
          } catch {
            // The command is already terminal or was claimed concurrently.
          }
          kubevirtError.value = t("Command approval declined.");
          return null;
        }
        try {
          await approveAgentCommand(command.id, command.plan_hash);
          ElMessage.success(t("Command approved; waiting for the Target Agent."));
        } catch (cause) {
          kubevirtError.value = cause instanceof Error ? cause.message : String(cause);
          return null;
        }
        continue;
      }
      if (command.status === "failed" || command.status === "blocked") {
        const error = command.error as Record<string, unknown> | null;
        kubevirtError.value = String(
          error?.code ?? error?.error_code ?? error?.detail ?? t("The KubeVirt action failed."),
        );
        return null;
      }
      if (command.status === "cancelled" || command.status === "expired") {
        kubevirtError.value = t("The command was cancelled before it ran.");
        return null;
      }
      if (command.status !== "succeeded") continue;
      const result = command.result as Record<string, unknown> | null;
      if (requireAvailable && !result?.available) {
        kubevirtError.value =
          result?.error === "kube_ovn_network_attachment_not_found"
            ? t("The selected VM network is missing from the VM namespace. Create it first.")
            : String(result?.error ?? t("The KubeVirt action was rejected."));
        return null;
      }
      return result;
    }
    kubevirtError.value = t("The Target Agent did not answer the KubeVirt action in time.");
    return null;
  } catch (cause) {
    kubevirtError.value = cause instanceof Error ? cause.message : String(cause);
    return null;
  } finally {
    kubevirtBusy.value = false;
  }
}

async function createKubevirtVm(): Promise<void> {
  if (!vmForm.value.name.trim()) return;
  vmActionBusy.value = "create";
  const diskUrl = vmForm.value.root_disk_url.trim();
  if (diskUrl && !diskUrl.startsWith("docker://") && !diskUrl.startsWith("https://")) {
    kubevirtError.value = t("Root disk URL must use https:// or docker://.");
    vmActionBusy.value = "";
    return;
  }
  const rootDisk = diskUrl
    ? {
        source: diskUrl.startsWith("docker://") ? "registry" : "http",
        url: diskUrl,
        size: vmForm.value.root_disk_size.trim() || "32Gi",
        storage_class: vmForm.value.root_disk_storage_class.trim() || undefined,
      }
    : undefined;
  const cloudInit = vmForm.value.cloud_init_user_data.trim()
    ? { user_data: vmForm.value.cloud_init_user_data }
    : undefined;
  const result = await runKubevirtCommand("target.kubevirt.create", {
    ...vmForm.value,
    image: vmForm.value.image.trim() || undefined,
    root_disk: rootDisk,
    cloud_init: cloudInit,
    name: vmForm.value.name.trim(),
    namespace: vmForm.value.namespace.trim(),
    hugepages: vmForm.value.hugepages || undefined,
    sriov_network: vmForm.value.sriov_network || undefined,
    kube_ovn_subnet: vmForm.value.kube_ovn_subnet || undefined,
    pool: vmForm.value.pool.trim() || vmForm.value.namespace.trim(),
  });
  if (result) {
    ElMessage.success(tf("Virtual machine {0} created.", String(result.name ?? vmForm.value.name)));
    vmForm.value.name = "";
    await inspectKubevirt();
  }
  vmActionBusy.value = "";
}

async function kubevirtPower(vm: KubevirtVm, running: boolean): Promise<void> {
  try {
    await ElMessageBox.confirm(
      running ? tf("Start virtual machine {0}?", vm.name) : tf("Stop virtual machine {0}?", vm.name),
      t("Confirm KubeVirt action"),
      { type: "warning" },
    );
  } catch {
    return;
  }
  vmActionBusy.value = `${vm.namespace}/${vm.name}`;
  const result = await runKubevirtCommand(
    running ? "target.kubevirt.start" : "target.kubevirt.stop",
    { name: vm.name, namespace: vm.namespace },
  );
  if (result) {
    ElMessage.success(running ? t("Start accepted.") : t("Stop accepted."));
    await inspectKubevirt();
  }
  vmActionBusy.value = "";
}

async function kubevirtMigrate(vm: KubevirtVm): Promise<void> {
  try {
    await ElMessageBox.confirm(
      tf("Migrate virtual machine {0} to another node?", vm.name),
      t("Confirm KubeVirt migration"),
      { type: "warning" },
    );
  } catch {
    return;
  }
  vmActionBusy.value = `${vm.namespace}/${vm.name}`;
  const result = await runKubevirtCommand("target.kubevirt.migrate", {
    name: vm.name,
    namespace: vm.namespace,
  });
  if (result) ElMessage.success(t("Live migration requested."));
  vmActionBusy.value = "";
}

async function installTargetControlStack(): Promise<void> {
  controlStackBusy.value = true;
  kubevirtError.value = "";
  try {
    const result = await runKubevirtCommand(
      "target.control_stack.apply",
      {},
      15 * 60 * 1000,
    );
    if (!result) return;
    controlStackComponents.value =
      (result.components as typeof controlStackComponents.value) ?? [];
    ElMessage.success(t("Target control stack installed and ready."));
  } finally {
    controlStackBusy.value = false;
  }
}

async function inspectTargetCapi(): Promise<void> {
  capiBusy.value = true;
  capiError.value = "";
  try {
    const result = await runKubevirtCommand("target.capi.observe", {}, 120000);
    if (!result) {
      capiError.value = kubevirtError.value;
      return;
    }
    let document: { items?: unknown } = {};
    try {
      document = JSON.parse(String(result.stdout ?? "{}")) as { items?: unknown };
    } catch {
      capiError.value = t("The CAPI inventory is not valid JSON.");
      return;
    }
    const items = Array.isArray(document.items) ? document.items : [];
    capiRows.value = items
      .filter((item): item is Record<string, unknown> => Boolean(item && typeof item === "object"))
      .map((item) => {
        const metadata = (item.metadata as Record<string, unknown> | undefined) ?? {};
        const spec = (item.spec as Record<string, unknown> | undefined) ?? {};
        const status = (item.status as Record<string, unknown> | undefined) ?? {};
        const replicas = typeof spec.replicas === "number" ? spec.replicas : null;
        const ready = typeof status.readyReplicas === "number" ? status.readyReplicas : null;
        return {
          kind: String(item.kind ?? "Object"),
          name: String(metadata.name ?? ""),
          namespace: String(metadata.namespace ?? ""),
          replicas,
          ready,
        };
      })
      .sort((left, right) => `${left.kind}/${left.name}`.localeCompare(`${right.kind}/${right.name}`));
  } finally {
    capiBusy.value = false;
  }
}

async function validateWorkerNtp(): Promise<void> {
  const ironicIps = ntpIronicIps.value
    .split(",")
    .map((value) => value.trim())
    .filter(Boolean);
  const sources = ntpSources.value
    .split(",")
    .map((value) => value.trim())
    .filter(Boolean);
  if (!ironicIps.length || !sources.length) {
    ntpError.value = t("Enter the Ironic internal NTP IPs and the worker NTP sources.");
    return;
  }
  ntpBusy.value = true;
  ntpError.value = "";
  try {
    const result = await runKubevirtCommand(
      "target.worker.ntp.validate",
      { ironic_internal_ips: ironicIps, ntp_sources: sources },
      60000,
      false,
    );
    if (result) {
      ntpResult.value = result;
      ElMessage.success(t("Worker NTP sources validated."));
    } else {
      ntpError.value = kubevirtError.value;
    }
  } finally {
    ntpBusy.value = false;
  }
}

async function verifyNodeUserData(): Promise<void> {
  const namespace = userDataNamespace.value.trim();
  const hosts = userDataHosts.value.map((value) => value.trim()).filter(Boolean);
  const cluster = userDataClusterName.value.trim();
  if (!namespace || (!hosts.length && !cluster)) {
    userDataError.value = t("Enter a namespace and select BareMetalHosts or a CAPI cluster.");
    return;
  }
  userDataBusy.value = true;
  userDataError.value = "";
  userDataResult.value = null;
  try {
    const payload: Record<string, unknown> = { namespace, bmh_names: hosts };
    if (cluster) payload.cluster_name = cluster;
    const result = await runKubevirtCommand(
      "target.metal3.user_data.verify",
      payload,
      60000,
      false,
    );
    if (result) {
      userDataResult.value = result;
      const missing = Array.isArray(result.missing) ? result.missing.length : 0;
      const drifted = Array.isArray(result.drifted) ? result.drifted.length : 0;
      ElMessage.success(tf("User-data verified: {0} missing, {1} drifted.", String(missing), String(drifted)));
    } else {
      userDataError.value = kubevirtError.value;
    }
  } finally {
    userDataBusy.value = false;
  }
}

async function unbindNodeUserData(): Promise<void> {
  const namespace = userDataNamespace.value.trim();
  const hosts = userDataHosts.value.map((value) => value.trim()).filter(Boolean);
  const cluster = userDataClusterName.value.trim();
  if (!namespace || (!hosts.length && !cluster)) {
    userDataError.value = t("Enter a namespace and select BareMetalHosts or a CAPI cluster.");
    return;
  }
  const scope = hosts.length
    ? tf("{0} BareMetalHost(s)", String(hosts.length))
    : tf("the BareMetalHosts of cluster {0}", cluster);
  try {
    await ElMessageBox.confirm(
      tf("Remove the user-data reference and managed Secret from {0}?", scope),
      t("Confirm user-data removal"),
      { type: "warning" },
    );
  } catch {
    return;
  }
  userDataBusy.value = true;
  userDataError.value = "";
  userDataResult.value = null;
  try {
    const payload: Record<string, unknown> = { namespace, bmh_names: hosts };
    if (cluster) payload.cluster_name = cluster;
    const result = await runKubevirtCommand(
      "target.metal3.user_data.unbind",
      payload,
      5 * 60 * 1000,
      false,
    );
    if (result) {
      userDataResult.value = result;
      ElMessage.success(t("Node user-data binding removed."));
    } else {
      userDataError.value = kubevirtError.value;
    }
  } finally {
    userDataBusy.value = false;
  }
}

const postPivotJson = computed(() =>
  postPivotResult.value ? JSON.stringify(postPivotResult.value, null, 2) : "",
);

async function bindNodeUserData(): Promise<void> {
  const namespace = userDataNamespace.value.trim();
  const hosts = userDataHosts.value.map((value) => value.trim()).filter(Boolean);
  const cluster = userDataClusterName.value.trim();
  const keys = userDataKeys.value
    .split("\n")
    .map((value) => value.trim())
    .filter(Boolean);
  if (!namespace || (!hosts.length && !cluster)) {
    userDataError.value = t("Enter a namespace and select BareMetalHosts or a CAPI cluster.");
    return;
  }
  if (!keys.length) {
    userDataError.value = t("Add at least one SSH public key for the node administrator.");
    return;
  }
  const ntp = userDataNtp.value
    .split(",")
    .map((value) => value.trim())
    .filter(Boolean);
  const userData: Record<string, unknown> = {
    host_role: userDataRole.value,
    admin_user: userDataAdmin.value.trim() || "aiagent",
    ip_family: userDataIpFamily.value,
    ssh_authorized_keys: keys,
  };
  if (ntp.length) userData.ntp_sources = ntp;
  userDataBusy.value = true;
  userDataError.value = "";
  userDataResult.value = null;
  try {
    const payload: Record<string, unknown> = { namespace, bmh_names: hosts, user_data: userData };
    if (cluster) payload.cluster_name = cluster;
    const result = await runKubevirtCommand(
      "target.metal3.user_data.bind",
      payload,
      5 * 60 * 1000,
      false,
    );
    if (result) {
      userDataResult.value = result;
      ElMessage.success(t("Node user-data bound to the selected BareMetalHosts."));
    } else {
      userDataError.value = kubevirtError.value;
    }
  } finally {
    userDataBusy.value = false;
  }
}

function postPivotTarget(): { namespace: string; cluster_name: string } | null {
  const namespace = postPivotNamespace.value.trim();
  const clusterName = postPivotClusterName.value.trim();
  if (!namespace || !clusterName) {
    postPivotError.value = t("Enter the namespace and CAPI cluster name first.");
    return null;
  }
  return { namespace, cluster_name: clusterName };
}

function addPoolRow(): void {
  postPivotPoolRows.value.push({ name: "", replicas: 1 });
}

function removePoolRow(index: number): void {
  if (postPivotPoolRows.value.length > 1) postPivotPoolRows.value.splice(index, 1);
}

async function loadTargetPools(): Promise<void> {
  const target = postPivotTarget();
  if (!target) return;
  postPivotBusy.value = "pools";
  postPivotError.value = "";
  try {
    const result = await runKubevirtCommand(
      "target.cluster.pools.observe",
      target,
      120000,
      false,
    );
    if (!result) {
      postPivotError.value = kubevirtError.value;
      return;
    }
    const pools = (result.pools as { name: string; replicas: number }[]) ?? [];
    postPivotPoolRows.value = pools.length
      ? pools.map((pool) => ({ name: pool.name, replicas: pool.replicas }))
      : [{ name: "", replicas: 1 }];
    postPivotResult.value = result;
    ElMessage.success(tf("Loaded {0} worker pool(s).", String(pools.length)));
  } finally {
    postPivotBusy.value = "";
  }
}

async function recycleTargetHosts(): Promise<void> {
  const target = postPivotTarget();
  if (!target) return;
  try {
    await ElMessageBox.confirm(
      tf("Unpause BareMetalHosts for cluster {0}?", target.cluster_name),
      t("Confirm post-pivot action"),
      { type: "warning" },
    );
  } catch {
    return;
  }
  postPivotBusy.value = "recycle";
  postPivotError.value = "";
  postPivotResult.value = null;
  postPivotPools.value = [];
  try {
    const names = postPivotBmhNames.value
      .split(",")
      .map((name) => name.trim())
      .filter(Boolean);
    const payload: Record<string, unknown> = { ...target };
    if (names.length) payload.bmh_names = names;
    const result = await runKubevirtCommand(
      "target.cluster.recycle",
      payload,
      15 * 60 * 1000,
      false,
    );
    if (result) {
      postPivotResult.value = result;
      ElMessage.success(t("BareMetalHosts recycled and settled."));
    } else {
      postPivotError.value = kubevirtError.value;
    }
  } finally {
    postPivotBusy.value = "";
  }
}

async function scaleTargetPools(): Promise<void> {
  const target = postPivotTarget();
  if (!target) return;
  const replicas: Record<string, number> = {};
  for (const row of postPivotPoolRows.value) {
    const name = row.name.trim();
    if (!name) {
      postPivotError.value = t("Add at least one worker pool name.");
      return;
    }
    if (name in replicas) {
      postPivotError.value = tf("Worker pool {0} is listed twice.", name);
      return;
    }
    if (!Number.isInteger(row.replicas) || row.replicas < 0) {
      postPivotError.value = t("Pool replicas must be non-negative integers.");
      return;
    }
    replicas[name] = row.replicas;
  }
  try {
    await ElMessageBox.confirm(
      tf("Scale {0} worker pool(s) for cluster {1}?", String(Object.keys(replicas).length), target.cluster_name),
      t("Confirm post-pivot action"),
      { type: "warning" },
    );
  } catch {
    return;
  }
  postPivotBusy.value = "scale";
  postPivotError.value = "";
  postPivotResult.value = null;
  postPivotPools.value = [];
  try {
    const result = await runKubevirtCommand(
      "target.cluster.scale_pools",
      { ...target, pool_replicas: replicas },
      20 * 60 * 1000,
      false,
    );
    if (result) {
      postPivotPools.value = (result.pools as typeof postPivotPools.value) ?? [];
      postPivotResult.value = result;
      ElMessage.success(t("Worker pools scaled and ready."));
    } else {
      postPivotError.value = kubevirtError.value;
    }
  } finally {
    postPivotBusy.value = "";
  }
}

async function inspectKubeOvn(): Promise<void> {
  const agent = nodes.value.find(
    (node) => node.id === kubevirtAgentId.value && node.node_type === "target_cluster",
  );
  if (!agent || agent.status !== "online") {
    kubeOvnError.value = t("The Target Agent must be online before Kube-OVN can be inspected.");
    return;
  }
  kubeOvnBusy.value = true;
  kubeOvnError.value = "";
  try {
    const result = await runKubevirtCommand("target.kubeovn.observe", {});
    if (!result) {
      kubeOvnError.value = kubevirtError.value;
      return;
    }
    kubeOvnVpcs.value = (result.vpcs as typeof kubeOvnVpcs.value) ?? [];
    kubeOvnSubnets.value = (result.subnets as typeof kubeOvnSubnets.value) ?? [];
    kubeOvnTunnelType.value = String(result.tunnel_type ?? "");
  } finally {
    kubeOvnBusy.value = false;
  }
}

async function createKubeOvnVpc(): Promise<void> {
  const name = kubeOvnVpcForm.value.name.trim();
  if (!name) return;
  kubeOvnActionBusy.value = "vpc";
  kubeOvnError.value = "";
  try {
    const result = await runKubevirtCommand("target.kubeovn.create_vpc", { name });
    if (result) {
      ElMessage.success(t("Kube-OVN VPC created."));
      kubeOvnVpcForm.value.name = "";
      await inspectKubeOvn();
    } else {
      kubeOvnError.value = kubevirtError.value;
    }
  } finally {
    kubeOvnActionBusy.value = "";
  }
}

async function createKubeOvnSubnet(): Promise<void> {
  const form = kubeOvnSubnetForm.value;
  if (!form.name.trim() || !form.namespace.trim() || !form.cidr.trim()) return;
  kubeOvnActionBusy.value = "subnet";
  kubeOvnError.value = "";
  try {
    const payload: Record<string, unknown> = {
      name: form.name.trim(),
      namespace: form.namespace.trim(),
      cidr: form.cidr.trim(),
    };
    if (form.gateway.trim()) payload.gateway = form.gateway.trim();
    const result = await runKubevirtCommand(
      "target.kubeovn.create_attachment",
      payload,
    );
    if (result) {
      ElMessage.success(t("Kube-OVN VM network created; select it when creating a VM."));
      kubeOvnSubnetForm.value.name = "";
      kubeOvnSubnetForm.value.cidr = "";
      kubeOvnSubnetForm.value.gateway = "";
      await inspectKubeOvn();
    } else {
      kubeOvnError.value = kubevirtError.value;
    }
  } finally {
    kubeOvnActionBusy.value = "";
  }
}
async function deleteKubeOvnVpc(row: { name: string }): Promise<void> {
  try {
    await ElMessageBox.confirm(
      t("Delete this VPC? VPCs that still contain subnets are refused."),
      t("Delete VPC"),
      { type: "warning" },
    );
  } catch {
    return;
  }
  kubeOvnActionBusy.value = `vpc:${row.name}`;
  kubeOvnError.value = "";
  try {
    const result = await runKubevirtCommand("target.kubeovn.delete_vpc", {
      name: row.name,
    });
    if (result) {
      ElMessage.success(t("Kube-OVN VPC deleted."));
      await inspectKubeOvn();
    } else {
      kubeOvnError.value = kubevirtError.value;
    }
  } finally {
    kubeOvnActionBusy.value = "";
  }
}

async function deleteKubeOvnNetwork(row: {
  name: string;
  namespace: string;
  provider?: string;
}): Promise<void> {
  if (!row.provider) return;
  try {
    await ElMessageBox.confirm(
      t("Delete this VM network and its OVN subnet?"),
      t("Delete VM network"),
      { type: "warning" },
    );
  } catch {
    return;
  }
  kubeOvnActionBusy.value = `delete:${row.provider}`;
  kubeOvnError.value = "";
  try {
    const result = await runKubevirtCommand("target.kubeovn.delete_attachment", {
      name: row.name,
      namespace: row.namespace,
    });
    if (result) {
      ElMessage.success(t("Kube-OVN VM network deleted."));
      await inspectKubeOvn();
    } else {
      kubeOvnError.value = kubevirtError.value;
    }
  } finally {
    kubeOvnActionBusy.value = "";
  }
}

const offlineBundle = ref<OfflineReproBundle | null>(null);
const offlineBusy = ref(false);
const offlineError = ref("");
const offlineCategory = ref("ALL");

const offlineFiles = computed(() => {
  const files = offlineBundle.value?.files ?? [];
  if (offlineCategory.value === "ALL") return files;
  return files.filter((file) => file.category === offlineCategory.value);
});
const offlineCategories = computed(() => {
  const seen = new Set((offlineBundle.value?.files ?? []).map((file) => file.category));
  return Array.from(seen).sort();
});

async function loadOfflineBundle(): Promise<void> {
  offlineBusy.value = true;
  offlineError.value = "";
  try {
    const bundle = await getOfflineRepoBundle();
    offlineBundle.value = bundle;
    if (!bundle.available) {
      offlineError.value = bundle.error ?? t("The offline bundle is not present on this host.");
    }
  } catch (cause) {
    offlineError.value = cause instanceof Error ? cause.message : String(cause);
  } finally {
    offlineBusy.value = false;
  }
}

watch(
  targetAgents,
  (agents) => {
    if (!kubevirtAgentId.value && agents.length) kubevirtAgentId.value = agents[0].id;
  },
  { immediate: true },
);

async function inspectKubevirt(): Promise<void> {
  const agent = nodes.value.find(
    (node) => node.id === kubevirtAgentId.value && node.node_type === "target_cluster",
  );
  if (!agent || agent.status !== "online") {
    kubevirtError.value = t("The Target Agent must be online before KubeVirt can be inspected.");
    return;
  }
  kubevirtBusy.value = true;
  kubevirtError.value = "";
  kubevirtVms.value = [];
  kubevirtCount.value = 0;
  kubevirtNamespaces.value = [];
  try {
    const submitted = await createAgentCommand(agent.id, "target.kubevirt.observe", {});
    const deadline = Date.now() + 30000;
    while (Date.now() < deadline) {
      await new Promise((resolve) => setTimeout(resolve, 1500));
      const page = await getAgentCommands(agent.id);
      const command = page.results.find((entry) => entry.id === submitted.id);
      if (!command) continue;
      if (command.status === "failed") {
        kubevirtError.value = String(
          (command.error as Record<string, unknown> | null)?.code ??
            (command.error as Record<string, unknown> | null)?.detail ??
            "KubeVirt inventory failed",
        );
        return;
      }
      if (command.status !== "succeeded") continue;
      const result = command.result as
        | { available?: boolean; count?: number; namespaces?: string[]; items?: KubevirtVm[] }
        | null;
      if (!result?.available) {
        kubevirtError.value = t("KubeVirt is not reachable in this target cluster.");
        return;
      }
      kubevirtCount.value = result.count ?? result.items?.length ?? 0;
      kubevirtNamespaces.value = result.namespaces ?? [];
      kubevirtVms.value = result.items ?? [];
      return;
    }
    kubevirtError.value = t("The Target Agent did not answer the KubeVirt inventory in time.");
  } catch (cause) {
    kubevirtError.value = cause instanceof Error ? cause.message : String(cause);
  } finally {
    kubevirtBusy.value = false;
  }
}
const onlineNodes = computed(() => nodes.value.filter((node) => node.status === "online"));
const failedDeployments = computed(() => deployments.value.filter((item) => item.status === "failed"));
const activeDeployments = computed(() =>
  deployments.value.filter((item) => !["succeeded", "failed", "cancelled"].includes(item.status)),
);
const recentCommands = computed(() =>
  [...commands.value].sort((left, right) => right.created_at.localeCompare(left.created_at)),
);
const kubernetesUpgradeCommands = computed(() =>
  recentCommands.value.filter((command) => command.command_type === "cluster.kubernetes.version.upgrade"),
);
const kubernetesRollbackCommands = computed(() =>
  recentCommands.value.filter((command) => command.command_type === "cluster.kubernetes.version.rollback"),
);
const latestActivity = computed(() => {
  const commandTimes = commands.value.map((item) => item.finished_at ?? item.started_at ?? item.created_at);
  const deploymentTimes = deployments.value.map((item) => item.updated_at);
  const ordered = [...commandTimes, ...deploymentTimes].sort();
  return ordered.length ? ordered[ordered.length - 1] : null;
});

async function loadTenants(): Promise<void> {
  loading.value = true;
  error.value = "";
  try {
    const response = await getTenants();
    tenants.value = response.results;
    if (!tenants.value.some((tenant) => tenant.id === selectedTenantId.value)) {
      selectedTenantId.value = tenants.value[0]?.id ?? "";
    }
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Unable to load tenant scope.";
  } finally {
    loading.value = false;
  }
}

async function loadProjects(tenantId: string): Promise<void> {
  projects.value = [];
  nodes.value = [];
  deployments.value = [];
  commands.value = [];
  commandCount.value = 0;
  commandOffset.value = 0;
  selectedProjectId.value = "";
  if (!tenantId) return;
  try {
    const response = await getProjects(tenantId);
    projects.value = response.results;
    selectedProjectId.value = projects.value[0]?.id ?? "";
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Unable to load project scope.";
  }
}

const bmcDialogVisible = ref(false);
const bmcDialogMachine = ref<FleetMachine | null>(null);
const bmcEndpoint = ref("");
const bmcCredentialRef = ref("");
const bmcTrustBundleRef = ref("");
const bmcBusy = ref(false);
const bmcMessage = ref("");
const lifecycleBusy = ref<string | null>(null);
const lifecycleMessage = ref("");

function openBmcDialog(machine: FleetMachine): void {
  bmcDialogMachine.value = machine;
  bmcEndpoint.value = machine.bmc_host ?? "";
  bmcCredentialRef.value = machine.bmc_credential_ref ?? "";
  bmcTrustBundleRef.value = machine.bmc_trust_bundle_ref ?? "";
  bmcMessage.value = "";
  bmcDialogVisible.value = true;
}

async function saveBmcConfig(): Promise<void> {
  const machine = bmcDialogMachine.value;
  if (!machine || !machine.machine_id || !selectedTenantId.value || !selectedProjectId.value) return;
  const endpoint = bmcEndpoint.value.trim();
  const credentialRef = bmcCredentialRef.value.trim();
  if (!endpoint || !credentialRef) {
    bmcMessage.value = t("BMC endpoint and credential reference are both required.");
    return;
  }
  bmcBusy.value = true;
  bmcMessage.value = "";
  try {
    await configureFleetMachineBmc(
      selectedTenantId.value,
      selectedProjectId.value,
      machine.machine_id,
      {
        endpoint,
        credential_ref: credentialRef,
        ...(bmcTrustBundleRef.value.trim() ? { trust_bundle_ref: bmcTrustBundleRef.value.trim() } : {}),
      },
    );
    bmcMessage.value = t("BMC configuration saved.");
    bmcDialogVisible.value = false;
    await refreshData();
  } catch (cause) {
    bmcMessage.value =
      cause instanceof Error ? cause.message : "Unable to save the BMC configuration.";
  } finally {
    bmcBusy.value = false;
  }
}

async function moveMachineLifecycle(machine: FleetMachine, target: string): Promise<void> {
  if (!machine.machine_id || !selectedTenantId.value || !selectedProjectId.value) return;
  const reason = window.prompt(
    "Why is this machine moving to " + target + "? (10-500 characters)",
  );
  if (reason === null) return;
  if (reason.trim().length < 10) {
    lifecycleMessage.value = t("A review reason of at least 10 characters is required.");
    return;
  }
  lifecycleBusy.value = machine.machine_id;
  lifecycleMessage.value = "";
  try {
    await reviewFleetMachineLifecycle(
      selectedTenantId.value,
      selectedProjectId.value,
      machine.machine_id,
      {
        expected_state: machine.lifecycle_state || "discovered",
        target_state: target,
        reason: reason.trim(),
      },
    );
    lifecycleMessage.value = tf("Lifecycle moved to {0}.", target);
    await refreshData();
  } catch (cause) {
    lifecycleMessage.value =
      cause instanceof Error ? cause.message : "Unable to review the machine lifecycle.";
  } finally {
    lifecycleBusy.value = null;
  }
}

const discoveryBusy = ref(false);
const discoveryMessage = ref("");
const discoveryResult = ref<FleetDiscoveryResult | null>(null);

async function runDiscovery(): Promise<void> {
  if (!selectedTenantId.value || !selectedProjectId.value) return;
  if (
    !window.confirm(
      "Boot every configured machine into the inspection image once, then queue metal3.host.inspect on the online EPH nodes?",
    )
  ) {
    return;
  }
  discoveryBusy.value = true;
  discoveryMessage.value = "";
  discoveryResult.value = null;
  try {
    const result = await runFleetDiscovery(
      selectedTenantId.value,
      selectedProjectId.value,
    );
    discoveryResult.value = result;
    const inspectText = result.inspect.queued.length
      ? `inspection queued on ${result.inspect.queued.length} EPH node(s)`
      : `inspection not queued (${result.inspect.reason || "no online EPH"})`;
    discoveryMessage.value = `Discovery: ${result.executed}/${result.machine_count} machine(s) booted; ${inspectText}.`;
  } catch (cause) {
    discoveryMessage.value =
      cause instanceof Error ? cause.message : "Unable to run the discovery chain.";
  } finally {
    discoveryBusy.value = false;
  }
}

const labWorkflow = ref<LabWorkflowReport | null>(null);
const labWorkflowError = ref("");

async function loadLabWorkflow(): Promise<void> {
  try {
    labWorkflow.value = await getLabWorkflow();
    labWorkflowError.value = "";
  } catch (cause) {
    labWorkflow.value = null;
    labWorkflowError.value =
      cause instanceof Error ? cause.message : "Unable to probe the lab workflow.";
  }
}

async function refreshData(): Promise<void> {
  const generation = ++refreshGeneration;
  if (!selectedTenantId.value || !selectedProjectId.value) {
    nodes.value = [];
    inventory.value = [];
    inventoryCount.value = 0;
    deployments.value = [];
    commands.value = [];
    commandCount.value = 0;
    refreshing.value = false;
    return;
  }
  refreshing.value = true;
  error.value = "";
  try {
    const [nodePage, deploymentPage, inventoryPage] = await Promise.all([
      getAgentNodes(selectedTenantId.value, selectedProjectId.value),
      getClusterDeployments(selectedTenantId.value, selectedProjectId.value),
      getFleetMachines(selectedTenantId.value, selectedProjectId.value, {
        limit: 200,
        search: inventorySearch.value,
        status: inventoryStatus.value,
        nodeType: inventoryNodeType.value,
      }),
    ]);
    if (generation !== refreshGeneration) return;
    const commandPage = await getProjectAgentCommands(
      selectedTenantId.value,
      selectedProjectId.value,
      {
        limit: commandPageSize,
        offset: commandOffset.value,
        status: commandStatus.value,
      },
    );
    if (generation !== refreshGeneration) return;
    nodes.value = nodePage.results;
    inventory.value = inventoryPage.results;
    inventoryCount.value = inventoryPage.count;
    deployments.value = deploymentPage.results;
    commands.value = commandPage.results;
    commandCount.value = commandPage.count;
  } catch (cause) {
    if (generation !== refreshGeneration) return;
    error.value = cause instanceof Error ? cause.message : "Unable to refresh Metal3 fleet data.";
  } finally {
    if (generation === refreshGeneration) refreshing.value = false;
  }
}

function setCommandStatus(value: string): void {
  commandStatus.value = value;
  commandOffset.value = 0;
  void refreshData();
}

function changeCommandPage(direction: -1 | 1): void {
  const nextOffset = commandOffset.value + direction * commandPageSize;
  if (nextOffset < 0 || nextOffset >= commandCount.value) return;
  commandOffset.value = nextOffset;
  void refreshData();
}

const sriovPciAddresses = computed(() => {
  const addresses = new Set<string>();
  const visit = (value: unknown): void => {
    if (typeof value === "string") {
      const matches = value.match(/(?:[0-9a-fA-F]{4}:)?[0-9a-fA-F]{2}:[0-9a-fA-F]{2}\.[0-7]/g) ?? [];
      for (const match of matches) addresses.add(match.length === 7 ? "0000:" + match : match.toLowerCase());
    } else if (Array.isArray(value)) {
      value.forEach(visit);
    } else if (value && typeof value === "object") {
      Object.values(value as Record<string, unknown>).forEach(visit);
    }
  };
  inventory.value.forEach((machine) => visit(machine.hardware_inventory));
  return [...addresses].sort();
});

function loadSriovConfig(deploymentId: string): void {
  const deployment = deployments.value.find((item) => item.id === deploymentId);
  const workerConfig = deployment?.spec.worker_provisioning;
  const configured = workerConfig && typeof workerConfig === "object"
    ? (workerConfig as Record<string, unknown>).sriov_device_plugin
    : null;
  sriovPools.value = configured && typeof configured === "object" && !Array.isArray(configured)
    ? JSON.parse(JSON.stringify(configured)) as Record<string, any>
    : {};
  sriovSaveMessage.value = "";
}

async function saveSriovConfig(): Promise<void> {
  if (!selectedSriovDeploymentId.value || !sriovEditor.value?.validate()) return;
  sriovSaving.value = true;
  sriovSaveMessage.value = "";
  try {
    const updated = await updateClusterSriovDevicePlugin(
      selectedSriovDeploymentId.value,
      sriovPools.value,
    );
    const index = deployments.value.findIndex((item) => item.id === updated.id);
    if (index >= 0) deployments.value[index] = updated;
    sriovSaveMessage.value = t("SR-IOV pool configuration saved to the deployment. It will be included in the Target Agent worker provisioning command.");
  } catch (cause) {
    sriovSaveMessage.value = cause instanceof Error ? cause.message : "Unable to save SR-IOV configuration.";
  } finally {
    sriovSaving.value = false;
  }
}

async function loadPowerState(machine: FleetMachine): Promise<void> {
  const tenant = selectedTenantId.value;
  const project = selectedProjectId.value;
  if (!tenant || !project || !machine.machine_id) return;
  try {
    const snapshot = await readMachinePower(tenant, project, machine.machine_id);
    powerStates.value = {
      ...powerStates.value,
      [machine.machine_id]: snapshot.power_state || t("Unknown"),
    };
  } catch {
    powerStates.value = { ...powerStates.value, [machine.machine_id]: t("Unavailable") };
  }
}

async function runPowerAction(machine: FleetMachine, action: string): Promise<void> {
  const tenant = selectedTenantId.value;
  const project = selectedProjectId.value;
  if (!tenant || !project || !machine.machine_id) return;
  if (action === "state") {
    await loadPowerState(machine);
    return;
  }
  if (action !== "on" && !window.confirm(tf("Apply {0} to {1}?", action, machine.bmh_name || machine.machine_id))) {
    return;
  }
  powerBusy.value = `${machine.machine_id}:${action}`;
  try {
    const result = await powerMachine(tenant, project, machine.machine_id, action, true);
    ElMessage.success(tf("Power action {0} accepted for {1}.", action, result.name));
    await loadPowerState(machine);
  } catch (cause) {
    ElMessage.error(cause instanceof Error ? cause.message : t("The power action was rejected."));
  } finally {
    powerBusy.value = "";
  }
}

async function checkPxeChain(): Promise<void> {
  const eph = ephNodes.value.find((node) => node.status === "online");
  if (!eph) {
    pxeChainMessage.value = t("No online EPH Agent is available for the PXE chain check.");
    return;
  }
  const names = window.prompt(
    t("BMH names, comma separated. Leave empty for every BMH in the namespace."),
    "",
  );
  if (names === null) return;
  const host_names = names
    .split(",")
    .map((name) => name.trim())
    .filter(Boolean);
  pxeChainBusy.value = true;
  pxeChainMessage.value = "";
  try {
    const command = await createAgentCommand(eph.id, "eph.metal3.pxe.observe", {
      namespace: "metal3",
      ...(host_names.length ? { host_names } : {}),
    });
    pxeChainMessage.value = tf("PXE chain check queued: {0}", command.id);
  } catch (cause) {
    pxeChainMessage.value =
      cause instanceof Error ? cause.message : t("Unable to queue the PXE chain check.");
  } finally {
    pxeChainBusy.value = false;
  }
}

async function runPxeBoot(execution: boolean): Promise<void> {
  if (!selectedTenantId.value || !selectedProjectId.value) return;
  if (execution && !window.confirm("Set a one-time PXE boot override and reset every BMC-configured machine?")) {
    return;
  }
  pxeBootBusy.value = true;
  pxeBootMessage.value = "";
  try {
    pxeBootResults.value = await pxeBootFleetMachines(
      selectedTenantId.value,
      selectedProjectId.value,
      execution,
    );
    const result = pxeBootResults.value;
    pxeBootMessage.value =
      (execution ? "Executed " : "Planned ") +
      result.machine_count +
      " machine(s).";
    await refreshData();
  } catch (cause) {
    pxeBootMessage.value =
      cause instanceof Error ? cause.message : "Unable to reach the BMC fleet.";
  } finally {
    pxeBootBusy.value = false;
  }
}

async function ingestBmhInventory(): Promise<void> {
  if (!selectedTenantId.value || !selectedProjectId.value) return;
  bmhIngestMessage.value = "";
  bmhIngestResult.value = null;
  let document: unknown;
  try {
    document = JSON.parse(bmhDocumentText.value);
  } catch {
    bmhIngestMessage.value = t("Inspection output must be valid JSON.");
    return;
  }
  bmhIngestBusy.value = true;
  try {
    bmhIngestResult.value = await ingestFleetBmhInventory(
      selectedTenantId.value,
      selectedProjectId.value,
      document,
    );
    bmhIngestMessage.value =
      bmhIngestResult.value.matched +
      " of " +
      bmhIngestResult.value.host_count +
      " host(s) matched.";
    await refreshData();
  } catch (cause) {
    bmhIngestMessage.value =
      cause instanceof Error ? cause.message : "Unable to ingest inspection output.";
  } finally {
    bmhIngestBusy.value = false;
  }
}

async function collectAllNetworks(): Promise<void> {
  if (!selectedTenantId.value || !selectedProjectId.value) return;
  collectBusy.value = true;
  collectMessage.value = "";
  try {
    const result = await collectFleetNetwork(selectedTenantId.value, selectedProjectId.value);
    collectMessage.value =
      tf("Queued {0} node(s), skipped {1}.", result.queued_count, result.skipped_count);
    await refreshData();
  } catch (cause) {
    collectMessage.value = cause instanceof Error ? cause.message : "Unable to queue network collection.";
  } finally {
    collectBusy.value = false;
  }
}

function firmwareMachineId(machine: FleetMachine): string {
  return machine.identity.machine_id ?? "";
}

function networkMachineId(machine: FleetMachine): string {
  return machine.identity.machine_id || "";
}

async function openNetworkPanel(machine: FleetMachine): Promise<void> {
  networkMachine.value = machine;
  networkVerification.value = null;
  networkObserveMessage.value = "";
  networkError.value = "";
  networkHostRole.value = "worker";
  networkDialogVisible.value = true;
  await loadNetworkVerification();
}

async function loadNetworkVerification(): Promise<void> {
  const machineId = networkMachine.value ? networkMachineId(networkMachine.value) : "";
  if (!machineId || !selectedTenantId.value || !selectedProjectId.value) {
    networkError.value = t("This machine has no persisted hardware record.");
    return;
  }
  networkLoading.value = true;
  networkError.value = "";
  try {
    networkVerification.value = await verifyFleetMachineNetwork(
      selectedTenantId.value,
      selectedProjectId.value,
      machineId,
      networkHostRole.value,
    );
  } catch (cause) {
    networkVerification.value = null;
    networkError.value = cause instanceof Error ? cause.message : "Unable to verify host network.";
  } finally {
    networkLoading.value = false;
  }
}

async function requestNetworkObservation(): Promise<void> {
  const machine = networkMachine.value;
  if (!machine) return;
  networkObserveMessage.value = "";
  networkError.value = "";
  try {
    await createAgentCommand(machine.identity.agent_node_id, "host.network.observe", {});
    networkObserveMessage.value = t("Observation queued. Wait for the Agent to finish, then re-check.");
  } catch (cause) {
    networkError.value = cause instanceof Error ? cause.message : "Unable to queue network observation.";
  }
}

function networkFindingType(status: string): "success" | "danger" | "warning" {
  if (status === "pass") return "success";
  if (status === "fail") return "danger";
  return "warning";
}

async function openFirmwarePanel(machine: FleetMachine): Promise<void> {
  if (!selectedTenantId.value || !selectedProjectId.value) return;
  firmwareMachine.value = machine;
  firmwareState.value = null;
  firmwareJobs.value = [];
  firmwareError.value = "";
  firmwareMessage.value = "";
  firmwareImageUrl.value = "";
  firmwareComponent.value = "";
  firmwareApplyTime.value = "Immediate";
  firmwareDialogVisible.value = true;
  await loadFirmwareState();
}

async function loadFirmwareState(): Promise<void> {
  const machineId = firmwareMachine.value ? firmwareMachineId(firmwareMachine.value) : "";
  if (!machineId) {
    firmwareError.value = t("This machine has no persisted hardware record or BMC configuration.");
    return;
  }
  firmwareLoading.value = true;
  firmwareError.value = "";
  try {
    firmwareState.value = await getMachineFirmware(
      selectedTenantId.value,
      selectedProjectId.value,
      machineId,
    );
    firmwareJobs.value = firmwareState.value.jobs;
  } catch (cause) {
    firmwareError.value = cause instanceof Error ? cause.message : "Unable to load BMC firmware inventory.";
  } finally {
    firmwareLoading.value = false;
  }
}

async function applyFirmwareUpgrade(): Promise<void> {
  const machineId = firmwareMachine.value ? firmwareMachineId(firmwareMachine.value) : "";
  if (!machineId || !firmwareImageUrl.value.trim()) {
    firmwareError.value = t("An HTTPS firmware image URL is required.");
    return;
  }
  firmwareBusy.value = true;
  firmwareError.value = "";
  firmwareMessage.value = "";
  try {
    const job = await submitFirmwareUpgrade(
      selectedTenantId.value,
      selectedProjectId.value,
      machineId,
      {
        image_url: firmwareImageUrl.value.trim(),
        component: firmwareComponent.value.trim(),
        apply_time: firmwareApplyTime.value,
      },
    );
    firmwareJobs.value = [job, ...firmwareJobs.value.filter((item) => item.id !== job.id)];
    firmwareMessage.value = t("Firmware update submitted to the BMC. The task monitor is polled below.");
  } catch (cause) {
    firmwareError.value = cause instanceof Error ? cause.message : "Unable to submit firmware upgrade.";
  } finally {
    firmwareBusy.value = false;
  }
}

async function refreshFirmwareJob(job: FirmwareUpdateJob): Promise<void> {
  const machineId = firmwareMachine.value ? firmwareMachineId(firmwareMachine.value) : "";
  if (!machineId) return;
  try {
    const updated = await getFirmwareUpdateJob(
      selectedTenantId.value,
      selectedProjectId.value,
      machineId,
      job.id,
    );
    firmwareJobs.value = firmwareJobs.value.map((item) =>
      item.id === updated.id ? updated : item,
    );
  } catch (cause) {
    firmwareError.value = cause instanceof Error ? cause.message : "Unable to refresh firmware task.";
  }
}

function firmwareStatusType(status: string): "success" | "warning" | "danger" | "info" {
  if (status === "succeeded") return "success";
  if (status === "failed") return "danger";
  if (status === "running") return "warning";
  return "info";
}

function statusType(status: string): "success" | "warning" | "danger" | "info" {
  if (["online", "succeeded", "healthy"].includes(status)) return "success";
  if (["running", "queued", "waiting_approval", "provisioning", "preflight_queued"].includes(status)) return "warning";
  if (["failed", "revoked", "offline"].includes(status)) return "danger";
  // `expired` is a terminal state: it is neither active (warning) nor failed
  // (danger), so it stays on the neutral info tag.
  return "info";
}

function commandStatusLabel(status: string): string {
  if (status === "expired") return "Expired";
  return status;
}

function deploymentDualAgent(deployment: ClusterDeployment): Record<string, unknown> {
  const dualAgent = deployment.plan_result?.dual_agent;
  return dualAgent && typeof dualAgent === "object" && !Array.isArray(dualAgent)
    ? (dualAgent as Record<string, unknown>)
    : {};
}

function deploymentPhaseLabel(deployment: ClusterDeployment): string {
  const phase = deploymentDualAgent(deployment).phase;
  if (phase === "pivot_simulation_ready") return "Pivot simulation ready";
  if (phase === "pivot_waiting_approval") return "Awaiting Pivot approval";
  if (phase === "target_agent_verification_pending") return "Target Agent verification pending";
  if (phase === "target_agent_adopted") return "Target Agent adopted cluster";
  if (phase === "pivot_metal3_ironic_postflight_pending") return "Metal3/Ironic postflight pending";
  if (phase === "pivot_postflight_verified") return "Pivot postflight verified";
  if (typeof phase === "string" && phase) return phase.replaceAll("_", " ");
  return "Handoff phase not reported";
}

function deploymentOwnershipLabel(deployment: ClusterDeployment): string {
  const dualAgent = deploymentDualAgent(deployment);
  if (dualAgent.target_agent_owns_cluster === true) return "Target Agent owns cluster";
  if (dualAgent.pivot_simulated === true) return "Simulation only · ownership unchanged";
  return "Ownership not transferred";
}

function nextKubernetesMinorVersion(deployment: ClusterDeployment): string | null {
  const currentMinor = Number(deployment.kubernetes_version.match(/^v1\.(\d+)/)?.[1]);
  if (!Number.isInteger(currentMinor)) return null;
  return supportedKubernetesVersions.find((version) => Number(version.split(".")[1]) === currentMinor + 1) ?? null;
}

function upgradeReadinessCommand(deployment: ClusterDeployment): AgentCommand | null {
  if (!deployment.target_node_id) return null;
  return (
    recentCommands.value.find(
      (command) =>
        command.command_type === "cluster.kubernetes.upgrade.readiness" &&
        command.node_id === deployment.target_node_id,
    ) ?? null
  );
}

function upgradeReadinessOutput(deployment: ClusterDeployment): Record<string, unknown> | null {
  const command = upgradeReadinessCommand(deployment);
  return command && command.result ? command.result : null;
}

function openBackupHistory(deployment: ClusterDeployment): void {
  backupHistoryDeployment.value = deployment;
  backupHistoryVisible.value = true;
  if (!backupStates.value[deployment.id]) {
    void loadEtcdBackup(deployment);
  }
}

function backupHistoryRows(): Array<EtcdBackupCommandSummary> {
  const deployment = backupHistoryDeployment.value;
  return deployment ? (backupStates.value[deployment.id]?.history ?? []) : [];
}

function openBackupPolicy(deployment: ClusterDeployment) {
  const state = backupStates.value[deployment.id];
  const policy = state && state.policy;
  backupPolicyDeployment.value = deployment;
  backupPolicyError.value = "";
  backupPolicyForm.value = {
    keep_count: policy && policy.valid ? policy.keep_count : 2,
    keep_max_age_hours: policy && policy.valid ? policy.keep_max_age_hours : 8760,
    pre_upgrade_keep_max_age_hours:
      policy && policy.valid ? policy.pre_upgrade_keep_max_age_hours : 168,
    min_free_gib: policy && policy.valid ? policy.min_free_bytes / GIB : 0.5,
    enabled: policy ? policy.enabled : true,
  };
  backupPolicyVisible.value = true;
}

async function saveBackupPolicy() {
  const deployment = backupPolicyDeployment.value;
  if (!deployment) return;
  backupPolicySaving.value = true;
  backupPolicyError.value = "";
  try {
    backupStates.value[deployment.id] = await setClusterDeploymentEtcdBackupPolicy(
      deployment.id,
      {
        keep_count: backupPolicyForm.value.keep_count,
        keep_max_age_hours: backupPolicyForm.value.keep_max_age_hours,
        pre_upgrade_keep_max_age_hours:
          backupPolicyForm.value.pre_upgrade_keep_max_age_hours,
        // The API speaks bytes; the dialog speaks GiB, because that is the unit
        // an operator thinks in when they decide how much room to leave.
        min_free_bytes: Math.round(backupPolicyForm.value.min_free_gib * GIB),
        enabled: backupPolicyForm.value.enabled,
      },
    );
    backupPolicyVisible.value = false;
  } catch (cause) {
    backupPolicyError.value =
      cause instanceof Error ? cause.message : "Unable to save the backup policy.";
  } finally {
    backupPolicySaving.value = false;
  }
}

async function checkEtcdBackupNow(deployment: ClusterDeployment) {
  backupBusy.value = deployment.id;
  backupMessages.value[deployment.id] = "";
  try {
    const result = await checkClusterDeploymentEtcdBackup(deployment.id);
    backupMessages.value[deployment.id] = result.created
      ? "Read-only check queued as command " + result.command_id + "; reload Backups once it finishes."
      : "A check was already queued in this ten-minute window: command " + result.command_id + ".";
  } catch (cause) {
    backupMessages.value[deployment.id] =
      cause instanceof Error ? cause.message : "Unable to queue a backup check.";
  } finally {
    backupBusy.value = null;
  }
}

async function runEtcdBackupNow(deployment: ClusterDeployment) {
  backupBusy.value = deployment.id;
  backupMessages.value[deployment.id] = "";
  try {
    const result = await runClusterDeploymentEtcdBackup(deployment.id);
    backupMessages.value[deployment.id] = result.created
      ? "Backup queued as command " + result.command_id + "."
      : "This hour is already covered by command " + result.command_id + "; no second snapshot was taken.";
    await loadEtcdBackup(deployment);
  } catch (cause) {
    backupMessages.value[deployment.id] =
      cause instanceof Error ? cause.message : "Unable to queue a backup.";
  } finally {
    backupBusy.value = null;
  }
}

async function loadEtcdBackup(deployment: ClusterDeployment) {
  backupBusy.value = deployment.id;
  backupMessages.value[deployment.id] = "";
  try {
    backupStates.value[deployment.id] = await getClusterDeploymentEtcdBackup(deployment.id);
  } catch (cause) {
    backupMessages.value[deployment.id] =
      cause instanceof Error ? cause.message : "Unable to read the backup state.";
  } finally {
    backupBusy.value = null;
  }
}

function backupAgeHoursLabel(hours: number | null): string {
  if (hours === null) {
    return "never";
  }
  if (hours < 1) {
    return Math.round(hours * 60) + " min ago";
  }
  return hours.toFixed(1) + " h ago";
}

function backupAgeLabel(state: EtcdBackupState | undefined): string {
  if (!state || state.newest_age_hours === null || state.newest_age_hours === undefined) {
    return "no snapshot yet";
  }
  if (state.newest_age_hours < 1) return "minutes old";
  if (state.newest_age_hours < 48) return state.newest_age_hours.toFixed(1) + "h old";
  return (state.newest_age_hours / 24).toFixed(1) + "d old";
}

async function checkUpgradeReadiness(deployment: ClusterDeployment): Promise<void> {
  if (!deployment.target_node_id) {
    readinessMessages.value[deployment.id] = "A Target Agent must be assigned first.";
    return;
  }
  const targetAgent = nodes.value.find((node) => node.id === deployment.target_node_id);
  if (!targetAgent || targetAgent.status !== "online") {
    readinessMessages.value[deployment.id] = "The Target Agent must be online to report readiness.";
    return;
  }
  readinessBusy.value = deployment.id;
  readinessMessages.value[deployment.id] = "";
  try {
    await createAgentCommand(targetAgent.id, "cluster.kubernetes.upgrade.readiness", {});
    await refreshData();
    readinessMessages.value[deployment.id] =
      "Readiness probe queued; the Agent answers on its next poll.";
  } catch (cause) {
    readinessMessages.value[deployment.id] =
      cause instanceof Error ? cause.message : "Unable to request a readiness probe.";
  } finally {
    readinessBusy.value = null;
  }
}

function upgradeMode(deployment: ClusterDeployment): "simulation" | "execute" {
  return selectedUpgradeModes.value[deployment.id] ?? "simulation";
}

function setUpgradeMode(deploymentId: string, mode: "simulation" | "execute"): void {
  selectedUpgradeModes.value[deploymentId] = mode;
}

function selectedKubernetesVersion(deployment: ClusterDeployment): string {
  return selectedKubernetesVersions.value[deployment.id] ?? nextKubernetesMinorVersion(deployment) ?? "";
}

function isNextKubernetesMinorVersion(deployment: ClusterDeployment, version: string): boolean {
  return nextKubernetesMinorVersion(deployment) === version;
}

function setSelectedKubernetesVersion(deploymentId: string, version: string): void {
  selectedKubernetesVersions.value[deploymentId] = version;
}

function targetAgentOnline(deployment: ClusterDeployment): boolean {
  return nodes.value.some((node) => node.id === deployment.target_node_id && node.node_type === "target_cluster" && node.status === "online");
}

async function applyKubernetesVersion(deployment: ClusterDeployment): Promise<void> {
  if (!deployment.target_node_id) {
    versionApplyMessages.value[deployment.id] = "A Target Agent must be assigned before requesting a version change.";
    return;
  }
  const targetAgent = nodes.value.find((node) => node.id === deployment.target_node_id);
  if (!targetAgent || targetAgent.node_type !== "target_cluster" || targetAgent.status !== "online") {
    versionApplyMessages.value[deployment.id] = "The Target Agent must be online before requesting a version change.";
    return;
  }
  const targetVersion = selectedKubernetesVersion(deployment);
  versionApplyBusy.value = deployment.id;
  versionApplyMessages.value[deployment.id] = "";
  try {
    const command = await createAgentCommand(targetAgent.id, "cluster.kubernetes.version.upgrade", {
      cluster_name: deployment.cluster_name,
      current_version: deployment.kubernetes_version,
      target_version: targetVersion,
      execution_mode: upgradeMode(deployment),
    });
    versionApplyMessages.value[deployment.id] =
      upgradeMode(deployment) === "execute"
        ? "Version " + targetVersion + " execution request created (" + command.status + "); approval is required before the cluster is touched."
        : "Version " + targetVersion + " simulation request created (" + command.status + "); independent approval is required.";
    await refreshData();
  } catch (cause) {
    versionApplyMessages.value[deployment.id] = cause instanceof Error ? cause.message : "Unable to request Kubernetes version change.";
  } finally {
    versionApplyBusy.value = null;
  }
}

function scaleMode(deployment: ClusterDeployment): "simulation" | "execute" {
  return selectedScaleModes.value[deployment.id] ?? "simulation";
}

function setScaleMode(deploymentId: string, mode: "simulation" | "execute"): void {
  selectedScaleModes.value[deploymentId] = mode;
}

function desiredWorkerCount(deployment: ClusterDeployment): number | null {
  const raw = scaleCounts.value[deployment.id];
  if (!raw) return null;
  const value = Number(raw);
  return Number.isInteger(value) && value >= 1 && value <= 2500 ? value : null;
}

async function applyWorkerScale(deployment: ClusterDeployment): Promise<void> {
  if (!deployment.target_node_id) {
    scaleMessages.value[deployment.id] = "A Target Agent must be assigned before scaling workers.";
    return;
  }
  const targetAgent = nodes.value.find((node) => node.id === deployment.target_node_id);
  if (!targetAgent || targetAgent.node_type !== "target_cluster" || targetAgent.status !== "online") {
    scaleMessages.value[deployment.id] = "The Target Agent must be online before scaling workers.";
    return;
  }
  const desired = desiredWorkerCount(deployment);
  if (!desired) {
    scaleMessages.value[deployment.id] = "Desired workers must be an integer from 1 to 2500.";
    return;
  }
  scaleBusy.value = deployment.id;
  scaleMessages.value[deployment.id] = "";
  try {
    const command = await createAgentCommand(targetAgent.id, "cluster.scale", {
      target_cluster_name: deployment.cluster_name,
      machine_deployment: (scaleMachineDeployments.value[deployment.id] ?? "").trim() || null,
      target_namespace: "default",
      desired_workers: desired,
      execution_mode: scaleMode(deployment),
      reason: "Day-2 worker scale from the fleet console",
    });
    scaleMessages.value[deployment.id] =
      scaleMode(deployment) === "execute"
        ? "Scale to " + desired + " workers requested (" + command.status + "); approval is required and scale-down drains selected workers before replicas shrink."
        : "Scale plan for " + desired + " workers created (" + command.status + "); approval is required and no replicas change in simulation.";
    await refreshData();
  } catch (cause) {
    scaleMessages.value[deployment.id] = cause instanceof Error ? cause.message : "Unable to request worker scaling.";
  } finally {
    scaleBusy.value = null;
  }
}

async function requestWorkerRepair(deployment: ClusterDeployment): Promise<void> {
  if (!deployment.target_node_id) {
    repairMessages.value[deployment.id] = "A Target Agent must be assigned before repairing workers.";
    return;
  }
  const targetAgent = nodes.value.find((node) => node.id === deployment.target_node_id);
  if (!targetAgent || targetAgent.node_type !== "target_cluster" || targetAgent.status !== "online") {
    repairMessages.value[deployment.id] = "The Target Agent must be online before repairing workers.";
    return;
  }
  repairBusy.value = deployment.id;
  repairMessages.value[deployment.id] = "";
  try {
    const command = await createAgentCommand(targetAgent.id, "cluster.worker.repair", {
      target_cluster_name: deployment.cluster_name,
      machine_deployment: (scaleMachineDeployments.value[deployment.id] ?? "").trim() || null,
      target_namespace: "default",
      execution_mode: scaleMode(deployment),
      reason: "Day-2 repair from the fleet console",
    });
    repairMessages.value[deployment.id] =
      scaleMode(deployment) === "execute"
        ? "Repair request created (" + command.status + "); approval is required before one unhealthy Machine is deleted."
        : "Repair plan created (" + command.status + "); approval is required and nothing is deleted in simulation.";
    await refreshData();
  } catch (cause) {
    repairMessages.value[deployment.id] = cause instanceof Error ? cause.message : "Unable to request worker repair.";
  } finally {
    repairBusy.value = null;
  }
}

function openNetworkUpgrade(deployment: ClusterDeployment): void {
  networkUpgradeDeployment.value = deployment;
  networkPlugin.value = "calico";
  networkVersion.value = "";
  networkDocuments.value = "";
  networkRevision.value = "";
  networkRevisions.value = [];
  networkRevisionMessage.value = "";
  networkUpgradeMode.value = "simulation";
  networkUpgradeMessage.value = "";
  networkUpgradeVisible.value = true;
}

async function loadNetworkRevisions(): Promise<void> {
  const deployment = networkUpgradeDeployment.value;
  if (!deployment || !deployment.target_node_id) {
    networkRevisionMessage.value = "A Target Agent must be assigned first.";
    return;
  }
  const targetAgent = nodes.value.find((node) => node.id === deployment.target_node_id);
  if (!targetAgent || targetAgent.node_type !== "target_cluster" || targetAgent.status !== "online") {
    networkRevisionMessage.value = "The Target Agent must be online.";
    return;
  }
  networkRevisionBusy.value = true;
  networkRevisionMessage.value = "";
  try {
    const submitted = await createAgentCommand(targetAgent.id, "target.network.revisions", {
      target_cluster_name: deployment.cluster_name,
      target_namespace: "default",
      plugin: networkPlugin.value,
    });
    const deadline = Date.now() + 30000;
    while (Date.now() < deadline) {
      await new Promise((resolve) => setTimeout(resolve, 1500));
      if (!selectedTenantId.value || !selectedProjectId.value) break;
      const page = await getProjectAgentCommands(selectedTenantId.value, selectedProjectId.value, {
        nodeId: targetAgent.id,
        commandType: "target.network.revisions",
        limit: 10,
      });
      const command = page.results.find((entry) => entry.id === submitted.id);
      if (command?.status === "failed") {
        networkRevisionMessage.value = "The Target Agent could not read the revision history.";
        return;
      }
      const result = command?.result as
        | {
            revisions?: Array<{
              revision: string;
              config_map: string;
              previous_version: string | null;
              target_version: string | null;
              object_count: number;
            }>;
            latest_revision?: string | null;
          }
        | null
        | undefined;
      if (result?.revisions) {
        networkRevisions.value = result.revisions;
        networkRevision.value = result.latest_revision ?? result.revisions[0]?.revision ?? "";
        networkRevisionMessage.value = result.revisions.length
          ? "Captured revisions loaded. Select an older id to roll back further."
          : "No captured revision exists yet for this plugin.";
        return;
      }
    }
    networkRevisionMessage.value = "The revision lookup is still running; reload status in a moment.";
  } catch (cause) {
    networkRevisionMessage.value = cause instanceof Error ? cause.message : "Unable to read revision history.";
  } finally {
    networkRevisionBusy.value = false;
  }
}

async function submitNetworkUpgrade(rollback: boolean): Promise<void> {
  const deployment = networkUpgradeDeployment.value;
  if (!deployment || !deployment.target_node_id) {
    networkUpgradeMessage.value = "A Target Agent must be assigned first.";
    return;
  }
  const targetAgent = nodes.value.find((node) => node.id === deployment.target_node_id);
  if (!targetAgent || targetAgent.node_type !== "target_cluster" || targetAgent.status !== "online") {
    networkUpgradeMessage.value = "The Target Agent must be online.";
    return;
  }
  if (!rollback && (!networkVersion.value.trim() || !networkDocuments.value.trim())) {
    networkUpgradeMessage.value = "A target version and at least one YAML document are required.";
    return;
  }
  networkUpgradeBusy.value = true;
  networkUpgradeMessage.value = "";
  try {
    const base = {
      target_cluster_name: deployment.cluster_name,
      target_namespace: "default",
      plugin: networkPlugin.value,
      execution_mode: networkUpgradeMode.value,
      reason: rollback ? "Network plugin rollback from the fleet console" : "Network plugin upgrade from the fleet console",
    };
    const payload = rollback
      ? { ...base, revision: (networkRevision.value ?? "").trim() || null }
      : { ...base, target_version: networkVersion.value.trim(), documents: networkDocuments.value };
    const command = await createAgentCommand(
      targetAgent.id,
      rollback ? "target.network.rollback" : "target.network.upgrade",
      payload,
    );
    networkUpgradeMessage.value =
      (rollback ? "Rollback" : "Upgrade") +
      " request created (" + command.status + "); approval is required before any object changes.";
    await refreshData();
  } catch (cause) {
    networkUpgradeMessage.value = cause instanceof Error ? cause.message : "Unable to request the network plugin change.";
  } finally {
    networkUpgradeBusy.value = false;
  }
}

function identityStatusType(status: string): "success" | "warning" | "danger" | "info" {
  if (status === "verified") return "success";
  if (status === "conflict") return "danger";
  if (status === "candidate") return "warning";
  return "info";
}

function identityStatusLabel(status: string): string {
  if (status === "verified") return "Verified";
  if (status === "conflict") return "Conflict";
  if (status === "candidate") return "Candidate";
  return "Unverified";
}

function formatTime(value: string | null): string {
  return value ? new Date(value).toLocaleString() : "—";
}

function nodeLabel(nodeId: string): string {
  return nodes.value.find((node) => node.id === nodeId)?.name ?? nodeId.slice(0, 8);
}

function commandDetail(command: AgentCommand): string {
  if (command.error) return JSON.stringify(command.error);
  if (command.result) return JSON.stringify(command.result);
  return JSON.stringify(command.payload);
}

function kubernetesUpgradeSteps(command: AgentCommand): Array<Record<string, unknown>> {
  const steps = command.result?.upgrade_steps;
  return Array.isArray(steps)
    ? steps.filter((step): step is Record<string, unknown> =>
        Boolean(step) && typeof step === "object" && !Array.isArray(step),
      )
    : [];
}

function rollbackSteps(command: AgentCommand): Array<Record<string, unknown>> {
  const steps = command.result?.steps;
  return Array.isArray(steps)
    ? steps.filter((step): step is Record<string, unknown> =>
        Boolean(step) && typeof step === "object" && !Array.isArray(step),
      )
    : [];
}

function rollbackPreflight(command: AgentCommand) {
  const preflight = command.result?.preflight;
  if (!preflight || typeof preflight !== "object" || Array.isArray(preflight)) return null;
  const checks = (preflight as Record<string, unknown>).checks;
  return Array.isArray(checks)
    ? (checks as Array<Record<string, unknown>>).filter(
        (check) => Boolean(check) && typeof check === "object" && typeof check.name === "string",
      )
    : null;
}

function rollbackBlocked(command: AgentCommand): boolean {
  const preflight = command.result?.preflight;
  return Boolean(preflight) && typeof preflight === "object" && (preflight as Record<string, unknown>).blocked === true;
}

function upgradeStepDetail(step: Record<string, unknown>): string {
  const exitCode = step.exit_code;
  const detail = typeof step.detail === "string" ? step.detail.trim() : "";
  const commands = Array.isArray(step.commands) ? step.commands.filter((item) => typeof item === "string") : [];
  const parts: string[] = [];
  if (typeof exitCode === "number" && exitCode !== 0) parts.push("exit " + exitCode);
  if (commands.length) parts.push(commands.join(" → "));
  if (detail) parts.push(detail.length > 240 ? detail.slice(0, 240) + "…" : detail);
  return parts.join(" · ");
}

function upgradeCommandMode(command: AgentCommand): "simulation" | "execute" {
  return command.payload.execution_mode === "execute" ? "execute" : "simulation";
}

function upgradePreflight(command: AgentCommand) {
  return getKubernetesUpgradePreflight(command.result);
}

function upgradePreflightFailedCount(command: AgentCommand): number {
  const preflight = upgradePreflight(command);
  return preflight ? preflight.checks.filter((check) => !check.ok).length : 0;
}

function recoveryCommands(nodeId: string): AgentCommand[] {
  return recentCommands.value.filter(
    (command) =>
      command.command_type === "cluster.kubernetes.recovery.report" && command.node_id === nodeId,
  );
}

function latestRecoveryCommand(nodeId: string): AgentCommand | null {
  return recoveryCommands(nodeId)[0] ?? null;
}

function recoveryReport(nodeId: string) {
  return getKubernetesRecoveryReport(latestRecoveryCommand(nodeId)?.result ?? null);
}

function recoveryTargetVersion(deployment: ClusterDeployment): string {
  const lastUpgrade = kubernetesUpgradeCommands.value.find(
    (command) => command.node_id === deployment.target_node_id,
  );
  const target = lastUpgrade?.payload.target_version;
  return typeof target === "string" && target ? target : deployment.kubernetes_version;
}

async function requestRecoveryReport(deployment: ClusterDeployment): Promise<void> {
  if (!deployment.target_node_id) {
    recoveryMessages.value[deployment.id] = "A Target Agent must be assigned first.";
    return;
  }
  const targetAgent = nodes.value.find((node) => node.id === deployment.target_node_id);
  if (!targetAgent || targetAgent.node_type !== "target_cluster" || targetAgent.status !== "online") {
    recoveryMessages.value[deployment.id] = "The Target Agent must be online to report recovery state.";
    return;
  }
  recoveryBusy.value = deployment.id;
  recoveryMessages.value[deployment.id] = "";
  try {
    await createAgentCommand(targetAgent.id, "cluster.kubernetes.recovery.report", {
      target_version: recoveryTargetVersion(deployment),
    });
    await refreshData();
    recoveryMessages.value[deployment.id] =
      "Read-only recovery report queued; nothing on the cluster is touched.";
  } catch (cause) {
    recoveryMessages.value[deployment.id] =
      cause instanceof Error ? cause.message : "Unable to request a recovery report.";
  } finally {
    recoveryBusy.value = null;
  }
}

function useRestorePoint(deployment: ClusterDeployment): void {
  const point = backupStates.value[deployment.id]?.restore_point;
  if (!point) {
    return;
  }
  rollbackSnapshots.value[deployment.id] = point.path;
  rollbackMessages.value[deployment.id] =
    point.listed
      ? "Restore point " + point.name + " filled in; review it before approving."
      : "Restore point " + point.name + " filled in from the upgrade report; the next backup run will list it.";
}

function restorePointNote(point: EtcdRestorePoint): string {
  if (point.reason === "not_in_recent_listing") {
    return "reported by an upgrade, not confirmed in the recent listing";
  }
  if (point.reason === "no_recent_listing") {
    return "reported by an upgrade; no recent directory listing to confirm it";
  }
  return "reported by an upgrade, not seen by a directory listing";
}

async function requestRollback(deployment: ClusterDeployment): Promise<void> {
  const snapshot = (rollbackSnapshots.value[deployment.id] ?? "").trim();
  if (!deployment.target_node_id) {
    rollbackMessages.value[deployment.id] = "A Target Agent must be assigned first.";
    return;
  }
  if (!snapshot.startsWith("/") || !snapshot.endsWith(".db")) {
    rollbackMessages.value[deployment.id] = "Enter the absolute .db snapshot path written before the upgrade.";
    return;
  }
  const targetAgent = nodes.value.find((node) => node.id === deployment.target_node_id);
  if (!targetAgent || targetAgent.node_type !== "target_cluster" || targetAgent.status !== "online") {
    rollbackMessages.value[deployment.id] = "The Target Agent must be online to restore a snapshot.";
    return;
  }
  rollbackBusy.value = deployment.id;
  rollbackMessages.value[deployment.id] = "";
  try {
    const command = await createAgentCommand(targetAgent.id, "cluster.kubernetes.version.rollback", {
      cluster_name: deployment.cluster_name,
      snapshot_path: snapshot,
      execution_mode: "execute",
      confirm_cluster_name: deployment.cluster_name,
    });
    rollbackMessages.value[deployment.id] =
      "Rollback request " + command.status + "; approval is required. It stops the kubelet, restores the snapshot and keeps the old etcd data on disk.";
    await refreshData();
  } catch (cause) {
    rollbackMessages.value[deployment.id] =
      cause instanceof Error ? cause.message : "Unable to request a rollback.";
  } finally {
    rollbackBusy.value = null;
  }
}

function upgradeEtcdHealth(command: AgentCommand) {
  return getKubernetesUpgradeEtcdHealth(command.result);
}

function upgradeStepStatus(step: Record<string, unknown>): string {
  const status = step.status;
  return typeof status === "string" ? status.replaceAll("_", " ") : "not reported";
}

watch(selectedTenantId, (tenantId) => void loadProjects(tenantId));
watch(selectedProjectId, () => void loadPoolDefinitions());
watch(selectedProjectId, () => void refreshData());
watch(selectedSriovDeploymentId, (deploymentId) => loadSriovConfig(deploymentId));

onMounted(async () => {
  void loadLabWorkflow();
  await loadTenants();
  refreshTimer = window.setInterval(() => void refreshData(), 15000);
});
onUnmounted(() => {
  if (refreshTimer !== undefined) window.clearInterval(refreshTimer);
});
</script>

<template>
  <section class="metal3-fleet">
    <header class="fleet-heading">
      <div>
        <p class="eyebrow">BARE-METAL CONTROL PLANE</p>
        <h2>Metal3 Fleet</h2>
        <p>EPH bootstrap agents, Target Cluster agents, deployment workflows and persisted command traces.</p>
      </div>
      <div class="fleet-scope">
        <el-select v-model="selectedTenantId" placeholder="Tenant" size="small" style="width: 180px">
          <el-option v-for="tenant in tenants" :key="tenant.id" :label="tenant.name" :value="tenant.id" />
        </el-select>
        <el-select v-model="selectedProjectId" placeholder="Project" size="small" style="width: 180px">
          <el-option v-for="project in projects" :key="project.id" :label="project.name" :value="project.id" />
        </el-select>
        <el-button plain size="small" :loading="refreshing || loading" @click="refreshData">Refresh</el-button>
        <el-button
          type="primary"
          size="small"
          :disabled="!selectedTenantId || !selectedProjectId"
          @click="deployWizardOpen = true"
        >{{ t("Deploy cluster") }}</el-button>
      </div>
    </header>

    <ClusterDeployWizard
      v-model:visible="deployWizardOpen"
      :tenant-id="selectedTenantId"
      :project-id="selectedProjectId"
      @created="refreshData"
    />

    <el-alert v-if="error" :title="error" type="error" show-icon :closable="true" @close="error = ''" />

    <nav class="fleet-tabs">
      <button
        v-for="tab in tabs"
        :key="tab.id"
        :class="{ active: activeTab === tab.id }"
        @click="activeTab = tab.id"
      >{{ tab.label }}</button>
      <span class="fleet-live"><i></i> POLL 15s</span>
    </nav>

    <template v-if="activeTab === 'dashboard'">
      <div class="fleet-metrics">
        <article><span>Online Agents</span><strong>{{ onlineNodes.length }} / {{ nodes.length }}</strong><small>Current project scope</small></article>
        <article><span>EPH Bootstrap Nodes</span><strong>{{ ephNodes.length }}</strong><small>Temporary management plane</small></article>
        <article><span>Target Cluster Agents</span><strong>{{ targetAgents.length }}</strong><small>Target-side supervisors</small></article>
        <article><span>Active Deployments</span><strong>{{ activeDeployments.length }}</strong><small>{{ failedDeployments.length }} failed</small></article>
      </div>
      <div class="fleet-two-column">
        <section class="fleet-panel">
          <div class="fleet-panel-heading"><h3>Agent topology</h3><span>{{ nodes.length }} NODES</span></div>
          <div v-for="node in nodes" :key="node.id" class="fleet-node-row">
            <div class="fleet-node-icon"><span class="fleet-node-glyph">▦</span></div>
            <div class="fleet-node-main">
              <strong>{{ node.name }}</strong>
              <small>{{ node.node_type === "eph_node" ? "EPH bootstrap" : "Target cluster" }} · {{ node.cluster_name || "cluster unassigned" }}</small>
            </div>
            <el-tag :type="statusType(node.status)" size="small">{{ node.status }}</el-tag>
          </div>
          <el-empty v-if="!loading && !inventory.length" description="No machine inventory records match this project and filter" :image-size="56" />
        <p class="fleet-footnote">Hardware identity reported by an Agent remains unverified until an independent BMC or hardware-backed attestation workflow is completed.</p>
        </section>
        <section class="fleet-panel">
          <div class="fleet-panel-heading"><h3>Deployment pipeline</h3><span>{{ deployments.length }} CLUSTERS</span></div>
          <div class="lab-workflow-tag">
            <el-tag
              :type="labWorkflow?.ready ? 'success' : 'warning'"
              size="small"
              effect="plain"
            >
              Lab acceptance ·
              {{ labWorkflow ? (labWorkflow.ready ? "workflow ready" : labWorkflow.available ? "workflow incomplete" : "workflow not deployed") : "probe unavailable" }}
            </el-tag>
            <el-link
              v-if="labWorkflow?.workflow_url"
              :href="labWorkflow.workflow_url"
              target="_blank"
              :underline="false"
            >Open workflow</el-link>
            <small v-if="labWorkflow">
              Physical result requires runner labels
              {{ labWorkflow.acceptance_job?.runs_on.join(", ") || "not declared" }}; secret presence
              is decided by the readiness job, not here.
            </small>
          </div>
          <div v-for="deployment in deployments.slice(0, 6)" :key="deployment.id" class="fleet-deployment-row">
            <div>
              <strong>{{ deployment.cluster_name }}</strong>
              <small>{{ deployment.kubernetes_version }} · {{ formatTime(deployment.updated_at) }}</small>
              <small>{{ deploymentPhaseLabel(deployment) }}</small>
              <small v-if="deployment.network_spec_status?.migration" class="readiness-blocked">
                Network spec v{{ deployment.network_spec_status.migration.version }} ·
                re-plan required (v{{ deployment.network_spec_status.migration.current_version }} available)
              </small>
            </div>
            <el-tag
              :type="deploymentDualAgent(deployment).pivot_simulated === true ? 'info' : statusType(deployment.status)"
              size="small"
            >
              {{ deploymentDualAgent(deployment).pivot_simulated === true ? 'SIMULATION' : deployment.status }}
            </el-tag>
          </div>
          <el-empty v-if="!loading && !deployments.length" description="No cluster delivery workflows yet" :image-size="56" />
        </section>
      </div>
      <p class="fleet-footnote">Last recorded activity: {{ formatTime(latestActivity) }}. Data is sourced from persisted Agent node, command and ClusterDeployment APIs; no simulated hardware telemetry is displayed.</p>
    </template>

    <template v-else-if="activeTab === 'fleet'">
      <section class="fleet-panel">
        <div class="fleet-panel-heading"><h3>Bare-metal Machine Inventory</h3><span>{{ inventoryCount }} REGISTERED</span></div>
        <div class="lab-workflow-tag">
          <el-tag
            :type="labWorkflow?.ready ? 'success' : 'warning'"
            size="small"
            effect="plain"
          >
            Metal3 lab e2e ·
            {{ labWorkflow ? (labWorkflow.ready ? "workflow ready" : labWorkflow.available ? "workflow incomplete" : "workflow not deployed") : "probe unavailable" }}
          </el-tag>
          <el-tag
            v-if="labWorkflow?.last_run"
            :type="labWorkflow.last_run.conclusion === 'success' ? 'success' : labWorkflow.last_run.conclusion === 'failure' ? 'danger' : 'warning'"
            size="small"
            effect="dark"
          >
            Last run #{{ labWorkflow.last_run.run_number }} ·
            {{ labWorkflow.last_run.conclusion || labWorkflow.last_run.status }}
          </el-tag>
          <el-link
            v-if="labWorkflow?.workflow_url"
            :href="labWorkflow.workflow_url"
            target="_blank"
            :underline="false"
          >Open workflow</el-link>
          <el-link
            v-if="labWorkflow?.last_run?.html_url"
            :href="labWorkflow.last_run.html_url"
            target="_blank"
            :underline="false"
          >Open last run</el-link>
          <small v-if="labWorkflow">
            Runner labels {{ labWorkflow.acceptance_job?.runs_on.join(", ") || "not declared" }} ·
            secrets referenced {{ labWorkflow.secrets_referenced.join(", ") || "none" }}
          </small>
          <small class="lab-workflow-note">
            {{ labWorkflow?.secret_presence === "observed"
              ? "A GitHub token is configured, so the last run above is the real lab result."
              : "Secret values are not visible to the platform; set LAB_WORKFLOW_REPOSITORY and LAB_WORKFLOW_TOKEN to show the last real run." }}
          </small>
          <small
            v-for="check in labWorkflow?.checks || []"
            :key="'lab-' + check.name"
            :class="check.ok ? 'lab-workflow-ok' : 'readiness-blocked'"
          >{{ check.ok ? "✓" : "✗" }} {{ check.name }}: {{ check.detail }}</small>
          <small v-if="labWorkflowError" class="readiness-blocked">{{ labWorkflowError }}</small>
        </div>
        <div class="fleet-inventory-controls">
          <el-input v-model="inventorySearch" clearable size="small" placeholder="Search machine, cluster or agent version" @keyup.enter="refreshData" />
          <el-select v-model="inventoryNodeType" clearable size="small" placeholder="All roles">
            <el-option label="EPH Bootstrap" value="eph_node" />
            <el-option label="Target Cluster" value="target_cluster" />
          </el-select>
          <el-select v-model="inventoryStatus" clearable size="small" placeholder="All statuses">
            <el-option label="Online" value="online" />
            <el-option label="Stale heartbeat" value="stale" />
            <el-option label="Offline" value="offline" />
            <el-option label="Revoked" value="revoked" />
          </el-select>
          <el-button size="small" type="primary" plain :loading="refreshing" @click="refreshData">Apply filters</el-button>
          <el-button size="small" plain :loading="collectBusy" @click="collectAllNetworks">
            Collect all node networks
          </el-button>
          <el-button size="small" plain :loading="pxeBootBusy" @click="runPxeBoot(false)">
            Plan PXE boot
          </el-button>
          <el-button size="small" type="warning" :loading="pxeBootBusy" @click="runPxeBoot(true)">
            Execute PXE boot
          </el-button>
          <el-button size="small" plain :loading="pxeChainBusy" @click="checkPxeChain">
            Check PXE chain
          </el-button>
          <el-button size="small" type="danger" :loading="discoveryBusy" @click="runDiscovery">
            Run discovery (PXE + inspect)
          </el-button>
          <el-button size="small" plain @click="bmhDialogVisible = true">
            Ingest BMH inspection
          </el-button>
        </div>
        <p v-if="collectMessage" class="task-note">{{ collectMessage }}</p>
        <p v-if="discoveryMessage" class="task-note">{{ discoveryMessage }}</p>
        <div v-if="discoveryResult" class="pxe-boot-results">
          <small>Discovery chain</small>
          <ul>
            <li v-for="item in discoveryResult.results" :key="'discovery-' + item.machine_id">
              {{ item.name }}: {{ item.status }}<template v-if="item.error_code"> · {{ item.error_code }}</template>
            </li>
          </ul>
        </div>
        <p v-if="pxeBootMessage" class="task-note">{{ pxeBootMessage }}</p>
        <p v-if="pxeChainMessage" class="task-note">{{ pxeChainMessage }}</p>
        <p v-if="lifecycleMessage" class="task-note">{{ lifecycleMessage }}</p>
        <div v-if="pxeBootResults" class="pxe-boot-results">
          <small>PXE boot ({{ pxeBootResults.execution ? "executed" : "planned" }})</small>
          <ul>
            <li v-for="item in pxeBootResults.results" :key="item.machine_id">
              {{ item.name }}: {{ item.status }}<template v-if="item.error_code"> · {{ item.error_code }}</template>
            </li>
          </ul>
        </div>
        <el-table :data="inventory" size="small" class="task-table">
          <el-table-column prop="name" label="Agent / Node" min-width="160" />
          <el-table-column label="Role" min-width="140">
            <template #default="scope">{{ scope.row.node_type === "eph_node" ? "EPH Bootstrap" : "Target Cluster" }}</template>
          </el-table-column>
          <el-table-column prop="cluster_name" label="Cluster" min-width="150" />
          <el-table-column label="Status" min-width="110">
            <template #default="scope"><el-tag :type="statusType(scope.row.observed_status)" size="small">{{ scope.row.observed_status }}</el-tag></template>
          </el-table-column>
          <el-table-column label="Vendor / Product" min-width="190">
            <template #default="scope">
              <span>{{ scope.row.hardware_inventory.system_identity?.sys_vendor || "—" }} / {{ scope.row.hardware_inventory.system_identity?.product_name || "—" }}</span>
            </template>
          </el-table-column>
          <el-table-column label="Hardware Identity" min-width="150">
            <template #default="scope">
              <el-tag :type="identityStatusType(scope.row.identity.identity_status)" size="small">
                {{ identityStatusLabel(scope.row.identity.identity_status) }}
              </el-tag>
              <small v-if="scope.row.identity.identity_conflicts.length" class="identity-conflict-count">
                {{ scope.row.identity.identity_conflicts.length }} conflict(s)
              </small>
            </template>
          </el-table-column>
          <el-table-column label="BMC" min-width="150">
            <template #default="scope">
              <el-tag :type="scope.row.bmc_configured ? 'success' : 'warning'" size="small">
                {{ scope.row.bmc_configured ? (scope.row.bmc_host || "configured") : "not configured" }}
              </el-tag>
            </template>
          </el-table-column>
          <el-table-column label="Lifecycle" min-width="130">
            <template #default="scope">
              <el-tag size="small" type="info">{{ scope.row.lifecycle_state || "n/a" }}</el-tag>
            </template>
          </el-table-column>
          <el-table-column prop="bmh_name" label="BMH" min-width="120">
            <template #default="scope">{{ scope.row.bmh_name || "—" }}</template>
          </el-table-column>
          <el-table-column prop="agent_version" label="Agent Version" min-width="130" />
          <el-table-column label="Inventory Observed" min-width="170">
            <template #default="scope">{{ formatTime(scope.row.observed_at) }}</template>
          </el-table-column>
          <el-table-column label="Last Heartbeat" min-width="170">
            <template #default="scope">{{ formatTime(scope.row.last_seen_at) }}</template>
          </el-table-column>
          <el-table-column prop="last_seen_ip" label="Source IP" min-width="140" />
          <el-table-column label="Hardware" min-width="180">
            <template #default="scope">
              <span v-if="scope.row.hardware_inventory.cpu">CPU {{ String((scope.row.hardware_inventory.cpu as Record<string, unknown>).logical_cpus ?? "reported") }}</span>
              <span v-else>Not reported</span>
            </template>
          </el-table-column>
          <el-table-column label="Capabilities" min-width="180">
            <template #default="scope">{{ scope.row.capabilities.join(", ") || "—" }}</template>
          </el-table-column>
          <el-table-column label="Actions" min-width="150" fixed="right">
            <template #default="scope">
              <el-button
                size="small"
                plain
                :disabled="!scope.row.identity.machine_id"
                @click="openFirmwarePanel(scope.row)"
              >Firmware</el-button>
              <el-button
                size="small"
                plain
                :disabled="!scope.row.identity.machine_id"
                @click="openNetworkPanel(scope.row)"
              >Network</el-button>
              <el-button
                size="small"
                plain
                :disabled="!scope.row.machine_id"
                @click="openBmcDialog(scope.row)"
              >BMC</el-button>
              <el-dropdown
                v-if="scope.row.machine_id"
                trigger="click"
                @command="(action: string) => runPowerAction(scope.row, action)"
              >
                <el-button size="small" plain :loading="powerBusy.startsWith(scope.row.machine_id)">
                  {{ t("Power") }}
                </el-button>
                <template #dropdown>
                  <el-dropdown-menu>
                    <el-dropdown-item command="state" @click="loadPowerState(scope.row)">
                      {{ t("Read state") }}
                    </el-dropdown-item>
                    <el-dropdown-item command="on">{{ t("Power on") }}</el-dropdown-item>
                    <el-dropdown-item command="shutdown">{{ t("Graceful shutdown") }}</el-dropdown-item>
                    <el-dropdown-item command="off">{{ t("Force off") }}</el-dropdown-item>
                    <el-dropdown-item command="reset">{{ t("Force restart") }}</el-dropdown-item>
                    <el-dropdown-item command="cycle">{{ t("Power cycle") }}</el-dropdown-item>
                  </el-dropdown-menu>
                </template>
              </el-dropdown>
              <span v-if="powerStates[scope.row.machine_id]" class="muted">
                {{ powerStates[scope.row.machine_id] }}
              </span>
              <el-dropdown
                v-if="scope.row.lifecycle_targets.length"
                trigger="click"
                @command="(target: string) => moveMachineLifecycle(scope.row, target)"
              >
                <el-button size="small" plain :loading="lifecycleBusy === scope.row.machine_id">
                  Lifecycle
                </el-button>
                <template #dropdown>
                  <el-dropdown-menu>
                    <el-dropdown-item
                      v-for="target in scope.row.lifecycle_targets"
                      :key="target"
                      :command="target"
                    >Move to {{ target }}</el-dropdown-item>
                  </el-dropdown-menu>
                </template>
              </el-dropdown>
            </template>
          </el-table-column>
        </el-table>

        <el-dialog v-model="networkDialogVisible" title="Host Network Verification" width="820px">
          <div v-if="networkMachine" class="firmware-panel">
            <div class="fleet-panel-heading">
              <h3>{{ networkMachine.name }} · Declared vs observed</h3>
              <div>
                <el-button size="small" @click="requestNetworkObservation">Read OS network</el-button>
                <el-button size="small" :loading="networkLoading" @click="loadNetworkVerification">Re-check</el-button>
              </div>
            </div>
            <div class="fleet-version-control" style="margin-bottom: 12px">
              <el-select v-model="networkHostRole" size="small" style="width: 170px" @change="loadNetworkVerification">
                <el-option label="Control plane" value="control_plane" />
                <el-option label="Worker" value="worker" />
                <el-option label="Storage" value="storage" />
              </el-select>
              <el-tag v-if="networkVerification" :type="networkFindingType(networkVerification.status)" size="small">
                {{ networkVerification.status }}
              </el-tag>
            </div>
            <el-alert
              v-if="networkObserveMessage"
              :title="networkObserveMessage"
              type="success"
              show-icon
              :closable="false"
            />
            <el-alert
              v-if="networkError"
              :title="networkError"
              type="warning"
              show-icon
              :closable="false"
            />
            <template v-if="networkVerification">
              <p class="fleet-footnote">
                Checked: {{ networkVerification.checked_networks.join(", ") || "none" }} ·
                OS interfaces: {{ networkVerification.observed_interfaces.join(", ") || "none" }}
              </p>
              <el-table :data="networkVerification.observed_nics" size="small" class="task-table">
                <el-table-column prop="name" label="OS interface" min-width="130" />
                <el-table-column prop="mtu" label="MTU" min-width="70" />
                <el-table-column prop="pci_address" label="PCI address" min-width="140" />
                <el-table-column prop="driver" label="Driver" min-width="100" />
                <el-table-column label="VLANs" min-width="100">
                  <template #default="scope">{{ (scope.row.vlans || []).join(", ") || "—" }}</template>
                </el-table-column>
                <el-table-column label="SR-IOV VFs" min-width="110">
                  <template #default="scope">
                    <span v-if="scope.row.sriov_numvfs !== undefined">
                      {{ scope.row.sriov_numvfs }} / {{ scope.row.sriov_totalvfs ?? "?" }}
                    </span>
                    <span v-else>—</span>
                  </template>
                </el-table-column>
              </el-table>
              <el-table :data="networkVerification.findings" size="small" class="task-table">
                <el-table-column prop="code" label="Finding" min-width="220" />
                <el-table-column label="Status" min-width="90">
                  <template #default="scope">
                    <el-tag :type="networkFindingType(scope.row.status)" size="small">{{ scope.row.status }}</el-tag>
                  </template>
                </el-table-column>
                <el-table-column prop="network" label="Network" min-width="110" />
                <el-table-column prop="interface" label="Interface" min-width="110" />
                <el-table-column label="Expected" min-width="150">
                  <template #default="scope">{{ scope.row.expected ?? "—" }}</template>
                </el-table-column>
                <el-table-column label="Observed" min-width="150">
                  <template #default="scope">{{ scope.row.observed ?? "—" }}</template>
                </el-table-column>
              </el-table>
              <p v-if="!networkVerification.findings.length" class="fleet-footnote">No findings.</p>
            </template>
          </div>
        </el-dialog>
      </section>
    </template>

    <template v-else-if="activeTab === 'bmc'">
      <section class="fleet-panel">
        <div class="fleet-panel-heading">
          <h3>BMC Management</h3>
          <span>{{ bmcMachines.length }} MACHINES · {{ bmcConfigured }} CONFIGURED</span>
        </div>
        <p class="fleet-footnote">
          Redfish endpoints are stored as HTTPS origins with vault references, never raw passwords.
          Power and firmware actions are dispatched to the BMC through the bound Agent; nothing is
          simulated when no Agent or credential is available.
        </p>
        <div class="bmc-summary">
          <article><span>Bare-metal machines</span><strong>{{ bmcMachines.length }}</strong><small>with a persisted hardware record</small></article>
          <article><span>BMC configured</span><strong>{{ bmcConfigured }}</strong><small>endpoint and credential reference present</small></article>
          <article><span>Needs configuration</span><strong>{{ bmcMachines.length - bmcConfigured }}</strong><small>missing endpoint or vault reference</small></article>
          <article><span>TLS verify disabled</span><strong>{{ bmcTlsDisabled }}</strong><small>insecure BMC transport</small></article>
          <article><span>System trust only</span><strong>{{ bmcWithoutTrust }}</strong><small>no custom CA bundle reference</small></article>
        </div>
        <div class="fleet-inventory-controls">
          <el-button size="small" type="primary" plain @click="activeTab = 'fleet'">Open fleet inventory</el-button>
          <el-button size="small" plain @click="bmhDialogVisible = true">Ingest BMH inspection</el-button>
          <el-button size="small" plain :loading="refreshing" @click="refreshData">Refresh BMC inventory</el-button>
        </div>
        <el-table v-if="bmcMachines.length" :data="bmcMachines" size="small" class="task-table">
          <el-table-column prop="name" label="Machine / Agent" min-width="170" />
          <el-table-column label="Role" min-width="130">
            <template #default="scope">{{ scope.row.node_type === "eph_node" ? "EPH Bootstrap" : "Target Cluster" }}</template>
          </el-table-column>
          <el-table-column label="BMC endpoint" min-width="210">
            <template #default="scope">
              <code v-if="scope.row.bmc_host" class="bmc-endpoint">{{ scope.row.bmc_host }}</code>
              <span v-else class="readiness-blocked">not configured</span>
            </template>
          </el-table-column>
          <el-table-column label="Credential reference" min-width="190">
            <template #default="scope">{{ scope.row.bmc_credential_ref || "—" }}</template>
          </el-table-column>
          <el-table-column label="Trust / TLS" min-width="170">
            <template #default="scope">
              <div class="bmc-trust">
                <el-tag :type="scope.row.bmc_tls_verify ? 'success' : 'danger'" size="small">
                  {{ scope.row.bmc_tls_verify ? "TLS verify" : "TLS skipped" }}
                </el-tag>
                <small>{{ scope.row.bmc_trust_bundle_ref || "system trust" }}</small>
              </div>
            </template>
          </el-table-column>
          <el-table-column label="Identity" min-width="120">
            <template #default="scope">
              <el-tag :type="identityStatusType(scope.row.identity.identity_status)" size="small">
                {{ identityStatusLabel(scope.row.identity.identity_status) }}
              </el-tag>
            </template>
          </el-table-column>
          <el-table-column label="Power state" min-width="120">
            <template #default="scope">
              <span v-if="scope.row.machine_id && powerStates[scope.row.machine_id]">{{ powerStates[scope.row.machine_id] }}</span>
              <span v-else class="muted">not read</span>
            </template>
          </el-table-column>
          <el-table-column label="Actions" min-width="260" fixed="right">
            <template #default="scope">
              <el-button size="small" plain :disabled="!scope.row.machine_id" @click="openBmcDialog(scope.row)">
                {{ scope.row.bmc_configured ? "Edit BMC" : "Register BMC" }}
              </el-button>
              <el-button size="small" plain :disabled="!scope.row.machine_id" @click="loadPowerState(scope.row)">Read state</el-button>
              <el-dropdown
                v-if="scope.row.machine_id && scope.row.bmc_configured"
                trigger="click"
                @command="(action: string) => runPowerAction(scope.row, action)"
              >
                <el-button size="small" plain :loading="powerBusy.startsWith(scope.row.machine_id)">
                  {{ t("Power") }}
                </el-button>
                <template #dropdown>
                  <el-dropdown-menu>
                    <el-dropdown-item command="on">{{ t("Power on") }}</el-dropdown-item>
                    <el-dropdown-item command="shutdown">{{ t("Graceful shutdown") }}</el-dropdown-item>
                    <el-dropdown-item command="off">{{ t("Force off") }}</el-dropdown-item>
                    <el-dropdown-item command="reset">{{ t("Force restart") }}</el-dropdown-item>
                    <el-dropdown-item command="cycle">{{ t("Power cycle") }}</el-dropdown-item>
                  </el-dropdown-menu>
                </template>
              </el-dropdown>
              <el-button size="small" plain :disabled="!scope.row.machine_id || !scope.row.bmc_configured" @click="openFirmwarePanel(scope.row)">Firmware</el-button>
            </template>
          </el-table-column>
        </el-table>
        <el-empty v-else description="No bare-metal machine has a persisted hardware record yet">
          <el-button size="small" type="primary" @click="bmhDialogVisible = true">Ingest BMH inspection</el-button>
          <el-button size="small" @click="activeTab = 'fleet'">Run discovery from fleet</el-button>
        </el-empty>
      </section>
    </template>

    <template v-else-if="activeTab === 'eph'">
      <section class="fleet-panel">
        <div class="fleet-panel-heading"><h3>EPH Temporary Bootstrap Nodes</h3><span>{{ ephNodes.length }} NODES</span></div>
        <div v-for="node in ephNodes" :key="node.id" class="eph-node-card">
          <div class="eph-node-header">
            <div><p class="eyebrow">TEMPORARY MANAGEMENT PLANE</p><h3>{{ node.name }}</h3></div>
            <el-tag :type="statusType(node.status)" size="small">{{ node.status }}</el-tag>
          </div>
          <div class="eph-node-grid">
            <div><span>Cluster binding</span><strong>{{ node.cluster_name || "Not assigned" }}</strong></div>
            <div><span>Agent version</span><strong>{{ node.agent_version }}</strong></div>
            <div><span>Last heartbeat</span><strong>{{ formatTime(node.last_seen_at) }}</strong></div>
            <div><span>Last source IP</span><strong>{{ node.last_seen_ip || "—" }}</strong></div>
          </div>
          <div class="fleet-capabilities"><span v-for="capability in node.capabilities" :key="capability">{{ capability }}</span></div>
          <p class="fleet-footnote">EPH lifecycle: RAM-booted single-node Kubernetes, EPH Agent takeover, CAPI management pivot, then hardware reclaim as a Target Worker. The steps are shown as architecture requirements; this page reports only the Agent state currently confirmed by the backend.</p>
        </div>
        <el-empty v-if="!loading && !ephNodes.length" description="No EPH bootstrap Agent enrolled" :image-size="56" />
      </section>
    </template>

    <template v-else-if="activeTab === 'clusters'">
      <section class="fleet-panel">
        <div class="fleet-panel-heading"><h3>Target Cluster Delivery</h3><span>{{ deployments.length }} WORKFLOWS</span></div>
        <el-table :data="deployments" size="small" class="task-table">
          <el-table-column prop="cluster_name" label="Cluster" min-width="150" />
          <el-table-column label="etcd Backups" min-width="240">
            <template #default="scope">
              <el-button
                size="small"
                text
                :loading="backupBusy === scope.row.id"
                @click="loadEtcdBackup(scope.row)"
              >Backups</el-button>
              <el-button
                size="small"
                text
                @click="openBackupHistory(scope.row)"
              >History</el-button>
              <el-button
                size="small"
                text
                :loading="backupBusy === scope.row.id"
                @click="checkEtcdBackupNow(scope.row)"
              >Check now</el-button>
              <el-button
                size="small"
                text
                @click="openBackupPolicy(scope.row)"
              >Policy</el-button>
              <el-button
                size="small"
                text
                :loading="backupBusy === scope.row.id"
                @click="runEtcdBackupNow(scope.row)"
              >Back up now</el-button>
              <small
                v-if="backupStates[scope.row.id] && backupStates[scope.row.id].enabled === false"
                class="fleet-version-current"
              >etcd backups are switched off for this cluster by policy</small>
              <template v-if="backupStates[scope.row.id] && backupStates[scope.row.id].enabled !== false">
                <el-tag
                  :type="backupStates[scope.row.id].ok ? 'success' : (backupStates[scope.row.id].stale ? 'warning' : 'danger')"
                  size="small"
                  effect="plain"
                >{{ backupStates[scope.row.id].ok ? "fresh" : (backupStates[scope.row.id].stale ? "stale" : "backup failing") }}</el-tag>
                <small class="fleet-version-current">
                  {{ backupStates[scope.row.id].newest?.name || "no snapshot yet" }}
                  · {{ backupAgeLabel(backupStates[scope.row.id]) }}
                </small>
                <small
                  v-if="backupStates[scope.row.id].pre_upgrade_count"
                  class="fleet-version-current"
                >pre-upgrade snapshots: {{ backupStates[scope.row.id].pre_upgrade_count }}</small>
                <small
                  v-if="backupStates[scope.row.id].scheduler_last_run"
                  class="fleet-version-current"
                >scheduler last ran {{ backupAgeHoursLabel(backupStates[scope.row.id].scheduler_age_hours ?? null) }}</small>
                <small
                  v-else
                  class="readiness-blocked"
                >scheduler has never reported; backups are only as fresh as the last manual run</small>
                <small
                  v-if="backupStates[scope.row.id].reported_by"
                  class="fleet-version-current"
                >last report: {{ backupStates[scope.row.id].reported_by }}
                  · {{ formatTime(backupStates[scope.row.id].reported_at || null) }}</small>
                <small
                  v-if="backupStates[scope.row.id].restore_point"
                  class="fleet-version-current"
                >restore point: {{ backupStates[scope.row.id].restore_point?.name }}
                  · {{ backupStates[scope.row.id].restore_point?.kind }}
                  <span
                    v-if="backupStates[scope.row.id].restore_point?.listed === false"
                    class="readiness-blocked"
                    >· {{ restorePointNote(backupStates[scope.row.id].restore_point!) }}</span
                  >
                  <el-button
                    size="small"
                    text
                    @click="useRestorePoint(scope.row)"
                  >Use for rollback</el-button>
                </small>
                <small
                  v-for="finding in backupStates[scope.row.id].findings.filter((item) => !item.ok)"
                  :key="scope.row.id + finding.code"
                  class="readiness-blocked"
                >{{ finding.code }}: {{ finding.detail }}</small>
              </template>
              <small v-if="backupMessages[scope.row.id]" class="readiness-blocked">{{ backupMessages[scope.row.id] }}</small>
            </template>
          </el-table-column>
          <el-table-column label="Kubernetes Version" min-width="310">
            <template #default="scope">
              <div class="fleet-version-control">
                <el-select
                  :model-value="selectedKubernetesVersion(scope.row)"
                  size="small"
                  style="width: 112px"
                  @change="(value: string) => setSelectedKubernetesVersion(scope.row.id, value)"
                >
                  <el-option
                    v-for="version in supportedKubernetesVersions"
                    :key="version"
                    :label="version"
                    :value="version"
                    :disabled="!isNextKubernetesMinorVersion(scope.row, version)"
                  />
                </el-select>
                <el-select
                  :model-value="upgradeMode(scope.row)"
                  size="small"
                  style="width: 108px"
                  @change="(value: string) => setUpgradeMode(scope.row.id, value as 'simulation' | 'execute')"
                >
                  <el-option v-for="mode in upgradeModes" :key="mode" :label="mode" :value="mode" />
                </el-select>
                <el-button
                  size="small"
                  type="primary"
                  plain
                  :loading="versionApplyBusy === scope.row.id"
                  :disabled="!targetAgentOnline(scope.row) || !isNextKubernetesMinorVersion(scope.row, selectedKubernetesVersion(scope.row))"
                  @click="applyKubernetesVersion(scope.row)"
                >Apply</el-button>
              </div>
              <small class="fleet-version-current">Current: {{ scope.row.kubernetes_version }} · Upgrade one minor version at a time</small>
              <small v-if="versionApplyMessages[scope.row.id]" class="fleet-version-message">{{ versionApplyMessages[scope.row.id] }}</small>
              <small v-if="upgradeMode(scope.row) === 'execute'" class="readiness-blocked">
                Execute mode runs kubeadm, package upgrades and drain/uncordon on the cluster.
              </small>
              <div class="fleet-version-control">
                <el-button
                  size="small"
                  text
                  :loading="readinessBusy === scope.row.id"
                  @click="checkUpgradeReadiness(scope.row)"
                >Check upgrade readiness</el-button>
                <template v-if="upgradeReadinessOutput(scope.row)">
                  <el-tag
                    :type="upgradeReadinessOutput(scope.row)?.execute_ready ? 'success' : 'warning'"
                    size="small"
                    effect="plain"
                  >
                    {{ upgradeReadinessOutput(scope.row)?.execute_ready ? "execute ready" : "execute not ready" }}
                  </el-tag>
                  <small
                    v-if="!upgradeReadinessOutput(scope.row)?.remote_executor_configured"
                    class="readiness-blocked"
                  >workers need KUBERNETES_UPGRADE_REMOTE_USER</small>
                  <small
                    v-for="item in (upgradeReadinessOutput(scope.row)?.missing as string[] | undefined) || []"
                    :key="'missing-' + item"
                    class="readiness-blocked"
                  >missing {{ item }}</small>
                </template>
              </div>
              <div class="fleet-version-control">
                <el-button
                  size="small"
                  text
                  :loading="recoveryBusy === scope.row.id"
                  @click="requestRecoveryReport(scope.row)"
                >Recovery report</el-button>
                <template v-if="recoveryReport(scope.row.target_node_id)">
                  <el-tag
                    :type="recoveryReport(scope.row.target_node_id)?.drift ? 'warning' : 'success'"
                    size="small"
                    effect="plain"
                  >
                    {{ recoveryReport(scope.row.target_node_id)?.drift === null ? "no target set" : recoveryReport(scope.row.target_node_id)?.drift + " node(s) off target" }}
                  </el-tag>
                </template>
              </div>
              <small v-if="readinessMessages[scope.row.id]" class="fleet-version-message">{{ readinessMessages[scope.row.id] }}</small>
              <small v-if="recoveryMessages[scope.row.id]" class="fleet-version-message">{{ recoveryMessages[scope.row.id] }}</small>
              <div class="fleet-version-control">
                <el-input
                  v-model="rollbackSnapshots[scope.row.id]"
                  size="small"
                  placeholder="/var/lib/etcd/backups/snapshot-pre-*.db"
                  style="width: min(300px, 100%)"
                />
                <el-button
                  size="small"
                  type="danger"
                  plain
                  :loading="rollbackBusy === scope.row.id"
                  @click="requestRollback(scope.row)"
                >Rollback</el-button>
              </div>
              <small class="readiness-blocked">
                Rollback restores the pre-upgrade etcd snapshot. Single control-plane only; approval required.
              </small>
              <small v-if="rollbackMessages[scope.row.id]" class="fleet-version-message">{{ rollbackMessages[scope.row.id] }}</small>
            </template>
          </el-table-column>
          <el-table-column label="Worker Scale" min-width="250">
            <template #default="scope">
              <div class="fleet-version-control">
                <el-input
                  v-model="scaleCounts[scope.row.id]"
                  size="small"
                  placeholder="Desired workers"
                  style="width: 116px"
                />
                <el-select
                  :model-value="scaleMode(scope.row)"
                  size="small"
                  style="width: 108px"
                  @change="(value: string) => setScaleMode(scope.row.id, value as 'simulation' | 'execute')"
                >
                  <el-option v-for="mode in upgradeModes" :key="mode" :label="mode" :value="mode" />
                </el-select>
                <el-button
                  size="small"
                  type="primary"
                  plain
                  :loading="scaleBusy === scope.row.id"
                  :disabled="!targetAgentOnline(scope.row) || !desiredWorkerCount(scope.row)"
                  @click="applyWorkerScale(scope.row)"
                >Apply</el-button>
              </div>
              <el-input
                v-model="scaleMachineDeployments[scope.row.id]"
                size="small"
                placeholder="MachineDeployment (blank = auto-detect)"
                style="margin-top: 6px"
              />
              <small class="fleet-version-current">
                Patches spec.replicas only after approving; scale-out also requires enough available BareMetalHosts.
              </small>
              <small v-if="scaleMode(scope.row) === 'execute'" class="readiness-blocked">
                Execute waits for status.replicas, ready replicas and observedGeneration to match.
              </small>
              <small v-if="scaleMessages[scope.row.id]" class="fleet-version-message">{{ scaleMessages[scope.row.id] }}</small>
              <div class="fleet-version-control" style="margin-top: 6px">
                <el-button
                  size="small"
                  type="danger"
                  plain
                  :loading="repairBusy === scope.row.id"
                  :disabled="!targetAgentOnline(scope.row)"
                  @click="requestWorkerRepair(scope.row)"
                >Repair unhealthy worker</el-button>
              </div>
              <small class="fleet-version-current">
                CAPI deletes at most one unhealthy worker Machine per approved command; its existing BareMetalHost is reused.
              </small>
              <small v-if="repairMessages[scope.row.id]" class="fleet-version-message">{{ repairMessages[scope.row.id] }}</small>
              <div class="fleet-version-control" style="margin-top: 6px">
                <el-button
                  size="small"
                  text
                  :disabled="!targetAgentOnline(scope.row)"
                  @click="openNetworkUpgrade(scope.row)"
                >Network plugin upgrade</el-button>
              </div>
            </template>
          </el-table-column>
          <el-table-column prop="status" label="Workflow Status" min-width="130">
            <template #default="scope"><el-tag :type="statusType(scope.row.status)" size="small">{{ scope.row.status }}</el-tag></template>
          </el-table-column>
          <el-table-column label="CAPI Pivot / Ownership" min-width="260">
            <template #default="scope">
              <div class="fleet-node-main">
                <strong>{{ deploymentPhaseLabel(scope.row) }}</strong>
                <small>{{ deploymentOwnershipLabel(scope.row) }}</small>
              </div>
            </template>
          </el-table-column>
          <el-table-column label="EPH Agent" min-width="140">
            <template #default="scope">{{ nodeLabel(scope.row.eph_node_id) }}</template>
          </el-table-column>
          <el-table-column label="Target Agent" min-width="140">
            <template #default="scope">{{ scope.row.target_node_id ? nodeLabel(scope.row.target_node_id) : "Pending handoff" }}</template>
          </el-table-column>
          <el-table-column label="Updated" min-width="170">
            <template #default="scope">{{ formatTime(scope.row.updated_at) }}</template>
          </el-table-column>
          <el-table-column label="Plan Hash" min-width="130">
            <template #default="scope"><code>{{ scope.row.plan_hash.slice(0, 14) }}</code></template>
          </el-table-column>
        </el-table>
        <section class="fleet-panel sriov-config-panel">
          <div class="fleet-panel-heading">
            <h3>Worker SR-IOV PCI Resource Configuration</h3>
            <span>DEVICE PLUGIN</span>
          </div>
          <div class="fleet-inventory-controls">
            <el-select
              v-model="selectedSriovDeploymentId"
              size="small"
              placeholder="Select target cluster deployment"
              style="width: min(360px, 100%)"
            >
              <el-option
                v-for="deployment in deployments"
                :key="deployment.id"
                :label="deployment.cluster_name + ' · ' + deployment.status"
                :value="deployment.id"
              />
            </el-select>
            <el-button
              size="small"
              type="primary"
              :loading="sriovSaving"
              :disabled="!selectedSriovDeploymentId"
              @click="saveSriovConfig"
            >Save to backend</el-button>
          </div>
          <SriovDevicePluginEditor
            ref="sriovEditor"
            v-model="sriovPools"
            :pci-addresses="sriovPciAddresses"
          />
          <el-alert
            v-if="sriovSaveMessage"
            :title="sriovSaveMessage"
            :type="sriovSaveMessage.startsWith('SR-IOV pool') ? 'success' : 'error'"
            :closable="false"
            show-icon
          />
          <p class="fleet-footnote">
            PCI addresses discovered in Agent hardware inventory are offered as selectable values. You can also enter a BDF manually.
            The backend validates the pool, ConfigMap identity, vendor, driver, RDMA flag and PCI ownership before saving.
          </p>
        </section>
        <p class="fleet-footnote">Supported selections: v1.33, v1.34, v1.35 and v1.36. Applying a selection creates an approval-gated Target Agent command. Simulation only renders the plan; Execute runs kubeadm, package upgrades and drain/uncordon after approval.</p>
      </section>
    </template>

    <template v-else-if="activeTab === 'offline'">
      <section class="fleet-panel">
        <div class="fleet-panel-head">
          <div>
            <h3>{{ t("Offline deployment bundle") }}</h3>
            <p class="fleet-hint">
              {{ t("Files and image references are read from the bundle actually present on this host.") }}
            </p>
          </div>
          <el-button size="small" :loading="offlineBusy" @click="loadOfflineBundle">
            {{ t("Reload bundle") }}
          </el-button>
        </div>
        <el-alert v-if="offlineError" :title="offlineError" type="warning" show-icon :closable="false" />
        <div v-if="offlineBundle?.available" class="offline-summary">
          <span><strong>{{ offlineBundle.file_count }}</strong> {{ t("Files") }}</span>
          <span><strong>{{ offlineBundle.images?.length ?? 0 }}</strong> {{ t("Image references") }}</span>
          <span class="offline-root">{{ offlineBundle.root }}</span>
        </div>
        <div v-if="offlineBundle?.available" class="offline-categories">
          <el-radio-group v-model="offlineCategory" size="small">
            <el-radio-button value="ALL">{{ t("All") }}</el-radio-button>
            <el-radio-button v-for="item in offlineCategories" :key="item" :value="item">
              {{ item }}
            </el-radio-button>
          </el-radio-group>
        </div>
        <el-table v-if="offlineBundle?.available" :data="offlineFiles" empty-text="—">
          <el-table-column prop="path" :label="t('Path')" min-width="280" />
          <el-table-column prop="category" :label="t('Category')" width="140" />
          <el-table-column :label="t('Size')" width="100">
            <template #default="{ row }">{{ Math.round(row.size / 1024) }} KB</template>
          </el-table-column>
          <el-table-column prop="sha256" :label="t('SHA-256')" min-width="280" show-overflow-tooltip />
        </el-table>
        <el-table v-if="offlineBundle?.images?.length" :data="offlineBundle.images" empty-text="—">
          <el-table-column prop="name" :label="t('Image')" min-width="200" />
          <el-table-column prop="reference" :label="t('Reference')" min-width="280" />
          <el-table-column prop="source" :label="t('Source')" min-width="160" />
        </el-table>
      </section>
    </template>

    <template v-else-if="activeTab === 'kubernetes'">
      <KubernetesClustersView />
    </template>

    <template v-else-if="activeTab === 'registry'">
      <RegistryView :tenant-id="selectedTenantId" :project-id="selectedProjectId" />
    </template>

    <template v-if="activeTab === 'addons'">
      <NetworkFabricPanel
        :agents="targetAgents"
        :tenant-id="selectedTenantId"
        :project-id="selectedProjectId"
      />
      <section class="fleet-panel addons-overview">
        <div class="fleet-panel-head">
          <div>
            <h3>{{ t("Cluster addons") }}</h3>
            <p class="fleet-hint">
              {{ t("KubeVirt, Kube-OVN, Rook-Ceph and SR-IOV are features of the target cluster, not separate console pages. Inspect them here against the selected Target Agent.") }}
            </p>
          </div>
        </div>
        <div class="addons-grid">
          <article class="addon-card">
            <div class="addon-card-head"><strong>{{ t("KubeVirt") }}</strong><el-tag size="small" effect="plain">{{ t("Virtualization") }}</el-tag></div>
            <p>{{ t("Run virtual machines beside pods and attach Kube-OVN or SR-IOV networks.") }}</p>
          </article>
          <article class="addon-card">
            <div class="addon-card-head"><strong>{{ t("Kube-OVN") }}</strong><el-tag size="small" effect="plain">{{ t("Networking") }}</el-tag></div>
            <p>{{ t("VPCs, subnets and VXLAN overlay for VM and pod traffic.") }}</p>
          </article>
          <article class="addon-card">
            <div class="addon-card-head"><strong>{{ t("Rook-Ceph") }}</strong><el-tag size="small" effect="plain">{{ t("Storage") }}</el-tag></div>
            <p>{{ t("Replicated block and file storage on the dedicated storage networks, configured during cluster build.") }}</p>
          </article>
          <article class="addon-card">
            <div class="addon-card-head"><strong>{{ t("SR-IOV") }}</strong><el-tag size="small" effect="plain">{{ t("Acceleration") }}</el-tag></div>
            <p>{{ t("SR-IOV VF pools and DPDK network planes for worker nodes, saved per target cluster.") }}</p>
          </article>
        </div>
      </section>

      <section class="fleet-panel" id="addon-kubevirt">
        <div class="fleet-panel-head">
          <div>
            <h3>{{ t("KubeVirt") }}</h3>
            <p class="fleet-hint">
              {{ t("Virtual machines are read from the selected target cluster, not from a cached inventory.") }}
            </p>
          </div>
          <div class="kubevirt-actions">
            <el-select v-model="kubevirtAgentId" size="small" :placeholder="t('Target Agent')" style="width: 240px">
              <el-option
                v-for="agent in targetAgents"
                :key="agent.id"
                :label="`${agent.name} · ${agent.status}`"
                :value="agent.id"
              />
            </el-select>
            <el-button
              type="primary"
              size="small"
              :loading="kubevirtBusy"
              :disabled="!kubevirtAgentId"
              @click="inspectKubevirt"
            >
              {{ t("Inspect KubeVirt") }}
            </el-button>
            <el-button
              size="small"
              :loading="controlStackBusy"
              :disabled="!kubevirtAgentId"
              @click="installTargetControlStack"
            >
              {{ t("Install target control stack") }}
            </el-button>
          </div>
        </div>
        <el-alert v-if="kubevirtError" :title="kubevirtError" type="error" show-icon :closable="false" />
        <p v-else-if="controlStackBusy" class="fleet-hint">
          {{ t("Applying cert-manager, Cluster API, Metal3 and Kyverno manifests; this can take several minutes.") }}
        </p>
        <el-table v-if="controlStackComponents.length" :data="controlStackComponents" size="small">
          <el-table-column prop="name" :label="t('Component')" min-width="180" />
          <el-table-column prop="action" :label="t('Action')" width="160" />
        </el-table>
        <div class="target-lifecycle">
          <h4>{{ t("CAPI inventory") }}</h4>
          <p class="fleet-hint">
            {{ t("Read the CAPI clusters, machines and deployments owned by the target cluster.") }}
          </p>
          <div class="kubevirt-actions">
            <el-button
              size="small"
              :loading="capiBusy"
              :disabled="!kubevirtAgentId || capiBusy"
              @click="inspectTargetCapi"
            >
              {{ t("Inspect CAPI objects") }}
            </el-button>
          </div>
          <el-alert v-if="capiError" :title="capiError" type="error" show-icon :closable="false" />
          <el-table v-if="capiRows.length" :data="capiRows" size="small">
            <el-table-column prop="kind" :label="t('Kind')" width="190" />
            <el-table-column prop="name" :label="t('Name')" min-width="180" />
            <el-table-column prop="namespace" :label="t('Namespace')" min-width="130" />
            <el-table-column prop="replicas" :label="t('Replicas')" width="100" />
            <el-table-column prop="ready" :label="t('Ready')" width="100" />
          </el-table>
          <h4>{{ t("Worker time source") }}</h4>
          <p class="fleet-hint">
            {{ t("Validate worker NTP sources against the Ironic internal IPs and render the pre-kubeadm chrony configuration.") }}
          </p>
          <div class="vm-create-grid">
            <el-input v-model="ntpIronicIps" :placeholder="t('Ironic internal NTP IPs')" />
            <el-input v-model="ntpSources" :placeholder="t('Worker NTP sources')" />
          </div>
          <div class="kubevirt-actions">
            <el-button
              size="small"
              :loading="ntpBusy"
              :disabled="!kubevirtAgentId || ntpBusy"
              @click="validateWorkerNtp"
            >
              {{ t("Validate worker NTP") }}
            </el-button>
          </div>
          <el-alert v-if="ntpError" :title="ntpError" type="error" show-icon :closable="false" />
          <pre v-if="ntpJson" class="lifecycle-result">{{ ntpJson }}</pre>
          <h4>{{ t("Node user-data binding") }}</h4>
          <p class="fleet-hint">
            {{ t("Render one cloud-config document per selected BareMetalHost, store it in a Secret and reference it from spec.userData so Ironic passes it to the OS on first boot.") }}
          </p>
          <div class="vm-create-grid">
            <el-input v-model="userDataNamespace" :placeholder="t('Namespace')" />
            <el-select
              v-model="userDataHosts"
              multiple
              filterable
              allow-create
              default-first-option
              style="width: 100%"
              :placeholder="t('BareMetalHost names')"
            >
              <el-option v-for="name in inventoryBmhNames" :key="name" :label="name" :value="name" />
            </el-select>
            <el-input v-model="userDataClusterName" :placeholder="t('Or bind every BMH of a CAPI cluster')" />
            <el-select v-model="userDataRole" style="width: 100%">
              <el-option :label="t('Worker')" value="worker" />
              <el-option :label="t('Control plane')" value="control_plane" />
              <el-option :label="t('Storage')" value="storage" />
            </el-select>
            <el-input v-model="userDataAdmin" :placeholder="t('Admin user')" />
            <el-select v-model="userDataIpFamily" style="width: 100%">
              <el-option label="IPv4" value="ipv4" />
              <el-option label="IPv6" value="ipv6" />
              <el-option :label="t('Dual stack')" value="dualstack" />
            </el-select>
            <el-input v-model="userDataNtp" :placeholder="t('Approved NTP source IPs, comma separated')" />
          </div>
          <el-input
            v-model="userDataKeys"
            type="textarea"
            :rows="3"
            :placeholder="t('One SSH public key per line')"
          />
          <div class="kubevirt-actions">
            <el-button
              size="small"
              :loading="userDataBusy"
              :disabled="!kubevirtAgentId || userDataBusy"
              @click="bindNodeUserData"
            >
              {{ t("Bind user-data to BareMetalHosts") }}
            </el-button>
            <el-button
              size="small"
              plain
              :loading="userDataBusy"
              :disabled="!kubevirtAgentId || userDataBusy"
              @click="verifyNodeUserData"
            >
              {{ t("Verify user-data") }}
            </el-button>
            <el-button
              size="small"
              plain
              type="danger"
              :disabled="!kubevirtAgentId || userDataBusy"
              @click="unbindNodeUserData"
            >
              {{ t("Unbind user-data") }}
            </el-button>
          </div>
          <el-alert v-if="userDataError" :title="userDataError" type="error" show-icon :closable="false" />
          <pre v-if="userDataJson" class="lifecycle-result">{{ userDataJson }}</pre>
          <h4>{{ t("Post-pivot lifecycle") }}</h4>
          <p class="fleet-hint">
            {{ t("After a verified CAPI pivot, unpause the cluster's BareMetalHosts and restore worker pool replicas.") }}
          </p>
          <div class="vm-create-grid">
            <el-input v-model="postPivotNamespace" :placeholder="t('Namespace')" />
            <el-input v-model="postPivotClusterName" :placeholder="t('Cluster name')" />
            <el-input v-model="postPivotBmhNames" :placeholder="t('BMH names (optional, comma separated)')" />
          </div>
          <div class="kubevirt-actions">
            <el-button
              size="small"
              :loading="postPivotBusy === 'recycle'"
              :disabled="!kubevirtAgentId || postPivotBusy !== ''"
              @click="recycleTargetHosts"
            >
              {{ t("Recycle BareMetalHosts") }}
            </el-button>
          </div>
          <h5>{{ t("Worker pools") }}</h5>
          <div v-for="(row, index) in postPivotPoolRows" :key="index" class="lifecycle-pool-row">
            <el-input v-model="row.name" :placeholder="t('Pool name')" />
            <el-input-number v-model="row.replicas" :min="0" :max="2500" :controls="false" />
            <el-button link :disabled="postPivotPoolRows.length === 1" @click="removePoolRow(index)">
              {{ t("Remove") }}
            </el-button>
          </div>
          <div class="kubevirt-actions">
            <el-button
              size="small"
              :loading="postPivotBusy === 'pools'"
              :disabled="!kubevirtAgentId || postPivotBusy !== ''"
              @click="loadTargetPools"
            >
              {{ t("Load worker pools") }}
            </el-button>
            <el-button size="small" @click="addPoolRow">{{ t("Add pool") }}</el-button>
            <el-button
              type="primary"
              size="small"
              :loading="postPivotBusy === 'scale'"
              :disabled="!kubevirtAgentId || postPivotBusy !== ''"
              @click="scaleTargetPools"
            >
              {{ t("Scale worker pools") }}
            </el-button>
          </div>
          <el-alert
            v-if="postPivotError"
            :title="postPivotError"
            type="error"
            show-icon
            :closable="false"
          />
          <el-table v-if="postPivotPools.length" :data="postPivotPools" size="small">
            <el-table-column prop="name" :label="t('Pool')" min-width="180" />
            <el-table-column prop="previous_replicas" :label="t('Previous')" width="110" />
            <el-table-column prop="desired_replicas" :label="t('Desired')" width="110" />
            <el-table-column prop="action" :label="t('Action')" width="150" />
          </el-table>
          <pre v-if="postPivotJson" class="lifecycle-result">{{ postPivotJson }}</pre>
        </div>
        <p v-if="!targetAgents.length" class="fleet-hint">
          {{ t("No Target Agent is enrolled in this project yet.") }}
        </p>
        <div v-if="kubevirtCount || kubevirtVms.length" class="kubevirt-summary">
          <span><strong>{{ kubevirtCount }}</strong> {{ t("Virtual machines") }}</span>
          <span v-if="kubevirtNamespaces.length">
            {{ t("Namespace") }}: {{ kubevirtNamespaces.join(", ") }}
          </span>
        </div>
        <div class="vm-create">
          <h4>{{ t("Create VNF virtual machine") }}</h4>
          <div class="vm-create-grid">
            <el-input v-model="vmForm.name" :placeholder="t('Name')" />
            <el-input v-model="vmForm.namespace" :placeholder="t('Namespace')" />
            <el-input v-model="vmForm.root_disk_url" :placeholder="t('Root disk URL (docker:// or https://)')" />
            <el-input v-model="vmForm.root_disk_size" :placeholder="t('Root disk size (e.g. 32Gi)')" />
            <el-input v-model="vmForm.root_disk_storage_class" :placeholder="t('Storage class (optional)')" />
            <el-input v-model="vmForm.image" :placeholder="t('Container disk image (legacy, optional)')" />
            <el-input-number v-model="vmForm.cpu_cores" :min="1" :max="64" :controls="false" />
            <el-input v-model="vmForm.memory" :placeholder="t('Memory (e.g. 4Gi)')" />
            <el-select v-model="vmForm.hugepages" clearable :placeholder="t('HugePages')">
              <el-option label="1Gi" value="1Gi" />
              <el-option label="2Mi" value="2Mi" />
            </el-select>
            <el-input v-model="vmForm.sriov_network" :placeholder="t('SR-IOV network attachment')" />
            <el-select
              v-model="vmForm.kube_ovn_subnet"
              filterable
              allow-create
              clearable
              :placeholder="t('Kube-OVN subnet')"
            >
              <el-option
                v-for="subnet in kubeOvnAttachments"
                :key="subnet.provider"
                :label="`${subnet.provider} · ${subnet.cidr}`"
                :value="subnet.name"
              />
            </el-select>
            <el-input v-model="vmForm.pool" :placeholder="t('Pool label (defaults to namespace)')" />
            <el-input
              v-model="vmForm.cloud_init_user_data"
              type="textarea"
              :rows="3"
              :placeholder="t('cloud-init user-data (boot-time identity and network)')"
            />
            <el-switch v-model="vmForm.cpu_pinning" active-text="CPU Pinning" />
            <el-button
              type="primary"
              :loading="vmActionBusy === 'create'"
              :disabled="!vmForm.name.trim() || !kubevirtAgentId"
              @click="createKubevirtVm"
            >{{ t("Create VM") }}</el-button>
          </div>
        </div>
        <el-table v-if="kubevirtVms.length" :data="kubevirtVms" empty-text="—">
          <el-table-column prop="name" :label="t('Name')" min-width="180" />
          <el-table-column prop="namespace" :label="t('Namespace')" width="160" />
          <el-table-column prop="phase" :label="t('Phase')" width="120" />
          <el-table-column prop="node" :label="t('Node')" min-width="160" />
          <el-table-column prop="memory" :label="t('Memory')" width="110" />
          <el-table-column prop="created_at" :label="t('Created')" min-width="170" />
          <el-table-column :label="t('Actions')" width="230" fixed="right">
            <template #default="{ row }">
              <el-button size="small" text :disabled="Boolean(vmActionBusy)" @click="kubevirtPower(row, true)">
                {{ t("Start") }}
              </el-button>
              <el-button size="small" text :disabled="Boolean(vmActionBusy)" @click="kubevirtPower(row, false)">
                {{ t("Stop") }}
              </el-button>
              <el-button size="small" text :disabled="Boolean(vmActionBusy)" @click="kubevirtMigrate(row)">
                {{ t("Migrate") }}
              </el-button>
            </template>
          </el-table-column>
        </el-table>
        <p v-else-if="!kubevirtBusy && !kubevirtError && kubevirtCount === 0" class="fleet-hint">
          {{ t("Run an inventory to list KubeVirt virtual machines in this target cluster.") }}
        </p>
      </section>
    </template>

    <template v-if="activeTab === 'addons'">
      <section class="fleet-panel" id="addon-kubeovn">
        <div class="fleet-panel-head">
          <div>
            <h3>{{ t("Kube-OVN networks") }}</h3>
            <p class="fleet-hint">
              {{ t("VPCs and subnets are read from the target cluster; attach a subnet by creating a VM with its name.") }}
            </p>
          </div>
          <div class="kubevirt-actions">
            <el-select v-model="kubevirtAgentId" size="small" :placeholder="t('Target Agent')" style="width: 240px">
              <el-option
                v-for="agent in targetAgents"
                :key="agent.id"
                :label="`${agent.name} · ${agent.status}`"
                :value="agent.id"
              />
            </el-select>
            <el-button type="primary" size="small" :loading="kubeOvnBusy" :disabled="!kubevirtAgentId" @click="inspectKubeOvn">
              {{ t("Inspect networks") }}
            </el-button>
          </div>
        </div>
        <el-alert v-if="kubeOvnError" :title="kubeOvnError" type="error" show-icon :closable="false" />
        <el-alert
          v-if="kubeOvnTunnelType && kubeOvnTunnelType !== 'vxlan'"
          :title="tf('Kube-OVN is using {0}; redeploy the target network with tunnel_type vxlan before creating VM networks.', kubeOvnTunnelType)"
          type="warning"
          show-icon
          :closable="false"
        />
        <p v-else-if="kubeOvnTunnelType" class="fleet-hint">
          {{ tf("Kube-OVN overlay tunnel: {0}", kubeOvnTunnelType) }}
        </p>
        <div class="kubevirt-summary">
          <span><strong>{{ kubeOvnVpcs.length }}</strong> {{ t("VPCs") }}</span>
          <span><strong>{{ kubeOvnSubnets.length }}</strong> {{ t("Subnets") }}</span>
        </div>
        <div class="vm-create">
          <h4>{{ t("Create a Kube-OVN overlay network") }}</h4>
          <p class="fleet-hint">
            {{ t("A VM network is a NetworkAttachmentDefinition plus a matching OVN subnet. Create it in the namespace where the VM will run.") }}
          </p>
          <div class="vm-create-grid">
            <el-input v-model="kubeOvnVpcForm.name" :placeholder="t('New VPC name')" />
            <el-button
              type="primary"
              :loading="kubeOvnActionBusy === 'vpc'"
              :disabled="!kubeOvnVpcForm.name.trim() || !kubevirtAgentId"
              @click="createKubeOvnVpc"
            >{{ t("Create VPC") }}</el-button>
          </div>
          <div class="vm-create-grid">
            <el-input v-model="kubeOvnSubnetForm.name" :placeholder="t('VM network name (DNS label)')" />
            <el-input v-model="kubeOvnSubnetForm.namespace" :placeholder="t('VM namespace')" />
            <el-input v-model="kubeOvnSubnetForm.cidr" :placeholder="t('Subnet CIDR (e.g. 10.66.0.0/24)')" />
            <el-input v-model="kubeOvnSubnetForm.gateway" :placeholder="t('Gateway (optional)')" />
            <el-button
              type="primary"
              :loading="kubeOvnActionBusy === 'subnet'"
              :disabled="!kubeOvnSubnetForm.name.trim() || !kubeOvnSubnetForm.namespace.trim() || !kubeOvnSubnetForm.cidr.trim() || !kubevirtAgentId"
              @click="createKubeOvnSubnet"
            >{{ t("Create VM network") }}</el-button>
          </div>
        </div>
        <el-table v-if="kubeOvnVpcs.length" :data="kubeOvnVpcs" size="small">
          <el-table-column prop="name" :label="t('VPC')" min-width="180" />
          <el-table-column prop="namespace" :label="t('Namespace')" width="160" />
          <el-table-column prop="cidr" :label="t('CIDR')" min-width="160" />
          <el-table-column :label="t('Actions')" width="100">
            <template #default="{ row }">
              <el-button
                size="small"
                type="danger"
                link
                :loading="kubeOvnActionBusy === `vpc:${row.name}`"
                @click="deleteKubeOvnVpc(row)"
              >{{ t("Delete") }}</el-button>
            </template>
          </el-table-column>
        </el-table>
        <el-table v-if="kubeOvnSubnets.length" :data="kubeOvnSubnets" size="small">
          <el-table-column prop="name" :label="t('Subnet')" min-width="180" />
          <el-table-column prop="vpc" :label="t('VPC')" min-width="160" />
          <el-table-column prop="cidr" :label="t('CIDR')" min-width="160" />
          <el-table-column prop="namespace" :label="t('Namespace')" width="140" />
          <el-table-column v-if="kubeOvnAttachments.length" :label="t('VM network')" width="130">
            <template #default="{ row }">
              <el-button
                v-if="row.provider"
                size="small"
                type="danger"
                link
                :loading="kubeOvnActionBusy === `delete:${row.provider}`"
                @click="deleteKubeOvnNetwork(row)"
              >{{ t("Delete") }}</el-button>
            </template>
          </el-table-column>
        </el-table>
        <p v-if="!kubeOvnBusy && !kubeOvnError && !kubeOvnVpcs.length && !kubeOvnSubnets.length" class="fleet-hint">
          {{ t("Run an inventory to list Kube-OVN VPCs and subnets.") }}
        </p>
      </section>
    </template>

    <template v-else-if="activeTab === 'pools'">
      <section class="fleet-panel">
        <div class="fleet-panel-head">
          <div>
            <h3>{{ t("Mixed workload pools") }}</h3>
            <p class="fleet-hint">
              {{ t("Namespaces are treated as pools: KubeVirt VMs are VNF workloads, pods are CNF workloads, and a namespace with both is mixed.") }}
            </p>
          </div>
          <div class="kubevirt-actions">
            <el-select v-model="kubevirtAgentId" size="small" :placeholder="t('Target Agent')" style="width: 240px">
              <el-option
                v-for="agent in targetAgents"
                :key="agent.id"
                :label="`${agent.name} · ${agent.status}`"
                :value="agent.id"
              />
            </el-select>
            <el-select v-model="poolGroupBy" size="small" style="width: 150px">
              <el-option :label="t('By namespace')" value="namespace" />
              <el-option :label="t('By label')" value="label" />
            </el-select>
            <el-input
              v-if="poolGroupBy === 'label'"
              v-model="poolLabel"
              size="small"
              style="width: 200px"
              :placeholder="t('Pool label key')"
            />
            <el-button type="primary" size="small" :loading="poolBusy" :disabled="!kubevirtAgentId" @click="inspectWorkloadPools">
              {{ t("Inspect pools") }}
            </el-button>
          </div>
        </div>
        <div class="vm-create">
          <h4>{{ t("Pool definitions") }}</h4>
          <p class="fleet-hint">
            {{ t("Pool names are arbitrary. A pool matches either a namespace or a key=value label.") }}
          </p>
          <div class="vm-create-grid">
            <el-input v-model="poolForm.name" :placeholder="t('Pool name')" />
            <el-select v-model="poolForm.role" style="width: 100%">
              <el-option label="VNF_VM" value="VNF_VM" />
              <el-option label="CNF_POD" value="CNF_POD" />
              <el-option label="MIXED" value="MIXED" />
            </el-select>
            <el-select v-model="poolForm.selector_type" style="width: 100%">
              <el-option :label="t('Namespace selector')" value="namespace" />
              <el-option :label="t('Label selector')" value="label" />
            </el-select>
            <el-input
              v-model="poolForm.selector_value"
              :placeholder="poolForm.selector_type === 'label' ? 'key=value' : t('Namespace')"
            />
            <el-input v-model="poolForm.description" :placeholder="t('Description')" />
            <el-button
              type="primary"
              :loading="poolFormBusy"
              :disabled="!poolForm.name.trim() || !poolForm.selector_value.trim()"
              @click="addPoolDefinition"
            >{{ t("Save pool") }}</el-button>
          </div>
          <el-alert v-if="poolFormError" :title="poolFormError" type="error" show-icon :closable="false" />
          <el-table v-if="poolDefinitions.length" :data="poolDefinitions" size="small">
            <el-table-column prop="name" :label="t('Pool')" min-width="140" />
            <el-table-column prop="role" :label="t('Workload role')" width="130" />
            <el-table-column prop="selector_type" :label="t('Selector')" width="120" />
            <el-table-column prop="selector_value" :label="t('Selector value')" min-width="180" />
            <el-table-column :label="t('Matched workloads')" width="140">
              <template #default="{ row }">{{ configuredPoolCount(row) }}</template>
            </el-table-column>
            <el-table-column :label="t('Actions')" width="100">
              <template #default="{ row }">
                <el-button size="small" type="danger" text @click="removePoolDefinition(row)">
                  {{ t("Delete") }}
                </el-button>
              </template>
            </el-table-column>
          </el-table>
        </div>
        <el-alert v-if="poolError" :title="poolError" type="warning" show-icon :closable="false" />
        <el-table v-if="workloadPools.length" :data="workloadPools" size="small">
          <el-table-column prop="name" :label="t('Pool')" min-width="160" />
          <el-table-column :label="t('Workload role')" width="150">
            <template #default="{ row }">
              <el-tag size="small" :type="row.role === 'VNF_VM' ? 'success' : row.role === 'CNF_POD' ? 'warning' : 'info'">
                {{ row.role }}
              </el-tag>
            </template>
          </el-table-column>
          <el-table-column prop="vm_count" :label="t('VNF VMs')" width="110" />
          <el-table-column prop="pod_count" :label="t('CNF pods')" width="110" />
          <el-table-column :label="t('Workloads')" min-width="260">
            <template #default="{ row }">
              <span v-if="row.vms.length">{{ t("VM") }}: {{ poolVms(row) }}</span>
              <span v-if="row.pods.length"><br />{{ t("Pods") }}: {{ poolPods(row) }}</span>
            </template>
          </el-table-column>
        </el-table>
        <p v-else-if="!poolBusy && !poolError" class="fleet-hint">
          {{ t("Run an inventory to group cluster workloads by pool namespace.") }}
        </p>
      </section>
    </template>

    <template v-else-if="activeTab === 'terminal'">
      <section class="fleet-terminal">
        <div class="fleet-terminal-bar">
          <span>AGENT COMMAND HISTORY</span>
          <span>{{ commandCount }} TOTAL · PERSISTED POLL</span>
        </div>
        <div class="fleet-terminal-controls">
          <el-select :model-value="commandStatus" size="small" clearable placeholder="All statuses" @change="setCommandStatus">
            <el-option label="Queued" value="queued" />
            <el-option label="Running" value="running" />
            <el-option label="Succeeded" value="succeeded" />
            <el-option label="Failed" value="failed" />
            <el-option label="Waiting approval" value="waiting_approval" />
            <el-option label="Cancelled" value="cancelled" />
            <el-option label="Expired" value="expired" />
          </el-select>
          <span>Showing {{ commandCount ? commandOffset + 1 : 0 }}–{{ Math.min(commandOffset + commands.length, commandCount) }} of {{ commandCount }}</span>
          <el-button size="small" plain :disabled="commandOffset === 0 || refreshing" @click="changeCommandPage(-1)">Previous</el-button>
          <el-button size="small" plain :disabled="commandOffset + commandPageSize >= commandCount || refreshing" @click="changeCommandPage(1)">Next</el-button>
        </div>
        <section v-if="kubernetesRollbackCommands.length" class="fleet-upgrade-plans">
          <div class="fleet-panel-heading">
            <h3>Kubernetes rollback plans</h3>
            <span>{{ kubernetesRollbackCommands.length }} COMMANDS</span>
          </div>
          <article v-for="command in kubernetesRollbackCommands" :key="command.id" class="fleet-upgrade-plan">
            <div class="fleet-upgrade-plan-heading">
              <div>
                <strong>{{ String(command.payload.cluster_name ?? "Target cluster") }}</strong>
                <small>restore {{ String(command.payload.snapshot_path ?? "snapshot not set") }}</small>
              </div>
              <div class="fleet-upgrade-plan-tags">
                <el-tag :type="command.result?.rolled_back ? 'success' : 'warning'" size="small" effect="plain">
                  {{ command.result?.rolled_back ? "RESTORED" : "NOT RESTORED" }}
                </el-tag>
                <el-tag :type="statusType(command.status)" size="small">{{ commandStatusLabel(command.status) }}</el-tag>
              </div>
            </div>
            <ol v-if="rollbackSteps(command).length" class="fleet-upgrade-steps">
              <li v-for="step in rollbackSteps(command)" :key="String(step.sequence ?? step.name)">
                <span class="fleet-upgrade-step-sequence">{{ step.sequence }}</span>
                <div>
                  <strong>{{ String(step.name ?? "Rollback step").replaceAll("_", " ") }}</strong>
                  <small v-if="upgradeStepDetail(step)" class="fleet-upgrade-step-detail">{{ upgradeStepDetail(step) }}</small>
                </div>
                <el-tag :type="step.status === 'failed' ? 'danger' : step.status === 'succeeded' ? 'success' : 'info'" size="small">{{ upgradeStepStatus(step) }}</el-tag>
              </li>
            </ol>
            <div v-if="rollbackPreflight(command)" class="fleet-preflight">
              <div class="fleet-preflight-heading">
                <span>Rollback preflight</span>
                <el-tag :type="rollbackBlocked(command) ? 'danger' : 'success'" size="small">
                  {{ rollbackBlocked(command) ? "BLOCKED" : "PASSED" }}
                </el-tag>
              </div>
              <ul>
                <li v-for="check in rollbackPreflight(command)" :key="String(check.name)" :class="{ failed: check.ok !== true }">
                  <span class="fleet-preflight-mark">{{ check.ok === true ? "✓" : "✕" }}</span>
                  <code>{{ check.name }}</code>
                  <small>{{ String(check.detail ?? "") }}</small>
                </li>
              </ul>
            </div>
            <p v-if="command.result?.previous_member_dir" class="fleet-preflight-hint">
              previous etcd data kept at {{ command.result.previous_member_dir }}
            </p>
            <p v-if="command.status === 'failed'" class="fleet-upgrade-pending fleet-upgrade-failure">
              Rollback did not finish.
              <span v-if="getKubernetesUpgradeFailure(command.error)">{{ getKubernetesUpgradeFailure(command.error) }}</span>
              <span v-else>No structured failure detail was returned.</span>
            </p>
            <p v-else-if="command.status === 'waiting_approval'" class="fleet-upgrade-pending">
              Awaiting independent approval; the kubelet has not been stopped.
            </p>
          </article>
        </section>
        <section v-if="kubernetesUpgradeCommands.length" class="fleet-upgrade-plans">
          <div class="fleet-panel-heading">
            <h3>Kubernetes upgrade plans</h3>
            <span>{{ kubernetesUpgradeCommands.length }} COMMANDS</span>
          </div>
          <article v-for="command in kubernetesUpgradeCommands" :key="command.id" class="fleet-upgrade-plan">
            <div class="fleet-upgrade-plan-heading">
              <div>
                <strong>{{ String(command.payload.cluster_name ?? "Target cluster") }}</strong>
                <small>{{ String(command.payload.current_version ?? "unknown") }} → {{ String(command.payload.target_version ?? "unknown") }}</small>
              </div>
              <div class="fleet-upgrade-plan-tags">
                <el-tag :type="upgradeCommandMode(command) === 'execute' ? 'danger' : 'info'" size="small" effect="plain">
                  {{ upgradeCommandMode(command) === "execute" ? "LIVE EXECUTION" : "SIMULATION" }}
                </el-tag>
                <el-tag :type="statusType(command.status)" size="small">{{ commandStatusLabel(command.status) }}</el-tag>
              </div>
            </div>
            <ol v-if="kubernetesUpgradeSteps(command).length" class="fleet-upgrade-steps">
              <li v-for="step in kubernetesUpgradeSteps(command)" :key="String(step.sequence ?? step.name)">
                <span class="fleet-upgrade-step-sequence">{{ step.sequence }}</span>
                <div>
                  <strong>{{ String(step.name ?? "Upgrade step").replaceAll("_", " ") }}</strong>
                  <small>{{ String(step.description ?? "") }}</small>
                  <small v-if="upgradeStepDetail(step)" class="fleet-upgrade-step-detail">{{ upgradeStepDetail(step) }}</small>
                </div>
                <el-tag :type="step.status === 'failed' ? 'danger' : step.status === 'succeeded' ? 'success' : 'info'" size="small">{{ upgradeStepStatus(step) }}</el-tag>
              </li>
            </ol>
            <div v-if="upgradePreflight(command)" class="fleet-preflight">
              <div class="fleet-preflight-heading">
                <span>Preflight checks</span>
                <el-tag :type="upgradePreflight(command)?.blocked ? 'danger' : 'success'" size="small">
                  {{ upgradePreflight(command)?.blocked ? "BLOCKED" : "PASSED" }}
                </el-tag>
              </div>
              <ul v-if="upgradePreflight(command)?.checks.length">
                <li
                  v-for="check in upgradePreflight(command)?.checks"
                  :key="check.name"
                  :class="{ failed: !check.ok }"
                >
                  <span class="fleet-preflight-mark">{{ check.ok ? "✓" : "✕" }}</span>
                  <code>{{ check.name }}</code>
                  <small>{{ check.detail }}</small>
                </li>
              </ul>
              <p v-else class="fleet-preflight-hint">The Agent reported a preflight without any checks.</p>
              <p v-if="upgradePreflight(command)?.blocked" class="fleet-preflight-hint">
                {{ upgradePreflightFailedCount(command) }} check(s) failed · nothing was drained or upgraded
              </p>
            </div>
            <div v-if="upgradeEtcdHealth(command).length" class="fleet-preflight">
              <div class="fleet-preflight-heading">
                <span>etcd health during the roll</span>
              </div>
              <ul>
                <li
                  v-for="check in upgradeEtcdHealth(command)"
                  :key="check.name"
                  :class="{ failed: !check.ok }"
                >
                  <span class="fleet-preflight-mark">{{ check.ok ? "✓" : "✕" }}</span>
                  <code>{{ check.name }}</code>
                  <small>{{ check.detail }}</small>
                </li>
              </ul>
            </div>
            <div v-if="recoveryReport(command.node_id)" class="fleet-preflight">
              <div class="fleet-preflight-heading">
                <span>Recovery state · {{ recoveryReport(command.node_id)?.targetVersion || "target not set" }}</span>
                <el-tag :type="recoveryReport(command.node_id)?.drift ? 'warning' : 'success'" size="small">
                  {{ recoveryReport(command.node_id)?.drift === null ? "TARGET NOT SET" : recoveryReport(command.node_id)?.drift + " OFF TARGET" }}
                </el-tag>
              </div>
              <ul>
                <li
                  v-for="node in recoveryReport(command.node_id)?.nodes"
                  :key="'recovery-' + node.name"
                  :class="{ failed: !node.onTarget }"
                >
                  <span class="fleet-preflight-mark">{{ node.onTarget ? "✓" : "✕" }}</span>
                  <code>{{ node.name }} <small>{{ node.role }}</small></code>
                  <small>{{ node.version || "version unreadable" }}</small>
                </li>
              </ul>
              <p class="fleet-preflight-hint">
                etcd: {{ recoveryReport(command.node_id)?.etcdHealthy === null ? "external etcd (no stacked members)" : recoveryReport(command.node_id)?.etcdHealthy ? "healthy" : "degraded or unreadable" }}
                · {{ recoveryReport(command.node_id)?.etcdMembers.length }} member(s)
                · {{ recoveryReport(command.node_id)?.snapshots.length }} snapshot(s)
              </p>
              <p
                v-for="warning in recoveryReport(command.node_id)?.warnings || []"
                :key="'recovery-warning-' + warning"
                class="fleet-preflight-hint"
              >{{ warning }}</p>
              <p
                v-for="snapshot in recoveryReport(command.node_id)?.snapshots || []"
                :key="'recovery-snapshot-' + snapshot.name"
                class="fleet-preflight-hint"
              >{{ snapshot.name }} · {{ snapshot.taken }}</p>
            </div>
            <p v-else-if="command.status === 'failed'" class="fleet-upgrade-pending fleet-upgrade-failure">
              Upgrade simulation failed. Review the Agent error before taking further action.
              <span v-if="getKubernetesUpgradeFailure(command.error)">{{ getKubernetesUpgradeFailure(command.error) }}</span>
              <span v-else>No structured failure detail was returned.</span>
            </p>
            <p v-else class="fleet-upgrade-pending">
              {{ command.status === "waiting_approval" ? "Awaiting independent approval; no upgrade step has executed." : "The Agent has not returned an upgrade plan yet." }}
            </p>
            <p v-if="upgradeCommandMode(command) === 'execute'" class="fleet-upgrade-safety fleet-upgrade-live">
              Live execution · steps above are the real commands and their exit codes
            </p>
            <p v-else class="fleet-upgrade-safety">Simulation-only · no live Kubernetes or kubeadm changes</p>
          </article>
        </section>
        <div class="fleet-terminal-body">
          <div v-for="command in recentCommands" :key="command.id" class="fleet-terminal-line">
            <span class="terminal-time">{{ formatTime(command.finished_at ?? command.started_at ?? command.created_at) }}</span>
            <span class="terminal-node">{{ nodeLabel(command.node_id) }}</span>
            <span class="terminal-command">{{ command.command_type }}</span>
            <el-tag :type="statusType(command.status)" size="small">{{ commandStatusLabel(command.status) }}</el-tag>
            <pre>{{ commandDetail(command) }}</pre>
          </div>
          <el-empty v-if="!recentCommands.length" description="No persisted Agent commands yet" :image-size="56" />
        </div>
      </section>
    </template>

    <template v-else-if="activeTab === 'operations'">
      <InfrastructureAgentsView />
    </template>

    <el-dialog v-model="bmhDialogVisible" title="Ingest BMH inspection" width="720px">
      <p class="task-note">
        Paste the output of <code>kubectl get bmh -A -o json</code> from the EPH node, or the
        <code>metal3.host.inspect</code> command output. Hosts match by BMC address, then BMH name,
        then system UUID. PCI addresses are adopted only when the machine has no agent-observed NIC
        inventory.
      </p>
      <el-input
        v-model="bmhDocumentText"
        type="textarea"
        :rows="12"
        placeholder='{"items": [...]}'
      />
      <p v-if="bmhIngestMessage" class="task-note">{{ bmhIngestMessage }}</p>
      <ul v-if="bmhIngestResult" class="pxe-boot-results">
        <li v-for="item in bmhIngestResult.updated" :key="item.machine_id">
          {{ item.name }}: {{ item.pci_inventory_adopted ? "PCI adopted" : "BMH recorded" }}
        </li>
        <li v-for="name in bmhIngestResult.unmatched" :key="name">{{ name }}: unmatched</li>
      </ul>
      <template #footer>
        <el-button size="small" @click="bmhDialogVisible = false">Close</el-button>
        <el-button size="small" type="primary" :loading="bmhIngestBusy" @click="ingestBmhInventory">
          Ingest
        </el-button>
      </template>
    </el-dialog>

    <el-dialog v-model="backupHistoryVisible" title="etcd Backup History" width="820px">
      <p class="fleet-version-current">
        The newest {{ backupHistoryRows().length }} runs the Target Agent reported for
        {{ backupHistoryDeployment?.cluster_name }}. A run that failed before it listed
        the directory says nothing about what is on disk.
      </p>
      <el-table :data="backupHistoryRows()" size="small" class="task-table">
        <el-table-column label="Requested" min-width="150">
          <template #default="scope">{{ formatTime(scope.row.created_at) }}</template>
        </el-table-column>
        <el-table-column prop="status" label="Status" min-width="100">
          <template #default="scope">
            <el-tag
              :type="scope.row.status === 'succeeded' ? 'success' : scope.row.status === 'failed' ? 'danger' : 'info'"
              size="small"
            >{{ scope.row.status }}</el-tag>
          </template>
        </el-table-column>
        <el-table-column label="Snapshot" min-width="220" show-overflow-tooltip>
          <template #default="scope">{{ scope.row.backup?.name || "—" }}</template>
        </el-table-column>
        <el-table-column label="Kept" prop="count" min-width="70" />
        <el-table-column label="Pruned" min-width="70">
          <template #default="scope">{{ scope.row.pruned.length }}</template>
        </el-table-column>
        <el-table-column label="Failure" min-width="200" show-overflow-tooltip>
          <template #default="scope">{{ scope.row.failure_code || "—" }}</template>
        </el-table-column>
      </el-table>
      <template #footer>
        <el-button size="small" @click="backupHistoryVisible = false">Close</el-button>
        <el-button
          size="small"
          @click="backupHistoryDeployment && loadEtcdBackup(backupHistoryDeployment)"
        >Refresh</el-button>
      </template>
    </el-dialog>

    <el-dialog v-model="backupPolicyVisible" title="etcd Backup Policy" width="560px">
      <p class="fleet-version-current">
        The scheduler queues one backup per hour for this cluster. Retention never
        deletes the newest file, anything younger than an hour, or a snapshot a
        rollback is holding.
      </p>
      <el-form label-width="220px" size="small">
        <el-form-item label="Backups enabled">
          <el-switch v-model="backupPolicyForm.enabled" />
        </el-form-item>
        <el-form-item label="Keep at least (count)">
          <el-input-number v-model="backupPolicyForm.keep_count" :min="2" :max="168" />
        </el-form-item>
        <el-form-item label="Keep recurring backups for (hours)">
          <el-input-number
            v-model="backupPolicyForm.keep_max_age_hours"
            :min="1"
            :max="8760"
          />
        </el-form-item>
        <el-form-item label="Keep pre-upgrade snapshots for (hours)">
          <el-input-number
            v-model="backupPolicyForm.pre_upgrade_keep_max_age_hours"
            :min="1"
            :max="8760"
          />
        </el-form-item>
        <el-form-item label="Free space floor (GiB)">
          <el-input-number
            v-model="backupPolicyForm.min_free_gib"
            :min="0"
            :max="1024"
            :step="0.5"
            :precision="1"
          />
          <small class="fleet-version-current">
            A run refuses to start when the database plus this floor does not fit.
          </small>
        </el-form-item>
      </el-form>
      <small v-if="backupPolicyError" class="readiness-blocked">{{ backupPolicyError }}</small>
      <template #footer>
        <el-button size="small" @click="backupPolicyVisible = false">Cancel</el-button>
        <el-button
          size="small"
          type="primary"
          :loading="backupPolicySaving"
          @click="saveBackupPolicy"
        >Save policy</el-button>
      </template>
    </el-dialog>

    <el-dialog v-model="networkUpgradeVisible" title="Network Plugin Upgrade" width="720px">
      <div v-if="networkUpgradeDeployment" class="fleet-version-control" style="margin-bottom: 12px">
        <strong>{{ networkUpgradeDeployment.cluster_name }}</strong>
        <el-select v-model="networkPlugin" size="small" style="width: 120px">
          <el-option v-for="plugin in ['calico', 'multus', 'ovs', 'sriov', 'dpdk']" :key="plugin" :label="plugin" :value="plugin" />
        </el-select>
        <el-select v-model="networkUpgradeMode" size="small" style="width: 108px">
          <el-option v-for="mode in upgradeModes" :key="mode" :label="mode" :value="mode" />
        </el-select>
      </div>
      <el-input v-model="networkVersion" size="small" placeholder="Target version, e.g. 1.14.2" />
      <el-input
        v-model="networkDocuments"
        type="textarea"
        :rows="12"
        placeholder="Paste one or more Kubernetes YAML documents. The current bundle is captured first; rollback replays it."
        style="margin-top: 10px"
      />
      <div class="fleet-version-control" style="margin-top: 10px">
        <el-select
          v-if="networkRevisions.length"
          v-model="networkRevision"
          size="small"
          clearable
          placeholder="Optional rollback revision; blank uses the latest captured revision"
          style="min-width: 360px"
        >
          <el-option
            v-for="revision in networkRevisions"
            :key="revision.revision"
            :label="revision.revision + ' · ' + (revision.target_version || 'unknown') + ' · ' + revision.object_count + ' objects'"
            :value="revision.revision"
          />
        </el-select>
        <el-input
          v-else
          v-model="networkRevision"
          size="small"
          placeholder="Optional rollback revision; blank uses the latest captured revision"
          style="max-width: 420px"
        />
        <el-button size="small" :loading="networkRevisionBusy" @click="loadNetworkRevisions">Load captured revisions</el-button>
      </div>
      <small v-if="networkRevisionMessage" class="fleet-version-message">{{ networkRevisionMessage }}</small>
      <small class="fleet-version-current">
        Upgrade dry-runs the bundle, writes an immutable revision, applies the bundle, then waits for workloads. Rollback re-applies captured objects and removes objects the upgrade created. Enter an older captured revision to roll back further.
      </small>
      <small v-if="networkUpgradeMessage" class="fleet-version-message">{{ networkUpgradeMessage }}</small>
      <template #footer>
        <el-button size="small" @click="networkUpgradeVisible = false">Cancel</el-button>
        <el-button size="small" :loading="networkUpgradeBusy" @click="submitNetworkUpgrade(true)">Rollback</el-button>
        <el-button size="small" type="primary" :loading="networkUpgradeBusy" @click="submitNetworkUpgrade(false)">Upgrade</el-button>
      </template>
    </el-dialog>
        <el-dialog v-model="bmcDialogVisible" title="BMC Registration" width="560px">
          <p class="task-note">
            Redfish endpoint and the credential reference the platform resolves at dispatch time.
            The credential itself is never stored here or echoed back.
          </p>
          <label>BMC endpoint
            <el-input v-model="bmcEndpoint" placeholder="https://10.0.0.11" />
          </label>
          <label>Credential reference
            <el-input v-model="bmcCredentialRef" placeholder="vault/bmc/master-0" />
          </label>
          <label>Trust bundle reference (optional)
            <el-input v-model="bmcTrustBundleRef" placeholder="vault/ca/lab" />
          </label>
          <p class="task-note">Machine: {{ bmcDialogMachine?.name }} · {{ bmcDialogMachine?.machine_id }}</p>
        <p v-if="bmcMessage" class="task-note">{{ bmcMessage }}</p>
          <template #footer>
            <el-button @click="bmcDialogVisible = false">Cancel</el-button>
            <el-button type="primary" :loading="bmcBusy" @click="saveBmcConfig">Save BMC configuration</el-button>
          </template>
        </el-dialog>

        <el-dialog v-model="firmwareDialogVisible" title="BMC Firmware Management" width="880px">
          <div v-if="firmwareMachine" class="firmware-panel">
            <div class="fleet-panel-heading">
              <h3>{{ firmwareMachine.name }} · Redfish UpdateService</h3>
              <el-button size="small" :loading="firmwareLoading" @click="loadFirmwareState">Reload</el-button>
            </div>
            <el-alert
              v-if="firmwareError"
              :title="firmwareError"
              type="error"
              show-icon
              :closable="false"
            />
            <el-alert
              v-if="firmwareMessage"
              :title="firmwareMessage"
              type="success"
              show-icon
              :closable="false"
            />
            <el-alert
              title="Firmware updates are enabled for HPE, Dell, Inspur, H3C and Lenovo BMCs only."
              type="info"
              show-icon
              :closable="false"
            />
            <el-alert
              v-if="firmwareState && !firmwareState.bmc_configured"
              title="Configure the BMC endpoint and credential reference before managing firmware."
              type="warning"
              show-icon
              :closable="false"
            />
            <div v-if="firmwareState" class="firmware-summary">
              <span>Service enabled: <strong>{{ firmwareState.service_enabled ? "Yes" : "No" }}</strong></span>
              <span>State: <strong>{{ firmwareState.service_state || "Unknown" }}</strong></span>
              <span>Components: <strong>{{ firmwareState.firmware?.length ?? 0 }}</strong></span>
            </div>
            <el-table v-if="firmwareState?.firmware?.length" :data="firmwareState.firmware" size="small" class="task-table">
              <el-table-column prop="name" label="Component" min-width="180" />
              <el-table-column prop="version" label="Version" min-width="140" />
              <el-table-column prop="status" label="Health" min-width="100" />
              <el-table-column label="Updateable" min-width="110">
                <template #default="scope">{{ scope.row.updateable ? "Yes" : "No" }}</template>
              </el-table-column>
            </el-table>

            <div class="firmware-upgrade-form">
              <h4>SimpleUpdate</h4>
              <el-input v-model="firmwareImageUrl" size="small" placeholder="https://images.example.com/firmware.bin" />
              <el-input v-model="firmwareComponent" size="small" placeholder="Component filter (optional, e.g. BMC)" />
              <el-select v-model="firmwareApplyTime" size="small">
                <el-option label="Immediate" value="Immediate" />
                <el-option label="On reset" value="OnReset" />
                <el-option label="At maintenance window" value="AtMaintenanceWindowStart" />
              </el-select>
              <el-button type="danger" size="small" :loading="firmwareBusy" @click="applyFirmwareUpgrade">Submit firmware upgrade</el-button>
            </div>

            <h4>Recent firmware jobs</h4>
            <el-table v-if="firmwareJobs.length" :data="firmwareJobs" size="small" class="task-table">
              <el-table-column prop="status" label="Status" min-width="110">
                <template #default="scope"><el-tag :type="firmwareStatusType(scope.row.status)" size="small">{{ scope.row.status }}</el-tag></template>
              </el-table-column>
              <el-table-column prop="task_state" label="Task state" min-width="120" />
              <el-table-column prop="image_url" label="Image" min-width="220" show-overflow-tooltip />
              <el-table-column prop="apply_time" label="Apply time" min-width="140" />
              <el-table-column label="Updated" min-width="160">
                <template #default="scope">{{ formatTime(scope.row.updated_at) }}</template>
              </el-table-column>
              <el-table-column label="Actions" min-width="100">
                <template #default="scope">
                  <el-button size="small" text @click="refreshFirmwareJob(scope.row)">Refresh</el-button>
                </template>
              </el-table-column>
            </el-table>
            <p v-else class="fleet-footnote">No firmware upgrades have been submitted for this machine.</p>
          </div>
        </el-dialog>
  </section>
</template>


<style scoped>
.metal3-fleet { display: grid; gap: 18px; color: var(--text-strong); }
.fleet-heading { display: flex; align-items: flex-end; justify-content: space-between; gap: 18px; }
.fleet-heading h2 { margin: 4px 0 6px; font-size: 26px; color: var(--text-strong); }
.fleet-heading p:not(.eyebrow) { margin: 0; color: #0a7f58; font-size: 13px; }
.eyebrow { margin: 0; color: #0a7f58; font-size: 10px; font-weight: 800; letter-spacing: .16em; }
.fleet-scope { display: flex; align-items: center; gap: 8px; flex-wrap: wrap; }
.fleet-tabs { display: flex; align-items: center; gap: 4px; border-bottom: 1px solid #e3eaf2; flex-wrap: wrap; }
.fleet-tabs button { padding: 12px 14px; border: 0; border-bottom: 2px solid transparent; background: transparent; color: var(--text-muted); font-size: 12px; cursor: pointer; }
.fleet-tabs button.active { border-bottom-color: #00a96d; color: #0a7f58; background: var(--accent-wash-soft); }
.fleet-live { margin-left: auto; display: inline-flex; align-items: center; gap: 7px; color: #0a7f58; font-size: 10px; letter-spacing: .1em; }
.fleet-live i { width: 7px; height: 7px; border-radius: 50%; background: #00a96d; box-shadow: 0 0 10px rgba(57, 201, 154, .7); }
.fleet-metrics { display: grid; grid-template-columns: repeat(4, minmax(0, 1fr)); gap: 12px; }
.fleet-metrics article, .fleet-panel, .eph-node-card { border: 1px solid var(--hairline); border-radius: 12px; background: var(--surface); }
.fleet-metrics article { padding: 16px 18px; display: grid; gap: 8px; }
.fleet-metrics article span { color: #0a7f58; font-size: 11px; }
.fleet-metrics article strong { color: var(--text-strong); font-size: 26px; font-weight: 700; }
.fleet-metrics article small { color: var(--text-muted); font-size: 10px; }
.fleet-two-column { display: grid; grid-template-columns: 1fr 1fr; gap: 14px; }
.fleet-panel { padding: 16px; min-width: 0; }
.bmc-summary { display: grid; grid-template-columns: repeat(5, minmax(0, 1fr)); gap: 10px; margin: 12px 0 16px; }
.bmc-summary article { display: grid; gap: 4px; padding: 12px 14px; background: var(--surface); border: 1px solid var(--hairline); border-radius: 10px; }
.bmc-summary article span { color: var(--text-muted); font-size: 10px; }
.bmc-summary article strong { color: var(--text-strong); font: 700 22px "DM Mono", monospace; }
.bmc-summary article small { color: var(--text-muted); font-size: 9px; line-height: 1.4; }
.bmc-endpoint { color: #0a7f58; font-family: ui-monospace, SFMono-Regular, Menlo, monospace; font-size: 11px; overflow-wrap: anywhere; }
.bmc-trust { display: grid; gap: 3px; }
.bmc-trust small { color: var(--text-muted); font-size: 9px; }
.fleet-inventory-controls { display: flex; flex-wrap: wrap; gap: 8px; margin-bottom: 12px; }
.fleet-inventory-controls .el-input { width: min(320px, 100%); }
.fleet-inventory-controls .el-select { width: 160px; }
.fleet-panel-heading { display: flex; align-items: center; justify-content: space-between; gap: 12px; margin-bottom: 12px; }
.fleet-panel-heading h3 { margin: 0; color: var(--text-strong); font-size: 14px; }
.fleet-panel-heading span { color: var(--text-muted); font-size: 9px; letter-spacing: .12em; }
.fleet-version-control { display: flex; align-items: center; gap: 7px; }
.fleet-version-current, .fleet-version-message { display: block; margin-top: 4px; color: var(--text-muted); font-size: 10px; line-height: 1.4; }
.fleet-node-row, .fleet-deployment-row { display: flex; align-items: center; gap: 12px; padding: 11px 2px; border-top: 1px solid #e3eaf2; }
.fleet-node-icon { display: grid; place-items: center; width: 34px; height: 34px; border-radius: 9px; background: var(--accent-wash-soft); color: #0a7f58; }
.fleet-node-glyph { font-size: 18px; line-height: 1; }
.fleet-node-main, .fleet-deployment-row > div { min-width: 0; display: grid; gap: 4px; flex: 1; }
.fleet-node-main strong, .fleet-deployment-row strong { color: var(--text-strong); font-size: 12px; }
.fleet-node-main small, .fleet-deployment-row small { color: var(--text-muted); font-size: 10px; }
.identity-conflict-count { display: block; margin-top: 4px; color: var(--el-color-danger); font-size: 11px; }
.fleet-footnote { color: var(--text-muted); font-size: 10px; line-height: 1.6; }
.eph-node-card { padding: 18px; margin-bottom: 12px; }
.offline-summary {
  display: flex;
  flex-wrap: wrap;
  gap: 16px;
  margin: 10px 0;
  font-size: 12px;
  color: var(--text-muted);
}
.offline-summary strong { color: var(--text-strong); }
.offline-root { font-family: monospace; opacity: 0.75; }
.offline-categories { margin-bottom: 10px; }
.vm-create { margin: 14px 0; display: flex; flex-direction: column; gap: 10px; }
.vm-create-grid { display: grid; grid-template-columns: repeat(auto-fit, minmax(180px, 1fr)); gap: 8px; align-items: center; }
.kubevirt-actions { display: flex; align-items: center; gap: 8px; }
.target-lifecycle { margin-top: 18px; padding-top: 14px; border-top: 1px solid var(--hairline); display: flex; flex-direction: column; gap: 10px; }
.target-lifecycle h4, .target-lifecycle h5 { margin: 0; color: var(--text-strong); }
.lifecycle-pool-row { display: grid; grid-template-columns: minmax(0, 1fr) 120px auto; gap: 8px; align-items: center; }
.lifecycle-result { max-height: 240px; overflow: auto; margin: 0; padding: 10px 12px; border: 1px solid var(--hairline); border-radius: 8px; background: var(--surface); font-size: 11px; white-space: pre-wrap; }
.kubevirt-summary { display: flex; flex-wrap: wrap; gap: 16px; margin: 10px 0; font-size: 12px; color: var(--text-muted); }
.kubevirt-summary strong { color: var(--text-strong); }
.eph-node-header { display: flex; justify-content: space-between; align-items: flex-start; }
.eph-node-header h3 { margin: 5px 0 0; font-size: 18px; color: var(--text-strong); }
.eph-node-grid { display: grid; grid-template-columns: repeat(4, minmax(0, 1fr)); gap: 12px; margin: 18px 0; }
.eph-node-grid div { display: grid; gap: 6px; }
.eph-node-grid span { color: var(--text-muted); font-size: 10px; }
.eph-node-grid strong { color: #0a7f58; font-size: 11px; font-weight: 600; overflow-wrap: anywhere; }
.fleet-capabilities { display: flex; flex-wrap: wrap; gap: 6px; }
.fleet-capabilities span { padding: 5px 8px; border-radius: 6px; border: 1px solid var(--hairline); background: var(--accent-wash-soft); color: #0a7f58; font-size: 10px; }
.fleet-terminal { overflow: hidden; border: 1px solid var(--hairline); border-radius: 12px; background: var(--surface); }
.fleet-terminal-bar { display: flex; justify-content: space-between; gap: 12px; padding: 12px 16px; border-bottom: 1px solid #e3eaf2; color: #0a7f58; font-size: 9px; letter-spacing: .12em; }
.fleet-terminal-controls { display: flex; align-items: center; justify-content: flex-end; flex-wrap: wrap; gap: 8px; padding: 10px 14px; border-bottom: 1px solid #e3eaf2; color: #0a7f58; font-size: 10px; }
.fleet-terminal-controls .el-select { width: 170px; }
.fleet-upgrade-plans { margin: 12px 0 16px; padding: 14px; border: 1px solid var(--hairline); border-radius: 10px; background: var(--surface-soft); }
.fleet-upgrade-plan { padding: 12px 0; border-top: 1px solid #e3eaf2; }
.fleet-upgrade-plan-heading { display: flex; justify-content: space-between; align-items: center; gap: 12px; }
.fleet-upgrade-plan-heading > div { display: grid; gap: 4px; }
.fleet-upgrade-plan-heading strong, .fleet-upgrade-steps strong { color: var(--text-strong); font-size: 12px; }
.fleet-upgrade-plan-heading small, .fleet-upgrade-steps small { color: var(--text-muted); font-size: 10px; }
.fleet-upgrade-steps { display: grid; gap: 8px; margin: 12px 0; padding: 0; list-style: none; }
.fleet-upgrade-steps li { display: flex; align-items: center; gap: 10px; }
.fleet-upgrade-steps li > div { display: grid; gap: 3px; flex: 1; }
.fleet-upgrade-step-sequence { display: grid; place-items: center; width: 22px; height: 22px; border-radius: 50%; background: var(--accent-wash-soft); color: #0a7f58; font-size: 10px; }
.fleet-upgrade-pending, .fleet-upgrade-safety { color: var(--text-muted); font-size: 10px; }
.fleet-upgrade-failure { display: grid; gap: 5px; color: #d92d20; }
.fleet-upgrade-failure span { color: #d92d20; overflow-wrap: anywhere; }
.fleet-upgrade-safety { margin: 8px 0 0; color: #b97a00; }
.fleet-terminal-body { max-height: 600px; overflow: auto; padding: 12px 16px; }
.fleet-terminal-line { display: grid; grid-template-columns: 150px 110px minmax(140px, 1fr) auto; align-items: center; gap: 10px; padding: 8px 0; border-bottom: 1px solid #e3eaf2; }
.terminal-time, .terminal-node { color: var(--text-muted); font-size: 10px; }
.terminal-command { color: #0a7f58; font-family: ui-monospace, SFMono-Regular, Menlo, monospace; font-size: 11px; }
.fleet-terminal-line pre { grid-column: 1 / -1; margin: 0; max-height: 110px; overflow: auto; white-space: pre-wrap; overflow-wrap: anywhere; color: var(--text-muted); font-family: ui-monospace, SFMono-Regular, Menlo, monospace; font-size: 10px; line-height: 1.5; }
@media (max-width: 1000px) {
  .fleet-heading { align-items: flex-start; flex-direction: column; }
  .fleet-metrics { grid-template-columns: repeat(2, minmax(0, 1fr)); }
  .eph-node-grid { grid-template-columns: repeat(2, minmax(0, 1fr)); }
}
@media (max-width: 700px) {
  .fleet-two-column { grid-template-columns: 1fr; }
  .fleet-terminal-line { grid-template-columns: 1fr auto; }
  .terminal-time, .terminal-node, .terminal-command { grid-column: 1 / -1; }
}

.addons-grid { display: grid; grid-template-columns: repeat(auto-fit, minmax(230px, 1fr)); gap: 12px; margin-top: 12px; }
.addon-card { border: 1px solid var(--border-subtle); border-radius: 12px; padding: 14px; background: var(--surface-raised, #fff); }
.addon-card-head { display: flex; align-items: center; justify-content: space-between; gap: 8px; margin-bottom: 6px; }
.addon-card p { margin: 0; color: var(--text-muted); font-size: 12px; line-height: 1.55; }
</style>
