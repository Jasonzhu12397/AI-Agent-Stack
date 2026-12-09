<script setup lang="ts">
import { computed, onUnmounted, ref, watch } from "vue";
import { ElMessage } from "element-plus";
import {
  createClusterDeployment,
  getAgentNodes,
  getClusterDeployDefaults,
  getClusterDeploymentProgress,
  getClusterDeployments,
  getFleetMachines,
  getOsImages,
  parseInfraNetworkLld,
  getProjectAgentCommands,
  saveInfraNetworkProfile,
  SUPPORTED_KUBERNETES_VERSIONS,
  type AgentCommand,
  type AgentNode,
  type ClusterDeployment,
  type ClusterDeploymentProgress,
  type BuiltOsImage,
  type FleetMachine,
  type InfraNetworkProfile,
} from "../services/api";
import { t } from "../i18n";

const props = defineProps<{
  visible: boolean;
  tenantId: string;
  projectId: string;
}>();

const emit = defineEmits<{
  "update:visible": [value: boolean];
  created: [deployment: ClusterDeployment];
}>();

const step = ref(0);
const loading = ref(false);
const lldBusy = ref(false);
const lldOpen = ref(false);
const lldText = ref("");
const lldBase64 = ref("");
const lldFormat = ref<"auto" | "json" | "yaml" | "csv" | "xlsx">("auto");
const kubeOvnTunnel = ref<"geneve" | "vxlan">("geneve");
const lldInput = ref<HTMLInputElement | null>(null);
const osImages = ref<BuiltOsImage[]>([]);
const imageUrl = ref("");
const creating = ref(false);
const error = ref("");
const createdDeployment = ref<ClusterDeployment | null>(null);
const nodes = ref<AgentNode[]>([]);
const machines = ref<FleetMachine[]>([]);
const profile = ref<InfraNetworkProfile>({ networks: [] });
const recentCommands = ref<AgentCommand[]>([]);
const serverProgress = ref<ClusterDeploymentProgress | null>(null);
let pollTimer: number | undefined;

const clusterName = ref("");
const kubernetesVersion = ref("v1.36");
const controlPlaneReplicas = ref(3);
const workerReplicas = ref(1);
const ephNodeId = ref("");
const ntpUpstream = ref("");
const ntpInternal = ref("");
const ironicEnabled = ref(false);
const ironicCredentialsName = ref("ironic-auth");
const ironicVersion = ref("");
const ironicImage = ref("");
const ironicRamdiskImage = ref("");
const ironicKeepalivedImage = ref("");
const ironicInterface = ref("");
const ironicAddress = ref("");
const advancedOpen = ref(false);

const onlineEphNodes = computed(() =>
  nodes.value.filter((node) => node.node_type === "eph_node" && node.status === "online"),
);
const bmhMachines = computed(() => machines.value.filter((machine) => Boolean(machine.machine_id)));
const readyBmhCount = computed(() => bmhMachines.value.filter((machine) => machine.bmc_configured).length);
const requiredMachines = computed(() => controlPlaneReplicas.value + workerReplicas.value);
const spareMachines = computed(() => Math.max(0, readyBmhCount.value - requiredMachines.value));
const networkNetworks = computed(() => profile.value.networks ?? []);
const hasProvisioningNetwork = computed(() =>
  networkNetworks.value.some(
    (network) =>
      network.role === "provisioning" && network.enabled !== false && Boolean(network.cidr),
  ),
);
const hasControlNetwork = computed(() =>
  networkNetworks.value.some(
    (network) => network.role === "control" && network.enabled !== false && Boolean(network.cidr),
  ),
);
const profileReady = computed(() => hasProvisioningNetwork.value && hasControlNetwork.value);
const workerNetworks = computed(() =>
  [...new Set(
    networkNetworks.value
      .filter(
        (network) =>
          network.enabled !== false &&
          Boolean(network.cidr) &&
          ["control", "data", "storage-internal", "storage-external"].includes(network.role),
      )
      .map((network) => String(network.cidr)),
  )],
);
const selectedEph = computed(() => onlineEphNodes.value.find((node) => node.id === ephNodeId.value) ?? null);
const clusterNameValid = computed(() => /^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$/.test(clusterName.value.trim()));
const fleetEnough = computed(() => readyBmhCount.value >= requiredMachines.value);
const ntpReady = computed(() => Boolean(ntpUpstream.value.trim() && ntpInternal.value.trim()));
const ironicReady = computed(() =>
  !ironicEnabled.value ||
  Boolean(
    ironicCredentialsName.value.trim() &&
      ironicVersion.value.trim() &&
      ironicImage.value.trim() &&
      ironicRamdiskImage.value.trim() &&
      ironicKeepalivedImage.value.trim() &&
      ironicInterface.value.trim() &&
      ironicAddress.value.trim(),
  ),
);

const imageReady = computed(() => {
  const value = imageUrl.value.trim();
  try {
    const parsed = new URL(value);
    return (parsed.protocol === "http:" || parsed.protocol === "https:") && Boolean(parsed.hostname);
  } catch {
    return false;
  }
});
const step0Ready = computed(
  () =>
    clusterNameValid.value &&
    kubernetesVersion.value.trim() &&
    controlPlaneReplicas.value > 0 &&
    imageReady.value,
);
const step1Ready = computed(
  () => Boolean(ephNodeId.value) && profileReady.value && ntpReady.value && ironicReady.value,
);
const step2Ready = computed(() => Boolean(ephNodeId.value) && fleetEnough.value);

const steps = [
  { title: "Cluster", caption: "Name, version and capacity" },
  { title: "Infrastructure", caption: "Agent, network and time source" },
  { title: "Nodes", caption: "Verify the bare-metal fleet" },
  { title: "Review", caption: "Create and watch the eight stages" },
];

const lifecycleStages: Array<{ title: string; actions: string[] }> = [
  { title: "Environment preflight", actions: ["eph.preflight"] },
  { title: "EPH single-node ready", actions: ["eph.controlstack.apply"] },
  { title: "Metal3 / BMH registered", actions: ["eph.metal3.bmh.apply", "eph.metal3.bmh.wait_ready"] },
  { title: "Target control plane ready", actions: ["eph.capi.cluster.apply", "eph.capi.cluster.wait_ready"] },
  {
    title: "Pivot and EPH cleanup",
    actions: ["eph.target.agent.bootstrap", "target.capi.pivot", "target.metal3.verify_ownership", "target.eph.cleanup"],
  },
  {
    title: "Workers provisioned",
    actions: ["target.worker.provision", "target.handoff.evaluate"],
  },
  { title: "Network and addons ready", actions: ["target.network.apply"] },
  { title: "Deployment complete", actions: [] },
];

const actionOrder = lifecycleStages.flatMap((stage) => stage.actions);
const deploymentCommands = computed(() => {
  if (!createdDeployment.value) return [];
  return recentCommands.value.filter((command) => command.deployment_id === createdDeployment.value?.id);
});
const isCompleted = computed(() => {
  if (serverProgress.value) return serverProgress.value.completed;
  const status = createdDeployment.value?.status?.toLowerCase() ?? "";
  if (["ready", "completed", "succeeded", "active"].includes(status)) return true;
  const commands = deploymentCommands.value;
  const network = commands
    .filter((command) => command.command_type === "target.network.apply" && command.status === "succeeded")
    .sort((left, right) => (right.finished_at ?? right.created_at).localeCompare(left.finished_at ?? left.created_at))[0];
  if (!network) return false;
  const networkAt = network.finished_at ?? network.created_at;
  return commands.some(
    (command) =>
      command.command_type === "target.handoff.evaluate" &&
      command.status === "succeeded" &&
      (command.finished_at ?? command.created_at) > networkAt,
  );
});
const networkStageDone = computed(() =>
  deploymentCommands.value.some(
    (command) => command.command_type === "target.network.apply" && command.status === "succeeded",
  ),
);
const isFailed = computed(() => {
  if (serverProgress.value) return serverProgress.value.status === "failed";
  const status = createdDeployment.value?.status?.toLowerCase() ?? "";
  return ["failed", "error"].includes(status) || Boolean(createdDeployment.value?.error);
});
const lifecycle = computed(() => {
  if (serverProgress.value && serverProgress.value.stages.length === lifecycleStages.length) {
    return lifecycleStages.map((stage, index) => ({
      ...stage,
      status: serverProgress.value?.stages[index]?.status ?? "queued",
    }));
  }
  return lifecycleStages.map((stage, index) => {
    if (isCompleted.value) return { ...stage, status: "succeeded" };
    if (isFailed.value) {
      const failedIndex = Math.max(
        0,
        ...deploymentCommands.value
          .filter((command) => command.status === "failed")
          .map((command) => actionOrder.indexOf(command.command_type)),
      );
      return { ...stage, status: index <= failedIndex ? "failed" : "queued" };
    }
    const commands = deploymentCommands.value.filter((command) => stage.actions.includes(command.command_type));
    if (commands.some((command) => command.status === "failed")) return { ...stage, status: "failed" };
    if (commands.some((command) => ["queued", "running", "waiting_approval"].includes(command.status))) {
      return { ...stage, status: "running" };
    }
    if (stage.actions.length && stage.actions.every((action) => commands.some((command) => command.command_type === action && command.status === "succeeded"))) {
      return { ...stage, status: "succeeded" };
    }
    if (commands.some((command) => command.status === "succeeded")) return { ...stage, status: "running" };
    if (index === lifecycleStages.length - 1 && networkStageDone.value) {
      return { ...stage, status: "running" };
    }
    return { ...stage, status: "queued" };
  });
});
const progressPercent = computed(() => {
  if (serverProgress.value) return serverProgress.value.percent;
  if (isCompleted.value) return 100;
  const succeeded = lifecycle.value.filter((stage) => stage.status === "succeeded").length;
  return Math.round((succeeded / lifecycleStages.length) * 100);
});

function reset(): void {
  step.value = 0;
  error.value = "";
  createdDeployment.value = null;
  recentCommands.value = [];
  serverProgress.value = null;
  const stamp = new Date().toISOString().replace(/[-:TZ.]/g, "").slice(0, 12);
  clusterName.value = `metal3-${stamp}`;
  kubernetesVersion.value = SUPPORTED_KUBERNETES_VERSIONS.at(-1) ?? "v1.36";
  controlPlaneReplicas.value = 3;
  workerReplicas.value = 1;
  ephNodeId.value = "";
  ntpUpstream.value = "";
  ntpInternal.value = "";
  ironicEnabled.value = false;
  ironicCredentialsName.value = "ironic-auth";
  ironicVersion.value = "";
  ironicImage.value = "";
  ironicRamdiskImage.value = "";
  ironicKeepalivedImage.value = "";
  ironicInterface.value = "";
  ironicAddress.value = "";
  advancedOpen.value = false;
}

async function applyImportedNetwork(
  parsed: Awaited<ReturnType<typeof parseInfraNetworkLld>>,
): Promise<void> {
  if (!parsed.profile.networks?.length) {
    throw new Error(t("The imported profile did not contain any usable network."));
  }
  await saveInfraNetworkProfile(props.tenantId, props.projectId, parsed.profile);
  await load();
  const warning = parsed.warnings.length ? ` ${parsed.warnings.join(", ")}` : "";
  ElMessage.success(
    (parsed.source === "default"
      ? t("System default VLAN network profile saved. Review the default NIC names before creating the cluster.")
      : t("LLD network profile saved. Deployment will use the imported VLANs and IP pools.")) + warning,
  );
}

async function useDefaultNetwork(): Promise<void> {
  lldBusy.value = true;
  try {
    const parsed = await parseInfraNetworkLld(props.tenantId, props.projectId, { mode: "default" });
    await applyImportedNetwork(parsed);
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : t("Unable to apply the system default network.");
  } finally {
    lldBusy.value = false;
  }
}

async function importLld(): Promise<void> {
  if (lldFormat.value === "xlsx") {
    if (!lldBase64.value) {
      error.value = t("Choose an XLSX workbook before importing.");
      return;
    }
  } else if (!lldText.value.trim()) {
    error.value = t("Paste or choose an LLD file before importing.");
    return;
  }
  lldBusy.value = true;
  try {
    const parsed = await parseInfraNetworkLld(
      props.tenantId,
      props.projectId,
      lldFormat.value === "xlsx"
        ? {
            mode: "lld",
            format: "xlsx",
            content_base64: lldBase64.value,
          }
        : {
            mode: "lld",
            content: lldText.value,
            format: lldFormat.value,
          },
    );
    await applyImportedNetwork(parsed);
    lldOpen.value = false;
    lldText.value = "";
    lldBase64.value = "";
    lldFormat.value = "auto";
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : t("Unable to import the LLD network profile.");
  } finally {
    lldBusy.value = false;
  }
}

function readFileAsBase64(file: File): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => {
      const result = String(reader.result ?? "");
      resolve(result.includes(",") ? result.slice(result.indexOf(",") + 1) : result);
    };
    reader.onerror = () => reject(reader.error ?? new Error("Unable to read the LLD file."));
    reader.readAsDataURL(file);
  });
}

async function chooseLldFile(event: Event): Promise<void> {
  const input = event.target as HTMLInputElement;
  const file = input.files?.[0];
  if (!file) return;
  const lower = file.name.toLowerCase();
  lldText.value = "";
  lldBase64.value = "";
  if (lower.endsWith(".xlsx")) {
    lldFormat.value = "xlsx";
    lldBase64.value = await readFileAsBase64(file);
  } else {
    lldFormat.value = lower.endsWith(".json")
      ? "json"
      : lower.endsWith(".csv")
        ? "csv"
        : lower.endsWith(".yaml") || lower.endsWith(".yml")
          ? "yaml"
          : "auto";
    lldText.value = await file.text();
  }
  input.value = "";
  lldOpen.value = true;
}

async function load(): Promise<void> {
  if (!props.tenantId || !props.projectId) return;
  loading.value = true;
  error.value = "";
  try {
    const [nodePage, machinePage, defaults, commandPage, imagePage] = await Promise.all([
      getAgentNodes(props.tenantId, props.projectId),
      getFleetMachines(props.tenantId, props.projectId, { limit: 500 }),
      getClusterDeployDefaults(props.tenantId, props.projectId),
      getProjectAgentCommands(props.tenantId, props.projectId, { limit: 100 }),
      getOsImages(props.tenantId, props.projectId),
    ]);
    nodes.value = nodePage.results;
    machines.value = machinePage.results;
    osImages.value = imagePage.results;
    if (!imageReady.value && osImages.value.length) {
      imageUrl.value = osImages.value[0].image_url;
    }
    profile.value = "networks" in defaults.network_profile
      ? (defaults.network_profile as InfraNetworkProfile)
      : { networks: [] };
    const latestNtp = defaults.latest.ntp ?? {};
    const latestIronic = defaults.latest.ironic;
    const latestNetwork = defaults.latest.infra_network_profile;
    if (!profile.value.networks?.length && latestNetwork?.networks && Array.isArray(latestNetwork.networks)) {
      profile.value = { networks: latestNetwork.networks as InfraNetworkProfile["networks"], dns_servers: latestNetwork.dns_servers as string[] | undefined };
    }
    const upstream = latestNtp.control_plane_upstream_sources;
    const internal = latestNtp.worker_ironic_sources;
    if (Array.isArray(upstream) && typeof upstream[0] === "string") ntpUpstream.value = upstream[0];
    if (Array.isArray(internal) && typeof internal[0] === "string") ntpInternal.value = internal[0];
    if (latestIronic) {
      ironicEnabled.value = true;
      ironicCredentialsName.value = String(latestIronic.api_credentials_name ?? "ironic-auth");
      ironicVersion.value = String(latestIronic.version ?? "");
      const images = latestIronic.images && typeof latestIronic.images === "object"
        ? latestIronic.images as Record<string, unknown>
        : {};
      ironicImage.value = String(images.ironic ?? "");
      ironicRamdiskImage.value = String(images.deploy_ramdisk_downloader ?? "");
      ironicKeepalivedImage.value = String(images.keepalived ?? "");
      const networking = latestIronic.networking && typeof latestIronic.networking === "object"
        ? latestIronic.networking as Record<string, unknown>
        : {};
      ironicInterface.value = String(networking.interface ?? "");
      ironicAddress.value = String(networking.ip_address ?? "");
    }
    ephNodeId.value = onlineEphNodes.value[0]?.id ?? "";
    workerReplicas.value = Math.max(0, Math.min(workerReplicas.value, spareMachines.value));
    recentCommands.value = commandPage.results;
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : t("Unable to load deployment defaults.");
  } finally {
    loading.value = false;
  }
}

function close(): void {
  emit("update:visible", false);
}

function next(): void {
  if (step.value === 0 && !step0Ready.value) {
    error.value = t("Enter a valid cluster name, Kubernetes version, target OS image and control-plane count.");
    return;
  }
  if (step.value === 1 && !step1Ready.value) {
    error.value = t("Select an online EPH Agent, a network profile, NTP sources and complete the Ironic workload if enabled.");
    return;
  }
  if (step.value === 2 && !step2Ready.value) {
    error.value = t("The fleet does not have enough BMH records for the requested roles.");
    return;
  }
  error.value = "";
  step.value = Math.min(3, step.value + 1);
}

function back(): void {
  error.value = "";
  step.value = Math.max(0, step.value - 1);
}

function specPayload(): Record<string, unknown> {
  const spec: Record<string, unknown> = {
    cluster_name: clusterName.value.trim(),
    kubernetes_version: kubernetesVersion.value.trim(),
    image_url: imageUrl.value.trim(),
    control_plane_replicas: controlPlaneReplicas.value,
    worker_replicas: workerReplicas.value,
  };
  if (profile.value.networks.length) {
    spec.infra_network_profile = {
      networks: profile.value.networks,
      dns_servers: profile.value.dns_servers ?? [],
    };
  }
  spec.ntp = {
    control_plane_upstream_sources: [ntpUpstream.value.trim()],
    worker_ironic_sources: [ntpInternal.value.trim()],
    worker_networks: workerNetworks.value,
    kube_ovn: {
      enabled: true,
      tunnel_type: kubeOvnTunnel.value,
    },
  };
  if (ironicEnabled.value) {
    spec.ironic = {
      api_credentials_name: ironicCredentialsName.value.trim(),
      version: ironicVersion.value.trim(),
      images: {
        ironic: ironicImage.value.trim(),
        deploy_ramdisk_downloader: ironicRamdiskImage.value.trim(),
        keepalived: ironicKeepalivedImage.value.trim(),
      },
      networking: {
        interface: ironicInterface.value.trim(),
        ip_address: ironicAddress.value.trim(),
      },
    };
  }
  return spec;
}

async function create(): Promise<void> {
  if (!selectedEph.value) {
    error.value = t("Select an online EPH Agent.");
    return;
  }
  creating.value = true;
  error.value = "";
  try {
    const deployment = await createClusterDeployment(
      props.tenantId,
      props.projectId,
      selectedEph.value.id,
      specPayload(),
    );
    createdDeployment.value = deployment;
    emit("created", deployment);
    ElMessage.success(t("Cluster deployment queued. Cloud Control will advance the eight stages automatically."));
    await refreshProgress();
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : t("Unable to create the cluster deployment.");
  } finally {
    creating.value = false;
  }
}

async function refreshProgress(): Promise<void> {
  if (!createdDeployment.value || !props.tenantId || !props.projectId) return;
  try {
    const [deploymentPage, progress] = await Promise.all([
      getClusterDeployments(props.tenantId, props.projectId),
      getClusterDeploymentProgress(createdDeployment.value.id),
    ]);
    createdDeployment.value = deploymentPage.results.find((item) => item.id === createdDeployment.value?.id) ?? createdDeployment.value;
    serverProgress.value = progress;
    recentCommands.value = progress.stages.flatMap((stage) => stage.commands);
  } catch {
    // Keep the last known state; the next poll can recover.
  }
}

function stageType(status: string): "success" | "warning" | "danger" | "info" {
  if (status === "succeeded") return "success";
  if (status === "running") return "warning";
  if (status === "failed") return "danger";
  return "info";
}

watch(
  () => props.visible,
  (visible) => {
    if (!visible) {
      if (pollTimer) window.clearInterval(pollTimer);
      pollTimer = undefined;
      return;
    }
    reset();
    void load();
    pollTimer = window.setInterval(() => void refreshProgress(), 10000);
  },
);
onUnmounted(() => {
  if (pollTimer) window.clearInterval(pollTimer);
});
</script>

<template>
  <el-dialog
    :model-value="visible"
    width="900px"
    top="6vh"
    destroy-on-close
    class="cluster-wizard-dialog"
    @update:model-value="emit('update:visible', $event)"
  >
    <template #header>
      <div class="wizard-head">
        <div>
          <p class="eyebrow">METAL3 ONE-CLICK DEPLOY</p>
          <h2>{{ t("Deploy a bare-metal cluster") }}</h2>
        </div>
        <span class="wizard-badge">Ubuntu 24.04 LTS · {{ kubernetesVersion || "Kubernetes" }}</span>
      </div>
    </template>

    <el-alert v-if="error" :title="error" type="error" show-icon closable @close="error = ''" />

    <template v-if="!createdDeployment">
      <div class="wizard-steps">
        <div
          v-for="(item, index) in steps"
          :key="item.title"
          class="wizard-step"
          :class="{ active: step === index, done: step > index }"
        >
          <span class="wizard-step-number">{{ step > index ? "✓" : index + 1 }}</span>
          <strong>{{ t(item.title) }}</strong>
          <small>{{ t(item.caption) }}</small>
        </div>
      </div>

      <div v-if="loading" class="wizard-loading">{{ t("Loading project defaults…") }}</div>

      <section v-else-if="step === 0" class="wizard-body">
        <div class="wizard-section-head">
          <h3>{{ t("Cluster basics") }}</h3>
          <p>{{ t("Only the name and capacity are required. Everything else is derived or safely defaulted.") }}</p>
        </div>
        <div class="wizard-grid">
          <label>{{ t("Cluster name") }}
            <el-input v-model="clusterName" placeholder="metal3-lab" />
            <small v-if="!clusterNameValid">{{ t("Use lowercase letters, digits and hyphens.") }}</small>
          </label>
          <label>{{ t("Kubernetes version") }}
            <el-select v-model="kubernetesVersion" style="width: 100%">
              <el-option v-for="version in SUPPORTED_KUBERNETES_VERSIONS" :key="version" :label="version" :value="version" />
            </el-select>
          </label>
          <label>{{ t("Target OS image") }}
            <el-select
              v-model="imageUrl"
              filterable
              allow-create
              default-first-option
              style="width: 100%"
              :placeholder="t('Select a built image or paste its published http/https URL')"
            >
              <el-option
                v-for="image in osImages"
                :key="image.command_id"
                :label="`${image.profile} · ${image.image_url}`"
                :value="image.image_url"
              />
            </el-select>
            <small v-if="!imageReady">{{ t("A published target OS image URL is required. Build it in Image Management or paste the URL.") }}</small>
          </label>
          <label>{{ t("Control-plane nodes") }}
            <el-select v-model="controlPlaneReplicas" style="width: 100%">
              <el-option v-for="count in [1, 3, 5, 7]" :key="count" :label="String(count)" :value="count" />
            </el-select>
          </label>
          <label>{{ t("Worker nodes") }}
            <el-input-number v-model="workerReplicas" :min="0" :max="1000" style="width: 100%" />
          </label>
        </div>
        <div class="wizard-note">
          <span class="note-mark">i</span>
          <div>
            <strong>{{ t("Fixed platform baseline") }}</strong>
            <p>{{ t("Ubuntu 24.04 LTS, containerd, kubeadm, Calico, Multus, Metal3, CAPI and Ironic. Windows and SUSE profiles are not offered.") }}</p>
          </div>
        </div>
      </section>

      <section v-else-if="step === 1" class="wizard-body">
        <div class="wizard-section-head">
          <h3>{{ t("Infrastructure defaults") }}</h3>
          <p>{{ t("The wizard reuses the project network and the last successful deployment's time and Ironic settings.") }}</p>
        </div>
        <div class="wizard-grid">
          <label>{{ t("EPH bootstrap Agent") }}
            <el-select v-model="ephNodeId" :placeholder="t('Online EPH Agent')" style="width: 100%">
              <el-option
                v-for="node in onlineEphNodes"
                :key="node.id"
                :label="`${node.name} · ${node.cluster_name || 'ready'}`"
                :value="node.id"
              />
            </el-select>
            <small v-if="!onlineEphNodes.length">{{ t("No online EPH Agent. Enroll and start one first.") }}</small>
          </label>
          <label>{{ t("Control-plane NTP upstream") }}
            <el-input v-model="ntpUpstream" placeholder="10.0.0.10" />
          </label>
          <label>{{ t("Worker / Ironic internal NTP") }}
            <el-input v-model="ntpInternal" placeholder="10.0.60.10" />
          </label>
        </div>

        <div class="wizard-profile">
          <div class="wizard-profile-head">
            <strong>{{ t("Network profile") }}</strong>
            <el-tag :type="profileReady ? 'success' : 'danger'" effect="plain">
              {{ profileReady ? t("Ready") : t("Incomplete") }}
            </el-tag>
          </div>
          <ul v-if="networkNetworks.length" class="wizard-network-list">
            <li v-for="network in networkNetworks" :key="`${network.name}-${network.role}`">
              <span>{{ network.name }}</span>
              <el-tag size="small" effect="plain">{{ network.role }}</el-tag>
              <code>{{ network.cidr || t("no CIDR") }}</code>
            </li>
          </ul>
          <p v-else>{{ t("No saved project network profile. Save a control and provisioning network first.") }}</p>
          <p v-if="networkNetworks.length && !profileReady" class="wizard-blocked">
            {{ t("A control network and a provisioning network with CIDR are required.") }}
          </p>
          <div class="wizard-network-import">
            <p>{{ t("No LLD saved? Import the site network design, or deploy with the built-in VLAN profile.") }}</p>
            <div class="wizard-import-row">
              <input
                ref="lldInput"
                class="wizard-file-input"
                type="file"
                accept=".json,.yaml,.yml,.csv,.txt,.xlsx"
                @change="chooseLldFile"
              />
              <el-button size="small" plain :loading="lldBusy" @click="lldInput?.click()">
                {{ t("Import LLD file") }}
              </el-button>
              <el-button size="small" :loading="lldBusy" @click="useDefaultNetwork">
                {{ t("Use system default VLAN network") }}
              </el-button>
              <el-button size="small" text @click="lldOpen = !lldOpen">
                {{ lldOpen ? t("Hide pasted LLD") : t("Paste LLD") }}
              </el-button>
            </div>
            <template v-if="lldOpen">
              <el-select v-model="lldFormat" size="small" style="width: 130px">
                <el-option label="Auto" value="auto" />
                <el-option label="YAML" value="yaml" />
                <el-option label="JSON" value="json" />
                <el-option label="CSV" value="csv" />
                <el-option label="XLSX" value="xlsx" />
              </el-select>
              <p v-if="lldFormat === 'xlsx'" class="wizard-footnote">
                {{ t("The workbook is parsed on the server; cover sheets and title rows above the network header are skipped.") }}
              </p>
              <el-input
                v-else
                v-model="lldText"
                type="textarea"
                :rows="5"
                :placeholder="t('Paste the LLD network section here (YAML, JSON or CSV).')"
              />
              <el-button size="small" type="primary" :loading="lldBusy" @click="importLld">
                {{ t("Import and save LLD") }}
              </el-button>
            </template>
          </div>
          <label class="wizard-overlay-select">
            {{ t("Kube-OVN overlay tunnel") }}
            <el-select v-model="kubeOvnTunnel" size="small">
              <el-option label="Geneve" value="geneve" />
              <el-option label="VXLAN" value="vxlan" />
            </el-select>
          </label>
          <p class="wizard-footnote">
            {{ t("VXLAN carries KubeVirt VM subnets over the node underlay; Geneve remains the default for larger VPC counts.") }}
          </p>
        </div>

        <div class="wizard-advanced">
          <el-switch v-model="advancedOpen" :active-text="t('Advanced: Ironic workload')" />
          <div v-if="advancedOpen" class="wizard-grid wizard-advanced-grid">
            <el-switch v-model="ironicEnabled" :active-text="t('Configure the Ironic workload CR')" />
            <label>{{ t("API credentials Secret") }}<el-input v-model="ironicCredentialsName" /></label>
            <label>{{ t("Ironic version") }}<el-input v-model="ironicVersion" placeholder="31.0" /></label>
            <label>{{ t("Ironic image") }}<el-input v-model="ironicImage" placeholder="registry.local/metal3-io/ironic" /></label>
            <label>{{ t("Deploy ramdisk downloader image") }}<el-input v-model="ironicRamdiskImage" /></label>
            <label>{{ t("Keepalived image") }}<el-input v-model="ironicKeepalivedImage" /></label>
            <label>{{ t("Provisioning interface") }}<el-input v-model="ironicInterface" /></label>
            <label>{{ t("Provisioning IP") }}<el-input v-model="ironicAddress" /></label>
          </div>
          <p v-if="ironicEnabled && !ironicReady" class="wizard-blocked">
            {{ t("Complete every Ironic field or disable the workload override.") }}
          </p>
        </div>
      </section>

      <section v-else-if="step === 2" class="wizard-body">
        <div class="wizard-section-head">
          <h3>{{ t("Bare-metal fleet") }}</h3>
          <p>{{ t("The platform binds BMH records automatically; this step confirms there are enough machines for the requested roles.") }}</p>
        </div>
        <div class="wizard-counters">
          <article><span>{{ t("BMH records") }}</span><strong>{{ readyBmhCount }}</strong><small>{{ bmhMachines.length }} {{ t("in inventory") }}</small></article>
          <article><span>{{ t("Required") }}</span><strong>{{ requiredMachines }}</strong><small>{{ controlPlaneReplicas }} {{ t("control plane") }} + {{ workerReplicas }} {{ t("workers") }}</small></article>
          <article><span>{{ t("Reserve") }}</span><strong>{{ spareMachines }}</strong><small>{{ t("remain unassigned") }}</small></article>
        </div>
        <el-table :data="bmhMachines.slice(0, 12)" size="small" max-height="260">
          <el-table-column prop="name" :label="t('Node')" min-width="140" />
          <el-table-column prop="bmh_name" :label="t('BMH')" min-width="160" />
          <el-table-column prop="bmc_host" :label="t('BMC')" min-width="150" />
          <el-table-column :label="t('BMC credential')" width="130">
            <template #default="{ row }">
              <el-tag :type="row.bmc_configured ? 'success' : 'danger'" size="small">
                {{ row.bmc_configured ? t("configured") : t("missing") }}
              </el-tag>
            </template>
          </el-table-column>
        </el-table>
        <p v-if="!fleetEnough" class="wizard-blocked">
          {{ t("Configure more BMC records before deploying this shape.") }}
        </p>
        <p class="wizard-footnote">
          {{ t("The EPH host is reclaimed as a worker after bootstrap. Final boot-NIC and network eligibility is checked by the API before dispatch.") }}
        </p>
      </section>

      <section v-else class="wizard-body">
        <div class="wizard-section-head">
          <h3>{{ t("Review and deploy") }}</h3>
          <p>{{ t("One action creates the deployment; Cloud Control then dispatches each stage automatically.") }}</p>
        </div>
        <div class="wizard-review">
          <div><span>{{ t("Cluster") }}</span><strong>{{ clusterName }}</strong></div>
          <div><span>{{ t("Kubernetes") }}</span><strong>{{ kubernetesVersion }}</strong></div>
          <div><span>{{ t("Shape") }}</span><strong>{{ controlPlaneReplicas }} + {{ workerReplicas }}</strong></div>
          <div><span>{{ t("EPH Agent") }}</span><strong>{{ selectedEph?.name || t("not selected") }}</strong></div>
          <div><span>{{ t("BMH records") }}</span><strong>{{ readyBmhCount }} / {{ requiredMachines }}</strong></div>
          <div><span>{{ t("NTP") }}</span><strong>{{ ntpUpstream }} → {{ ntpInternal }}</strong></div>
        </div>
        <el-alert
          v-if="ironicEnabled"
          :title="t('The Ironic workload CR will be rendered from the values in the previous step.')"
          type="success"
          show-icon
          :closable="false"
        />
        <el-alert
          v-else
          :title="t('No Ironic workload override is configured. The EPH control-stack preflight will report IRONIC_WORKLOAD_CR_REQUIRED unless the offline bundle already contains the CR.')"
          type="warning"
          show-icon
          :closable="false"
        />
        <div class="wizard-pipeline">
          <strong>{{ t("Automatic eight-stage pipeline") }}</strong>
          <ol>
            <li v-for="stage in lifecycleStages" :key="stage.title">{{ t(stage.title) }}</li>
          </ol>
        </div>
      </section>
    </template>

    <section v-else class="wizard-body wizard-progress">
      <div class="wizard-progress-head">
        <div>
          <p class="eyebrow">{{ t("DEPLOYMENT RUNNING") }}</p>
          <h3>{{ createdDeployment.cluster_name }}</h3>
          <p>{{ createdDeployment.status }} · {{ createdDeployment.eph_node_id }}</p>
        </div>
        <el-progress type="circle" :percentage="progressPercent" :width="86" />
      </div>
      <div class="wizard-timeline">
        <article v-for="(stage, index) in lifecycle" :key="stage.title" class="wizard-stage" :class="stage.status">
          <span class="wizard-stage-index">{{ index + 1 }}</span>
          <div>
            <strong>{{ t(stage.title) }}</strong>
            <small>{{ stage.actions.join(" · ") || t("final attestation") }}</small>
          </div>
          <el-tag :type="stageType(stage.status)" size="small">{{ stage.status }}</el-tag>
        </article>
      </div>
      <p class="wizard-footnote">
        {{ t("Polling every 10 seconds. If an Agent goes offline, the queued stage remains pending and resumes when the Agent reports back.") }}
      </p>
    </section>

    <template #footer>
      <div class="wizard-footer">
        <el-button v-if="!createdDeployment" plain @click="close">{{ t("Cancel") }}</el-button>
        <el-button v-if="!createdDeployment && step > 0" @click="back">{{ t("Back") }}</el-button>
        <el-button
          v-if="!createdDeployment && step < 3"
          type="primary"
          @click="next"
        >{{ t("Next") }}</el-button>
        <el-button
          v-if="!createdDeployment && step === 3"
          type="primary"
          :loading="creating"
          @click="create"
        >{{ t("Create cluster") }}</el-button>
        <el-button v-if="createdDeployment" type="primary" @click="close">{{ t("Done") }}</el-button>
      </div>
    </template>
  </el-dialog>
</template>

<style scoped>
.wizard-head { display: flex; align-items: flex-start; justify-content: space-between; gap: 16px; }
.wizard-head h2 { margin: 2px 0 0; color: #0f172a; font-size: 24px; }
.eyebrow { margin: 0; color: #64748b; font-size: 11px; letter-spacing: .12em; }
.wizard-badge { padding: 6px 10px; border-radius: 999px; background: #eff6ff; color: #1d4ed8; font-size: 12px; white-space: nowrap; }
.wizard-steps { display: grid; grid-template-columns: repeat(4, 1fr); gap: 8px; margin: 16px 0 20px; }
.wizard-step { display: grid; grid-template-columns: 30px 1fr; gap: 2px 8px; padding: 10px; border: 1px solid #dbe4ef; border-radius: 10px; background: #f8fafc; }
.wizard-step.active { border-color: #2563eb; background: #eff6ff; }
.wizard-step.done { border-color: #bbf7d0; background: #f0fdf4; }
.wizard-step-number { grid-row: span 2; display: grid; place-items: center; width: 30px; height: 30px; border-radius: 50%; background: #e2e8f0; color: #334155; font-weight: 700; }
.wizard-step.active .wizard-step-number { background: #2563eb; color: #fff; }
.wizard-step.done .wizard-step-number { background: #16a34a; color: #fff; }
.wizard-step strong { font-size: 13px; color: #0f172a; }
.wizard-step small { font-size: 11px; color: #64748b; }
.wizard-loading { padding: 36px; text-align: center; color: #64748b; }
.wizard-body { min-height: 330px; }
.wizard-section-head h3 { margin: 0 0 4px; color: #0f172a; font-size: 18px; }
.wizard-section-head p { margin: 0 0 16px; color: #64748b; font-size: 13px; }
.wizard-grid { display: grid; grid-template-columns: repeat(2, minmax(0, 1fr)); gap: 14px; }
.wizard-grid label { display: grid; gap: 6px; color: #334155; font-size: 13px; }
.wizard-grid small { color: #b91c1c; }
.wizard-note { display: flex; gap: 10px; margin-top: 18px; padding: 12px; border-radius: 10px; background: #f8fafc; border: 1px solid #e2e8f0; }
.note-mark { display: grid; place-items: center; width: 18px; height: 18px; border-radius: 50%; background: #dbeafe; color: #1d4ed8; font-weight: 700; }
.wizard-note p { margin: 4px 0 0; color: #475569; font-size: 12px; line-height: 1.55; }
.wizard-profile { margin-top: 18px; padding: 14px; border: 1px solid #dbe4ef; border-radius: 12px; }
.wizard-profile-head { display: flex; align-items: center; justify-content: space-between; margin-bottom: 10px; }
.wizard-network-list { display: grid; gap: 7px; margin: 0; padding: 0; list-style: none; }
.wizard-network-list li { display: flex; align-items: center; gap: 8px; font-size: 12px; }
.wizard-network-list span { width: 140px; color: #334155; }
.wizard-network-list code { color: #475569; }
.wizard-profile p { margin: 8px 0 0; color: #64748b; font-size: 12px; }
.wizard-network-import { margin-top: 12px; padding-top: 12px; border-top: 1px dashed #dbe4ef; display: grid; gap: 8px; }
.wizard-network-import p { margin: 0; }
.wizard-import-row { display: flex; flex-wrap: wrap; gap: 8px; }
.wizard-file-input { display: none; }
.wizard-advanced { margin-top: 18px; padding-top: 14px; border-top: 1px dashed #dbe4ef; }
.wizard-advanced-grid { margin-top: 14px; }
.wizard-blocked { color: #b91c1c !important; }
.wizard-counters { display: grid; grid-template-columns: repeat(3, 1fr); gap: 12px; margin-bottom: 16px; }
.wizard-counters article { padding: 12px; border: 1px solid #dbe4ef; border-radius: 10px; }
.wizard-counters span, .wizard-counters small { display: block; color: #64748b; font-size: 11px; }
.wizard-counters strong { display: block; color: #0f172a; font-size: 26px; line-height: 1.3; }
.wizard-footnote { margin-top: 12px; color: #64748b; font-size: 12px; line-height: 1.55; }
.wizard-overlay-select { display: flex; align-items: center; gap: 10px; margin-top: 14px; font-size: 13px; color: #334155; }
.wizard-overlay-select .el-select { width: 130px; }
.wizard-review { display: grid; grid-template-columns: repeat(2, 1fr); gap: 10px; margin-bottom: 16px; }
.wizard-review > div { display: flex; justify-content: space-between; gap: 14px; padding: 10px 12px; border-radius: 9px; background: #f8fafc; }
.wizard-review span { color: #64748b; font-size: 12px; }
.wizard-review strong { color: #0f172a; font-size: 12px; word-break: break-all; text-align: right; }
.wizard-pipeline { margin-top: 16px; padding: 14px; border: 1px solid #dbe4ef; border-radius: 12px; }
.wizard-pipeline ol { display: grid; grid-template-columns: repeat(2, 1fr); gap: 6px 22px; margin: 10px 0 0; padding-left: 20px; color: #475569; font-size: 12px; }
.wizard-progress-head { display: flex; align-items: center; justify-content: space-between; margin-bottom: 18px; }
.wizard-progress-head h3 { margin: 2px 0 4px; font-size: 22px; color: #0f172a; }
.wizard-progress-head p { margin: 0; color: #64748b; font-size: 12px; }
.wizard-timeline { display: grid; gap: 8px; }
.wizard-stage { display: grid; grid-template-columns: 30px 1fr auto; align-items: center; gap: 10px; padding: 10px 12px; border: 1px solid #e2e8f0; border-radius: 10px; background: #fff; }
.wizard-stage.running { border-color: #f59e0b; background: #fffbeb; }
.wizard-stage.succeeded { border-color: #bbf7d0; background: #f0fdf4; }
.wizard-stage.failed { border-color: #fecaca; background: #fef2f2; }
.wizard-stage-index { display: grid; place-items: center; width: 28px; height: 28px; border-radius: 50%; background: #e2e8f0; color: #334155; font-weight: 700; }
.wizard-stage.succeeded .wizard-stage-index { background: #16a34a; color: #fff; }
.wizard-stage.running .wizard-stage-index { background: #f59e0b; color: #fff; }
.wizard-stage.failed .wizard-stage-index { background: #dc2626; color: #fff; }
.wizard-stage strong { display: block; color: #0f172a; font-size: 13px; }
.wizard-stage small { display: block; margin-top: 2px; color: #64748b; font-size: 11px; word-break: break-all; }
.wizard-footer { display: flex; justify-content: flex-end; gap: 8px; }
@media (max-width: 760px) {
  .wizard-steps { grid-template-columns: repeat(2, 1fr); }
  .wizard-grid, .wizard-review, .wizard-counters, .wizard-pipeline ol { grid-template-columns: 1fr; }
}
</style>
