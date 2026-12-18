<script setup lang="ts">
import { t, tf } from "../i18n";
import { computed, onMounted, onUnmounted, ref, watch } from "vue";
import {
  buildIronicWorkload,
  ironicWorkloadConfigured,
  ironicWorkloadTemplate,
} from "../domain/ironicWorkload.ts";
import {
  bmhInventoryVerdict,
  ephPreflightVerdict,
  snapshotWarnings,
} from "../domain/preflightSnapshots.ts";
import {
  approveAgentCommand,
  cancelAgentCommand,
  cancelClusterDeployment,
  createAgentCommand,
  createClusterDeployment,
  ApiError,
  type NetworkReadinessReport,
  enrollAgentNode,
  getAgentCommands,
  getAgentNodes,
  getClusterDeployments,
  getFleetMachines,
  getInfraNetworkProfile,
  parseInfraNetworkLld,
  saveInfraNetworkProfile,
  type PortInventoryReport,
  previewIronicTemplate,
  syncClusterDeploymentEphPreflight,
  syncClusterDeploymentBmhInventory,
  runClusterDeploymentPostflight,
  getProjects,
  getTenants,
  revokeAgentNode,
  type AgentCommand,
  type AgentNode,
  type ClusterDeployment,
  type FleetMachine,
  type InfraNetwork,
  type InfraNetworkProfile,
  type IronicTemplatePreview,
  type Project,
  type Tenant,
} from "../services/api";

const tenants = ref<Tenant[]>([]);
const projects = ref<Project[]>([]);
const nodes = ref<AgentNode[]>([]);
const commands = ref<AgentCommand[]>([]);
const deployments = ref<ClusterDeployment[]>([]);
const ephPreflightSyncing = ref<Record<string, boolean>>({});
const ephPreflightErrors = ref<Record<string, string>>({});
const bmhSyncBusy = ref<Record<string, boolean>>({});
const bmhSyncErrors = ref<Record<string, string>>({});
const ephNetworkAddresses = ref<Record<string, string>>({});
const EPH_ADDRESS_ROLES = [
  "control",
  "provisioning",
  "storage-internal",
  "storage-external",
  "bmc",
] as const;
const selectedTenantId = ref("");
const selectedProjectId = ref("");
const selectedNodeId = ref("");
const nodeName = ref("eph-node-01");
const nodeType = ref<AgentNode["node_type"]>("eph_node");
const clusterName = ref("");
const buildClusterName = ref("");
const buildKubernetesVersion = ref("");
const buildControlPlaneReplicas = ref(3);
const buildWorkerReplicas = ref(3);
const buildNetworkProfile = ref("");
const buildNtpUpstream = ref("");
const buildNtpIronic = ref("");
const infraNetworkProfile = ref<InfraNetworkProfile>({ networks: [] });
const infraNetworkStatus = ref("");
const fleetMachines = ref<FleetMachine[]>([]);
const bondMembers = ref<string[]>([]);
const sriovPci = ref<string[]>([]);
const infraNetworkSaving = ref(false);
const lldBusy = ref(false);
const lldContent = ref("");
const lldBase64 = ref("");
const lldFileName = ref("");
const lldFormat = ref<"auto" | "json" | "yaml" | "csv" | "xlsx">("auto");
const lldInput = ref<HTMLInputElement | null>(null);
const portInventory = ref<PortInventoryReport | null>(null);
const networkDraft = ref({
  name: "",
  role: "control" as InfraNetwork["role"],
  vlan: "",
  mtu: 1500,
  cidr: "",
  gateway: "",
  poolStart: "",
  poolEnd: "",
  prefix: 24,
  interface: "",
  bondName: "bond-control",
  bondInterfaces: "",
  defaultRoute: false,
  pciAddresses: "",
  numVfs: 8,
  dataPlane: "netdevice" as "netdevice" | "vfio-pci",
  hostRoles: ["control_plane", "worker"] as InfraNetwork["host_roles"],
});
const DEFAULT_BOND_BY_ROLE: Partial<Record<InfraNetwork["role"], string>> = {
  control: "bond-control",
  data: "bond-data",
  roce: "bond-roce",
};
// The ports a NIC can be bound to come from what the machines reported after
// their PXE boot: the operator picks a name instead of typing a PCI address, and
// the exact PCI function stays a hardware fact. An empty list means nothing was
// collected yet, so the form still accepts free text.
const collectedNicOptions = computed(() => {
  const options: Array<{ value: string; label: string; mac: string; pci: string }> = [];
  const seen = new Set<string>();
  for (const machine of fleetMachines.value) {
    const nics = (machine.hardware_inventory as { nics?: Array<Record<string, unknown>> }).nics;
    if (!Array.isArray(nics)) continue;
    for (const nic of nics) {
      const name = String(nic?.name ?? "").trim();
      if (!name || seen.has(name)) continue;
      seen.add(name);
      const mac = String(nic?.mac ?? "").trim();
      const pci = String(nic?.pci_address ?? "").trim();
      options.push({
        value: name,
        label: [name, mac, pci].filter(Boolean).join(" · "),
        mac,
        pci,
      });
    }
  }
  return options;
});
const collectedPciOptions = computed(() =>
  [...new Set(collectedNicOptions.value.map((item) => item.pci).filter(Boolean))],
);
const NETWORK_ROLES = [
  { value: "control", label: "Control / management" },
  { value: "data", label: "Data plane" },
  { value: "storage-internal", label: "Ceph internal replication" },
  { value: "storage-external", label: "Ceph external public" },
  { value: "sriov", label: "SR-IOV / DPDK (bond-dpdk when VFIO is enabled)" },
  { value: "roce", label: "RoCEv2 / RDMA (bond-roce)" },
  { value: "provisioning", label: "Metal3 provisioning" },
  { value: "bmc", label: "BMC / out-of-band management" },
  { value: "secondary", label: "Secondary / user-named segment" },
];
const HOST_ROLES = [
  { value: "control_plane", label: "Control plane" },
  { value: "worker", label: "Worker" },
  { value: "storage", label: "Storage" },
];

watch(
  () => networkDraft.value.role,
  (role) => {
    const suggestedBond = role === "sriov"
      ? (networkDraft.value.dataPlane === "vfio-pci" ? "bond-dpdk" : "")
      : DEFAULT_BOND_BY_ROLE[role];
    const currentBond = networkDraft.value.bondName;
    if (!currentBond || [...Object.values(DEFAULT_BOND_BY_ROLE), "bond-dpdk"].includes(currentBond)) {
      networkDraft.value.bondName = suggestedBond ?? "";
    }
    if (role === "bmc") {
      networkDraft.value.hostRoles = [];
    } else if (networkDraft.value.hostRoles.length === 0) {
      networkDraft.value.hostRoles = ["control_plane", "worker"];
    }
  },
);
watch(
  () => networkDraft.value.dataPlane,
  (dataPlane) => {
    if (networkDraft.value.role === "sriov" && (!networkDraft.value.bondName || networkDraft.value.bondName === "bond-dpdk")) {
      networkDraft.value.bondName = dataPlane === "vfio-pci" ? "bond-dpdk" : "";
    }
  },
);
const buildIronicEnabled = ref(false);
const buildIronicCredentialsName = ref("");
const buildIronicVersion = ref("");
const buildIronicImage = ref("");
const buildIronicRamdiskDownloaderImage = ref("");
const buildIronicKeepalivedImage = ref("");
const buildIronicInterface = ref("");
const buildIronicIpAddress = ref("");
const buildIronicHighAvailability = ref(false);
const buildIronicDhcpEnabled = ref(false);
const buildIronicDhcpNetworkCidr = ref("");
const buildIronicDhcpRangeBegin = ref("");
const buildIronicDhcpRangeEnd = ref("");
const buildIronicDhcpGatewayAddress = ref("");
const buildIronicDhcpDnsAddress = ref("");
const buildIronicDhcpServeDns = ref(false);
// The platform renders this template; the UI must not re-derive it locally.
const ironicPreview = ref<IronicTemplatePreview | null>(null);
const ironicPreviewError = ref("");
const provisioningDefaults = computed(() => ({
  interfaceName: ironicPreview.value?.configuration.networking.interface ?? "",
  ipAddress: ironicPreview.value?.configuration.networking.ip_address ?? "",
}));
const ironicTemplate = computed(() =>
  ironicWorkloadTemplate({
    enabled: buildIronicEnabled.value,
    credentialsName: buildIronicCredentialsName.value,
    version: buildIronicVersion.value,
    ironicImage: buildIronicImage.value,
    ramdiskDownloaderImage: buildIronicRamdiskDownloaderImage.value,
    keepalivedImage: buildIronicKeepalivedImage.value,
    interfaceName: buildIronicInterface.value,
    ipAddress: buildIronicIpAddress.value,
    highAvailability: buildIronicHighAvailability.value,
    ...(buildIronicDhcpEnabled.value
      ? {
          dhcpNetworkCidr: buildIronicDhcpNetworkCidr.value,
          dhcpRangeBegin: buildIronicDhcpRangeBegin.value,
          dhcpRangeEnd: buildIronicDhcpRangeEnd.value,
          dhcpGatewayAddress: buildIronicDhcpGatewayAddress.value,
          dhcpDnsAddress: buildIronicDhcpDnsAddress.value,
          dhcpServeDns: buildIronicDhcpServeDns.value,
        }
      : {}),
  }),
);

async function refreshIronicPreview(): Promise<void> {
  ironicPreview.value = null;
  ironicPreviewError.value = "";
  if (!selectedTenantId.value || !selectedProjectId.value) return;
  if (!infraNetworkProfile.value.networks.length) return;
  try {
    ironicPreview.value = await previewIronicTemplate(
      selectedTenantId.value,
      selectedProjectId.value,
      infraNetworkProfile.value,
      ephNetworkAddresses.value,
    );
  } catch (cause) {
    ironicPreviewError.value =
      cause instanceof Error ? cause.message : "Unable to render the Ironic template.";
  }
}

function fillIronicFromProvisioning(): void {
  buildIronicEnabled.value = true;
  if (!buildIronicInterface.value.trim() && provisioningDefaults.value.interfaceName) {
    buildIronicInterface.value = provisioningDefaults.value.interfaceName;
  }
  if (!buildIronicIpAddress.value.trim() && provisioningDefaults.value.ipAddress) {
    buildIronicIpAddress.value = provisioningDefaults.value.ipAddress;
  }
}
const buildStorageEnabled = ref(false);
const buildRookVersion = ref("v1.17.4");
const buildCephImage = ref("quay.io/ceph/ceph:v19.2.2");
const buildStorageInternalName = ref("ceph-cluster-net");
const buildStorageInternalInterface = ref("");
const buildStorageInternalCidr = ref("");
const buildStorageExternalName = ref("ceph-public-net");
const buildStorageExternalInterface = ref("");
const buildStorageExternalCidr = ref("");
const buildStorageNodes = ref(
  '[{"name": "worker-0", "devices": ["/dev/nvme0n1"]}]',
);
const commandType = ref("node.health");
const commandPayload = ref("{}");
const memoryBusy = ref(false);
const memoryQuery = ref("");
const memoryOutcome = ref("");
const memoryStats = ref<Record<string, unknown> | null>(null);
const memoryExperiences = ref<Array<Record<string, unknown>>>([]);
const memoryLessons = ref<Record<string, unknown> | null>(null);
const memoryImportText = ref("");
const memoryImportFileName = ref("");
const memoryImportBusy = ref(false);
const memoryStatus = ref("");
const diagnosisBusy = ref(false);
const diagnosisScript = ref("pre.sh");
const diagnosisErrorCode = ref("");
const diagnosisStderr = ref("");
const diagnosisResult = ref<Record<string, unknown> | null>(null);
const diagnosisStatus = ref("");
const enrollmentToken = ref("");
const enrollmentNodeId = ref("");
const deploymentTargetNodeIds = ref<Record<string, string>>({});
const error = ref("");
const networkReadiness = ref<NetworkReadinessReport | null>(null);
const info = ref("");
const loading = ref(false);
const submitting = ref(false);
let refreshTimer: number | undefined;

const internalNodes = computed(() =>
  nodes.value.filter((node) => node.labels?.source !== "external"),
);
const availableTargetNodes = computed(() =>
  internalNodes.value.filter((node) => node.node_type === "target_cluster" && node.status === "online"),
);
const selectedNode = computed(
  () => internalNodes.value.find((node) => node.id === selectedNodeId.value) ?? null,
);
const availableCommands = computed(() => {
  if (selectedNode.value?.node_type === "target_cluster") {
    return [
      "node.health",
      "cluster.health",
      "cluster.network.inspect",
      "cluster.observe",
      "cluster.diagnose",
      "cluster.postflight",
      "k8s.resource.read",
    ];
  }
  return [
    "node.health",
    "host.preflight",
    "cluster.health",
    "cluster.observe",
    "cluster.diagnose",
    "cluster.postflight",
    "cluster.network.inspect",
    "cluster.manifest.validate",
    "cluster.plan",
    "capi.cluster.observe",
    "metal3.host.inspect",
    "k8s.resource.read",
  ];
});

function defaultPayload(type: string): string {
  const values: Record<string, Record<string, unknown>> = {
    "node.health": {},
    "host.preflight": {},
    "cluster.health": {},
    "cluster.network.inspect": {},
    "cluster.observe": {},
    "cluster.diagnose": { namespace: "default" },
    "cluster.postflight": {},
    "k8s.resource.read": { resource: "nodes" },
    "capi.cluster.observe": {},
    "metal3.host.inspect": {},
    "cluster.manifest.validate": {
      manifests: [
        {
          apiVersion: "cluster.x-k8s.io/v1beta1",
          kind: "Cluster",
          metadata: { name: "edge-lab", namespace: "default" },
          spec: {},
        },
      ],
    },
    "cluster.plan": {
      cluster_name: "edge-lab",
      control_plane_count: 1,
      worker_replicas: 0,
      fleet: [
        {
          name: "master-0",
          machine_id: "00000000-0000-0000-0000-000000000001",
          project_id: "00000000-0000-0000-0000-000000000000",
          bmc_address: "10.0.0.11",
          boot_mac: "aa:bb:cc:dd:ee:01",
          secret_ref: "vault/bmc/rack-1",
          cpu_cores: 24,
          ram_mib: 65536,
          disk_gib: 480,
          identity_status: "verified",
        },
      ],
    },
    "cluster.provision": {
      cluster_spec: {
        cluster_name: "edge-lab",
        kubernetes_version: "v1.32.2",
        control_plane_replicas: 3,
        worker_replicas: 4,
      },
    },
    "target-agent.bootstrap": { target_cluster_name: "edge-lab" },
  };
  return JSON.stringify(values[type] ?? {}, null, 2);
}

async function loadTenants(): Promise<void> {
  loading.value = true;
  try {
    const response = await getTenants();
    tenants.value = response.results;
    if (!selectedTenantId.value && tenants.value.length) {
      selectedTenantId.value = tenants.value[0].id;
    }
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Unable to load tenants.";
  } finally {
    loading.value = false;
  }
}

async function loadProjects(tenantId: string): Promise<void> {
  projects.value = [];
  nodes.value = [];
  commands.value = [];
  selectedProjectId.value = "";
  selectedNodeId.value = "";
  if (!tenantId) return;
  try {
    const response = await getProjects(tenantId);
    projects.value = response.results;
    if (projects.value.length) selectedProjectId.value = projects.value[0].id;
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Unable to load projects.";
  }
}

async function loadNodes(): Promise<void> {
  if (!selectedTenantId.value || !selectedProjectId.value) {
    nodes.value = [];
    commands.value = [];
    deployments.value = [];
    return;
  }
  try {
    const response = await getAgentNodes(selectedTenantId.value, selectedProjectId.value);
    nodes.value = response.results;
    const internal = nodes.value.filter((node) => node.labels?.source !== "external");
    if (!internal.some((node) => node.id === selectedNodeId.value)) {
      selectedNodeId.value = internal[0]?.id ?? "";
    }
    await loadDeployments();
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Unable to load node agents.";
  }
}

async function loadFleetMachines(): Promise<void> {
  if (!selectedTenantId.value || !selectedProjectId.value) return;
  try {
    const response = await getFleetMachines(selectedTenantId.value, selectedProjectId.value);
    fleetMachines.value = response.results ?? [];
  } catch {
    // The port pickers fall back to free text; a failed read must not block the
    // network profile itself.
    fleetMachines.value = [];
  }
}

async function loadInfraNetworks(): Promise<void> {
  if (!selectedTenantId.value || !selectedProjectId.value) return;
  try {
    const response = await getInfraNetworkProfile(
      selectedTenantId.value,
      selectedProjectId.value,
    );
    const profile = response.profile;
    if ("networks" in profile && Array.isArray(profile.networks)) {
      infraNetworkProfile.value = {
        networks: profile.networks,
        dns_servers: profile.dns_servers ?? [],
      };
    } else {
      infraNetworkProfile.value = { networks: [] };
    }
    void refreshIronicPreview();
  } catch (cause) {
    infraNetworkStatus.value =
      cause instanceof Error ? cause.message : "Unable to load infrastructure networks.";
  }
}

function addInfraNetwork(): void {
  infraNetworkStatus.value = "";
  const draft = networkDraft.value;
  if (!draft.name.trim()) {
    infraNetworkStatus.value = t("Network name is required.");
    return;
  }
  if (!draft.cidr.trim() && draft.role !== "sriov") {
    infraNetworkStatus.value = t("A CIDR is required for this network role.");
    return;
  }
  const declaresVlan = Boolean(draft.vlan);
  if (!draft.interface.trim() && !draft.bondName.trim() && !declaresVlan) {
    infraNetworkStatus.value =
      t("Provide a NIC interface or a bond definition (a VLAN may inherit its base link).");
    return;
  }
  if (draft.defaultRoute && !draft.gateway.trim()) {
    infraNetworkStatus.value = t("A default-route network needs a gateway.");
    return;
  }
  const network: InfraNetwork = {
    name: draft.name.trim(),
    role: draft.role,
    enabled: true,
    vlan: draft.vlan ? Number(draft.vlan) : null,
    mtu: draft.mtu,
    cidr: draft.cidr.trim() || null,
    gateway_ipv4: draft.gateway.trim() || null,
    default_route: draft.defaultRoute,
    host_roles: [...draft.hostRoles],
    interface: draft.interface.trim() || null,
    pci_addresses: sriovPci.value.map((item) => item.trim()).filter(Boolean),
    num_vfs: draft.numVfs,
    data_plane: draft.role === "sriov" ? draft.dataPlane : "netdevice",
    bond: draft.bondName.trim()
      ? {
          name: draft.bondName.trim(),
          interfaces: bondMembers.value.map((item) => item.trim()).filter(Boolean),
          mode: "active-backup",
        }
      : null,
  };
  if (draft.poolStart.trim() && draft.poolEnd.trim()) {
    network.ip_pools = [
      {
        start: draft.poolStart.trim(),
        end: draft.poolEnd.trim(),
        prefix: draft.prefix,
      },
    ];
  }
  bondMembers.value = [];
  sriovPci.value = [];
  infraNetworkProfile.value = {
    ...infraNetworkProfile.value,
    networks: [...infraNetworkProfile.value.networks, network],
  };
}

function removeInfraNetwork(index: number): void {
  infraNetworkProfile.value = {
    ...infraNetworkProfile.value,
    networks: infraNetworkProfile.value.networks.filter((_, itemIndex) => itemIndex !== index),
  };
}

async function applyLldProfile(
  parsed: Awaited<ReturnType<typeof parseInfraNetworkLld>>,
): Promise<void> {
  if (!selectedTenantId.value || !selectedProjectId.value) return;
  infraNetworkProfile.value = parsed.profile;
  portInventory.value = null;
  const response = await saveInfraNetworkProfile(
    selectedTenantId.value,
    selectedProjectId.value,
    parsed.profile,
  );
  infraNetworkProfile.value = response.profile;
  portInventory.value = response.port_inventory ?? null;
  const warningText = parsed.warnings.length
    ? ` ${t("Warnings")}: ${parsed.warnings.join(", ")}`
    : "";
  infraNetworkStatus.value =
    (parsed.source === "default"
      ? t("System default VLAN network profile validated and saved. Review the default NIC names before deployment.")
      : t("LLD network profile validated and saved.")) + warningText;
}

async function importLld(): Promise<void> {
  if (!selectedTenantId.value || !selectedProjectId.value) return;
  if (!lldContent.value.trim() && !lldBase64.value) {
    infraNetworkStatus.value = t("Paste or choose an LLD file before importing.");
    return;
  }
  lldBusy.value = true;
  infraNetworkStatus.value = "";
  try {
    const parsed = await parseInfraNetworkLld(
      selectedTenantId.value,
      selectedProjectId.value,
      lldBase64.value
        ? { mode: "lld", content_base64: lldBase64.value, format: "xlsx" }
        : { mode: "lld", content: lldContent.value, format: lldFormat.value },
    );
    await applyLldProfile(parsed);
  } catch (cause) {
    infraNetworkStatus.value =
      cause instanceof Error ? cause.message : t("Unable to import the LLD network profile.");
  } finally {
    lldBusy.value = false;
  }
}

async function useDefaultNetwork(): Promise<void> {
  if (!selectedTenantId.value || !selectedProjectId.value) return;
  lldBusy.value = true;
  infraNetworkStatus.value = "";
  try {
    const parsed = await parseInfraNetworkLld(
      selectedTenantId.value,
      selectedProjectId.value,
      { mode: "default" },
    );
    await applyLldProfile(parsed);
  } catch (cause) {
    infraNetworkStatus.value =
      cause instanceof Error ? cause.message : t("Unable to load the system default network profile.");
  } finally {
    lldBusy.value = false;
  }
}

function readFileAsBase64(file: File): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onerror = () => reject(new Error("Unable to read the selected LLD file."));
    reader.onload = () => {
      const value = typeof reader.result === "string" ? reader.result : "";
      resolve(value.includes(",") ? value.slice(value.indexOf(",") + 1) : "");
    };
    reader.readAsDataURL(file);
  });
}

function onLldTextInput(): void {
  if (!lldBase64.value) return;
  lldBase64.value = "";
  lldFileName.value = "";
  lldFormat.value = "auto";
}

async function chooseLldFile(event: Event): Promise<void> {
  const input = event.target as HTMLInputElement;
  const file = input.files?.[0];
  if (!file) return;
  lldFileName.value = file.name;
  const lower = file.name.toLowerCase();
  if (lower.endsWith(".xlsx")) {
    lldFormat.value = "xlsx";
    lldContent.value = "";
    lldBase64.value = await readFileAsBase64(file);
  } else {
    lldFormat.value = lower.endsWith(".json")
      ? "json"
      : lower.endsWith(".csv")
        ? "csv"
        : lower.endsWith(".yaml") || lower.endsWith(".yml")
          ? "yaml"
          : "auto";
    lldBase64.value = "";
    lldContent.value = await file.text();
  }
  input.value = "";
}

async function saveInfraNetworks(): Promise<void> {
  if (!selectedTenantId.value || !selectedProjectId.value) return;
  infraNetworkSaving.value = true;
  infraNetworkStatus.value = "";
  try {
    const response = await saveInfraNetworkProfile(
      selectedTenantId.value,
      selectedProjectId.value,
      infraNetworkProfile.value,
    );
    infraNetworkProfile.value = response.profile;
    portInventory.value = response.port_inventory ?? null;
    infraNetworkStatus.value =
      t("Network profile validated. Metal3 networkData and IPPools were generated for control plane, workers and storage.");
  } catch (cause) {
    infraNetworkStatus.value =
      cause instanceof Error ? cause.message : "Unable to save infrastructure networks.";
  } finally {
    infraNetworkSaving.value = false;
  }
}

async function loadDeployments(): Promise<void> {
  if (!selectedTenantId.value || !selectedProjectId.value) {
    deployments.value = [];
    return;
  }
  try {
    const response = await getClusterDeployments(
      selectedTenantId.value,
      selectedProjectId.value,
    );
    deployments.value = response.results;
    for (const deployment of deployments.value) {
      if (!deploymentTargetNodeIds.value[deployment.id]) {
        const matchingNode = availableTargetNodes.value.find(
          (node) => !node.cluster_name || node.cluster_name === deployment.cluster_name,
        );
        if (matchingNode) deploymentTargetNodeIds.value[deployment.id] = matchingNode.id;
      }
    }
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Unable to load cluster plans.";
  }
}

const ephAddressNetworks = computed(() =>
  infraNetworkProfile.value.networks.filter(
    (network) =>
      (EPH_ADDRESS_ROLES as readonly string[]).includes(network.role) &&
      network.enabled !== false &&
      !!network.cidr &&
      network.dhcp !== true,
  ),
);

const workerNtpNetworks = computed(() => {
  const cidrs = infraNetworkProfile.value.networks
    .filter(
      (network) =>
        network.enabled !== false &&
        !!network.cidr &&
        ["control", "data", "storage-internal", "storage-external"].includes(network.role),
    )
    .map((network) => network.cidr as string);
  return [...new Set(cidrs)];
});

const ephNetworkTemplatePreview = computed(() => {
  const networks = ephAddressNetworks.value;
  if (!networks.length) return "";
  return networks
    .map((network) => `${network.role}: ${ephNetworkAddresses.value[network.role] || "<ip/prefix>"}`)
    .join("\n");
});

function ephNetworkDocument(deployment: ClusterDeployment): string {
  const document = (deployment.spec as Record<string, unknown>).eph_network;
  return document ? JSON.stringify(document, null, 2) : "";
}

async function syncBmhInventory(deployment: ClusterDeployment): Promise<void> {
  bmhSyncBusy.value = { ...bmhSyncBusy.value, [deployment.id]: true };
  bmhSyncErrors.value = { ...bmhSyncErrors.value, [deployment.id]: "" };
  try {
    const response = await syncClusterDeploymentBmhInventory(deployment.id);
    deployment.preflight_result = {
      ...(deployment.preflight_result ?? {}),
      bmh_inventory_sync: response.bmh_inventory,
    } as ClusterDeployment["preflight_result"];
  } catch (cause) {
    bmhSyncErrors.value = {
      ...bmhSyncErrors.value,
      [deployment.id]:
        cause instanceof ApiError
          ? cause.message
          : "Unable to sync the BMH inspection result.",
    };
  } finally {
    bmhSyncBusy.value = { ...bmhSyncBusy.value, [deployment.id]: false };
  }
}

async function syncEphPreflight(deployment: ClusterDeployment): Promise<void> {
  ephPreflightSyncing.value = {
    ...ephPreflightSyncing.value,
    [deployment.id]: true,
  };
  ephPreflightErrors.value = { ...ephPreflightErrors.value, [deployment.id]: "" };
  try {
    const response = await syncClusterDeploymentEphPreflight(deployment.id);
    deployment.preflight_result = response.preflight_result;
  } catch (cause) {
    ephPreflightErrors.value = {
      ...ephPreflightErrors.value,
      [deployment.id]:
        cause instanceof ApiError
          ? cause.message
          : "Unable to sync the EPH preflight result.",
    };
  } finally {
    ephPreflightSyncing.value = {
      ...ephPreflightSyncing.value,
      [deployment.id]: false,
    };
  }
}

async function loadCommands(): Promise<void> {
  if (!selectedNodeId.value) {
    commands.value = [];
    return;
  }
  try {
    const response = await getAgentCommands(selectedNodeId.value);
    commands.value = response.results;
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Unable to load agent commands.";
  }
}

async function enrollNode(): Promise<void> {
  if (!selectedTenantId.value || !selectedProjectId.value) return;
  submitting.value = true;
  error.value = "";
  info.value = "";
  enrollmentToken.value = "";
  try {
    const enrolled = await enrollAgentNode(selectedTenantId.value, selectedProjectId.value, {
      name: nodeName.value.trim(),
      node_type: nodeType.value,
      cluster_name: clusterName.value.trim(),
    });
    enrollmentToken.value = enrolled.enrollment_token;
    enrollmentNodeId.value = enrolled.id;
    selectedNodeId.value = enrolled.id;
    info.value = t("Node enrolled. Copy the token now; it will not be shown again.");
    await loadNodes();
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Unable to enroll node.";
  } finally {
    submitting.value = false;
  }
}

async function copyEnrollmentToken(): Promise<void> {
  if (!enrollmentToken.value) return;
  try {
    await navigator.clipboard.writeText(enrollmentToken.value);
    info.value = t("Enrollment token copied.");
  } catch {
    error.value = t("Clipboard access was denied. Select and copy the token manually.");
  }
}

async function generateClusterPlan(): Promise<void> {
  if (!selectedNode.value || selectedNode.value.node_type !== "eph_node") return;
  if (!buildClusterName.value.trim() || !buildKubernetesVersion.value.trim()) {
    error.value = t("Cluster name and Kubernetes version are required.");
    return;
  }
  submitting.value = true;
  error.value = "";
  info.value = "";
  try {
    const clusterSpec: Record<string, unknown> = {
      cluster_name: buildClusterName.value.trim(),
      kubernetes_version: buildKubernetesVersion.value.trim(),
      control_plane_replicas: buildControlPlaneReplicas.value,
      worker_replicas: buildWorkerReplicas.value,
    };
    if (infraNetworkProfile.value.networks.length) {
      clusterSpec.infra_network_profile = {
        networks: infraNetworkProfile.value.networks,
        dns_servers: infraNetworkProfile.value.dns_servers ?? [],
      };
    }
    if (buildStorageEnabled.value) {
      let storageNodes: unknown;
      try {
        storageNodes = JSON.parse(buildStorageNodes.value);
      } catch {
        throw new Error("Storage nodes must be valid JSON.");
      }
      if (!Array.isArray(storageNodes) || storageNodes.length === 0) {
        throw new Error("Storage nodes must be a non-empty JSON array.");
      }
      if (
        !buildStorageInternalInterface.value.trim() ||
        !buildStorageInternalCidr.value.trim() ||
        !buildStorageExternalInterface.value.trim() ||
        !buildStorageExternalCidr.value.trim()
      ) {
        throw new Error("Both storage networks require an interface and CIDR.");
      }
      clusterSpec.storage_addon = {
        enabled: true,
        type: "rook-ceph",
        rook_version: buildRookVersion.value.trim(),
        ceph_image: buildCephImage.value.trim(),
        network: {
          internal: {
            name: buildStorageInternalName.value.trim(),
            interface: buildStorageInternalInterface.value.trim(),
            cidr: buildStorageInternalCidr.value.trim(),
            mtu: 9000,
            ipam: "whereabouts",
          },
          external: {
            name: buildStorageExternalName.value.trim(),
            interface: buildStorageExternalInterface.value.trim(),
            cidr: buildStorageExternalCidr.value.trim(),
            mtu: 9000,
            ipam: "whereabouts",
          },
        },
        storage: { nodes: storageNodes, replication: 3, failure_domain: "host" },
        mon: { count: 3 },
        mgr: { count: 2 },
        storage_classes: { block: true, filesystem: true },
      };
    }
    const ironicWorkload = buildIronicWorkload({
      enabled: buildIronicEnabled.value,
      credentialsName: buildIronicCredentialsName.value,
      version: buildIronicVersion.value,
      ironicImage: buildIronicImage.value,
      ramdiskDownloaderImage: buildIronicRamdiskDownloaderImage.value,
      keepalivedImage: buildIronicKeepalivedImage.value,
      interfaceName: buildIronicInterface.value,
      ipAddress: buildIronicIpAddress.value,
    });
    if (ironicWorkload.missing.length) {
      throw new Error(
        "Ironic workload requires: " + ironicWorkload.missing.join(", ") + ".",
      );
    }
    if (ironicWorkload.spec) {
      clusterSpec.ironic = ironicWorkload.spec;
    }
    const addressNetworks = infraNetworkProfile.value.networks.filter(
      (network) =>
        (EPH_ADDRESS_ROLES as readonly string[]).includes(network.role) &&
        network.enabled !== false &&
        !!network.cidr &&
        network.dhcp !== true,
    );
    const addresses: Record<string, string> = {};
    for (const network of addressNetworks) {
      const value = (ephNetworkAddresses.value[network.role] || "").trim();
      if (value) addresses[network.role] = value;
    }
    const primaryRole =
      addressNetworks.find((network) => network.role === "control")?.role ??
      addressNetworks.find((network) => network.role === "provisioning")?.role;
    if (primaryRole && !addresses[primaryRole]) {
      throw new Error(
        "EPH network requires an address for " + primaryRole + " (ip/prefix).",
      );
    }
    if (Object.keys(addresses).length) {
      clusterSpec.eph_network_addresses = addresses;
    }
    const upstream = buildNtpUpstream.value
      .split(",")
      .map((source) => source.trim())
      .filter(Boolean);
    const ironic = buildNtpIronic.value
      .split(",")
      .map((source) => source.trim())
      .filter(Boolean);
    if (!upstream.length || !ironic.length) {
      throw new Error("Control-plane upstream NTP and worker Ironic NTP are required.");
    }
    if (!workerNtpNetworks.value.length) {
      throw new Error("Save at least one control, data or storage network CIDR before planning.");
    }
    clusterSpec.ntp = {
      control_plane_upstream_sources: upstream,
      worker_ironic_sources: ironic,
      worker_networks: workerNtpNetworks.value,
    };
    if (buildNetworkProfile.value.trim()) {
      const networkProfile: unknown = JSON.parse(buildNetworkProfile.value);
      if (networkProfile === null || Array.isArray(networkProfile) || typeof networkProfile !== "object") {
        throw new Error("Network profile must be a JSON object.");
      }
      clusterSpec.network_profile = networkProfile;
    }
    const deployment = await createClusterDeployment(
      selectedTenantId.value,
      selectedProjectId.value,
      selectedNode.value.id,
      clusterSpec,
    );
    info.value =
      deployment.status === "plan_ready"
        ? "Cluster plan completed. Review the missing prerequisites before provisioning."
        : "Cluster delivery workflow created. EPH preflight and plan commands are queued.";
    await loadInfraNetworks();
    await loadDeployments();
    await loadCommands();
  } catch (cause) {
    if (cause instanceof ApiError) {
      const report = cause.data.network_readiness;
      networkReadiness.value =
        report && typeof report === "object" ? (report as NetworkReadinessReport) : null;
    }
    error.value = cause instanceof Error ? cause.message : "Unable to create cluster plan.";
  } finally {
    submitting.value = false;
  }
}

async function dispatchCommand(): Promise<void> {
  if (!selectedNodeId.value) return;
  submitting.value = true;
  error.value = "";
  info.value = "";
  try {
    const payload: unknown = JSON.parse(commandPayload.value);
    if (payload === null || Array.isArray(payload) || typeof payload !== "object") {
      throw new Error("Command payload must be a JSON object.");
    }
    const created = await createAgentCommand(
      selectedNodeId.value,
      commandType.value,
      payload as Record<string, unknown>,
    );
    info.value =
      created.status === "waiting_approval"
        ? "Command queued for independent administrator approval."
        : "Command dispatched to the node queue.";
    await loadCommands();
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Unable to dispatch command.";
  } finally {
    submitting.value = false;
  }
}

async function runTargetPostflight(deployment: ClusterDeployment): Promise<void> {
  if (!window.confirm("Confirm that CAPI / Metal3 / Ironic provisioning has completed and every worker is ready before running target-side checks?")) return;
  const targetNodeId = deploymentTargetNodeIds.value[deployment.id];
  if (!targetNodeId) {
    error.value = t("Select an online Target Cluster Agent first.");
    return;
  }
  submitting.value = true;
  error.value = "";
  info.value = "";
  try {
    await runClusterDeploymentPostflight(deployment.id, targetNodeId);
    selectedNodeId.value = targetNodeId;
    info.value = t("Read-only target cluster postflight command dispatched.");
    await loadDeployments();
    await loadCommands();
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Unable to dispatch target postflight.";
  } finally {
    submitting.value = false;
  }
}

async function cancelDeployment(deployment: ClusterDeployment): Promise<void> {
  if (!window.confirm("Cancel this cluster plan workflow?")) return;
  try {
    await cancelClusterDeployment(deployment.id);
    info.value = t("Cluster plan workflow cancelled.");
    await loadDeployments();
    await loadCommands();
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Unable to cancel cluster plan.";
  }
}

function missingRequirements(deployment: ClusterDeployment): string[] {
  const value = deployment.plan_result?.missing_requirements;
  return Array.isArray(value) ? value.map(String) : [];
}

async function runMemory(action: "stats" | "recall" | "export"): Promise<void> {
  const node = selectedNode.value;
  if (!node) return;
  memoryBusy.value = true;
  error.value = "";
  memoryStatus.value = "";
  try {
    const prefix = node.node_type === "eph_node" ? "eph" : "target";
    const payload: Record<string, unknown> =
      action === "recall"
        ? {
            script: memoryQuery.value.trim() || undefined,
            outcome: memoryOutcome.value || undefined,
            limit: 50,
          }
        : {};
    const created = await createAgentCommand(node.id, `${prefix}.memory.${action}`, payload);
    for (let attempt = 0; attempt < 12; attempt += 1) {
      await new Promise((resolve) => window.setTimeout(resolve, 1200));
      const response = await getAgentCommands(node.id);
      const command = response.results.find((item) => item.id === created.id);
      if (!command) continue;
      if (command.status === "failed") {
        memoryStatus.value = String(command.error?.code ?? "Memory query failed");
        break;
      }
      if (command.result) {
        if (action === "stats") {
          memoryStats.value = (command.result.memory as Record<string, unknown>) ?? command.result;
        } else if (action === "recall") {
          const items = command.result.experiences;
          memoryExperiences.value = Array.isArray(items)
            ? (items as Array<Record<string, unknown>>)
            : [];
        } else {
          memoryExperiences.value = [];
          memoryLessons.value = (command.result.lessons as Record<string, unknown>) ?? null;
          memoryStatus.value = `${Number(command.result.count ?? 0)} lessons exported`;
        }
        commands.value = response.results;
        break;
      }
    }
    if (!memoryStatus.value && action === "stats") memoryStatus.value = "Sent to the Agent; result will appear in command history.";
    await loadCommands();
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Unable to query Agent memory.";
  } finally {
    memoryBusy.value = false;
  }
}

function downloadLessons(): void {
  if (!memoryLessons.value) return;
  const blob = new Blob([JSON.stringify(memoryLessons.value, null, 2)], {
    type: "application/json",
  });
  const url = URL.createObjectURL(blob);
  const link = document.createElement("a");
  link.href = url;
  link.download = "agent-lessons.json";
  link.click();
  URL.revokeObjectURL(url);
}

function readLessonFile(event: Event): void {
  const input = event.target as HTMLInputElement;
  const file = input.files?.[0];
  if (!file) return;
  const reader = new FileReader();
  reader.onload = () => {
    memoryImportText.value = String(reader.result ?? "");
    memoryImportFileName.value = file.name;
    memoryStatus.value = "";
  };
  reader.readAsText(file);
}

async function importLessons(): Promise<void> {
  const node = selectedNode.value;
  if (!node) return;
  let lessons: unknown;
  try {
    lessons = JSON.parse(memoryImportText.value);
  } catch {
    memoryStatus.value = "Lesson file is not valid JSON";
    return;
  }
  if (
    !lessons ||
    typeof lessons !== "object" ||
    !Array.isArray((lessons as Record<string, unknown>).fixes)
  ) {
    memoryStatus.value = "Lesson file must contain version and fixes";
    return;
  }
  memoryImportBusy.value = true;
  memoryStatus.value = "";
  try {
    const prefix = node.node_type === "eph_node" ? "eph" : "target";
    const created = await createAgentCommand(node.id, `${prefix}.memory.import`, {
      lessons,
    });
    memoryStatus.value =
      created.status === "waiting_approval"
        ? "Submitted for approval; approve it in Command history before the Agent imports it."
        : "Import command queued; see Command history for the result.";
    memoryImportText.value = "";
    await loadCommands();
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Unable to import lessons.";
  } finally {
    memoryImportBusy.value = false;
  }
}

async function runDiagnosis(): Promise<void> {
  const node = selectedNode.value;
  if (!node) return;
  diagnosisBusy.value = true;
  diagnosisStatus.value = "";
  diagnosisResult.value = null;
  error.value = "";
  try {
    const prefix = node.node_type === "eph_node" ? "eph" : "target";
    const created = await createAgentCommand(node.id, `${prefix}.node_files.diagnose`, {
      script: diagnosisScript.value.trim() || undefined,
      error_code: diagnosisErrorCode.value.trim() || undefined,
      stderr: diagnosisStderr.value.trim() || undefined,
      limit: 10,
    });
    for (let attempt = 0; attempt < 12; attempt += 1) {
      await new Promise((resolve) => window.setTimeout(resolve, 1200));
      const response = await getAgentCommands(node.id);
      const command = response.results.find((item) => item.id === created.id);
      if (!command) continue;
      if (command.status === "failed") {
        diagnosisStatus.value = String(command.error?.code ?? "Diagnosis failed");
        break;
      }
      if (command.result) {
        diagnosisResult.value = command.result;
        commands.value = response.results;
        break;
      }
    }
    if (!diagnosisResult.value && !diagnosisStatus.value) {
      diagnosisStatus.value = "Sent to the Agent; diagnosis will appear in command history.";
    }
    await loadCommands();
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Unable to diagnose the node.";
  } finally {
    diagnosisBusy.value = false;
  }
}

async function approveCommand(command: AgentCommand): Promise<void> {
  submitting.value = true;
  error.value = "";
  try {
    await approveAgentCommand(command.id, command.plan_hash);
    info.value = t("Command approved. The node agent can now claim it.");
    await loadCommands();
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Approval failed.";
  } finally {
    submitting.value = false;
  }
}

async function cancelCommand(command: AgentCommand): Promise<void> {
  submitting.value = true;
  error.value = "";
  try {
    await cancelAgentCommand(command.id);
    info.value = t("Command cancelled before the node claimed it.");
    await loadCommands();
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Cancellation failed.";
  } finally {
    submitting.value = false;
  }
}

async function revokeNode(node: AgentNode): Promise<void> {
  if (!window.confirm("Revoke this node credential and cancel queued commands?")) return;
  try {
    await revokeAgentNode(node.id);
    info.value = t("Node credential revoked.");
    await loadNodes();
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Unable to revoke node.";
  }
}

function statusType(status: string): "success" | "warning" | "danger" | "info" {
  if (status === "online" || status === "succeeded") return "success";
  if (status === "running" || status === "queued") return "warning";
  if (status === "failed" || status === "revoked") return "danger";
  return "info";
}

function formatTime(value: string | null): string {
  return value ? new Date(value).toLocaleString() : "Never";
}

watch(nodeType, (value) => {
  nodeName.value = value === "eph_node" ? "eph-node-01" : "target-cluster-01";
});
watch(selectedTenantId, (tenantId) => void loadProjects(tenantId));
watch(selectedProjectId, () => {
  void loadNodes();
  void loadInfraNetworks();
  void loadFleetMachines();
});
watch(selectedNodeId, () => {
  commandType.value = availableCommands.value[0] ?? "node.health";
  commandPayload.value = defaultPayload(commandType.value);
  void loadCommands();
});
watch(commandType, (value) => {
  commandPayload.value = defaultPayload(value);
});
watch(
  () => infraNetworkProfile.value,
  () => void refreshIronicPreview(),
  { deep: true },
);
watch(
  () => ephNetworkAddresses.value,
  () => void refreshIronicPreview(),
  { deep: true },
);

onMounted(() => {
  void loadTenants();
  refreshTimer = window.setInterval(() => {
    void loadNodes();
    void loadCommands();
  }, 5000);
});
onUnmounted(() => {
  if (refreshTimer !== undefined) window.clearInterval(refreshTimer);
});
</script>

<template>
  <section class="infra-agents">
    <div class="infra-heading">
      <div>
        <p class="eyebrow">REMOTE INFRASTRUCTURE CONTROL</p>
        <h2>EPH &amp; Target Cluster Agents</h2>
        <p class="infra-description">
          One remote control plane, two independently enrolled execution agents. EPH is a temporary RAM-booted
          bare-metal node running single-node Kubernetes; after bootstrap, that same host is rebooted and reclaimed as a target worker.
        </p>
      </div>
      <el-tag type="success" effect="plain">OUTBOUND CONTROL CHANNEL</el-tag>
    </div>

    <el-alert v-if="error" :title="error" type="error" show-icon :closable="true" @close="error = ''" />
    <el-card v-if="networkReadiness" shadow="never" class="readiness-card">
      <template #header>Pre-install network readiness</template>
      <el-descriptions :column="3" size="small" border>
        <el-descriptions-item label="Control plane">
          {{ networkReadiness.control_plane_ready }} / {{ networkReadiness.required_control_plane }}
        </el-descriptions-item>
        <el-descriptions-item label="Worker">
          {{ networkReadiness.worker_ready }} / {{ networkReadiness.required_worker }}
        </el-descriptions-item>
        <el-descriptions-item label="Observed machines">
          {{ networkReadiness.observed_machines }}
        </el-descriptions-item>
        <el-descriptions-item
          v-if="networkReadiness.required_sriov_workers"
          label="SR-IOV workers"
        >
          {{ networkReadiness.sriov_ready }} / {{ networkReadiness.required_sriov_workers }}
        </el-descriptions-item>
      </el-descriptions>
      <ul v-if="networkReadiness.sriov_findings.length" class="readiness-blocked">
        <li v-for="(finding, index) in networkReadiness.sriov_findings" :key="index">
          {{ finding.name }} / {{ finding.policy }}:
          {{ finding.code }} at PCI {{ finding.pci_address }}
          <span v-if="finding.expected !== undefined">
            (expected {{ finding.expected }}, observed {{ finding.observed }})
          </span>
        </li>
      </ul>
      <ul v-if="networkReadiness.machines_with_findings.length" class="readiness-blocked">
        <li v-for="machine in networkReadiness.machines_with_findings" :key="machine.machine_id">
          <strong>{{ machine.name }}</strong>
          <div v-for="(role, roleName) in machine.roles" :key="roleName" class="readiness-role">
            <span class="readiness-role-name">{{ roleName }}</span>
            <span v-if="role.ok" class="readiness-pass">pass</span>
            <ul v-else>
              <li v-for="(finding, index) in role.findings" :key="index">
                {{ finding.network ?? "unknown network" }} /
                {{ finding.interface ?? "unknown interface" }}:
                {{ finding.code }}
                <span v-if="finding.expected !== null">
                  (expected {{ finding.expected }}, observed {{ finding.observed }})
                </span>
              </li>
            </ul>
          </div>
        </li>
      </ul>
      <p v-else class="readiness-hint">
        No machine currently passes both role checks. Run network collection again.
      </p>
    </el-card>
    <el-alert v-if="info" :title="info" type="success" show-icon :closable="true" @close="info = ''" />

    <div class="infra-scope">
      <label>Organization
        <el-select v-model="selectedTenantId" placeholder="Select organization">
          <el-option v-for="tenant in tenants" :key="tenant.id" :label="tenant.name" :value="tenant.id" />
        </el-select>
      </label>
      <label>Project
        <el-select v-model="selectedProjectId" placeholder="Select project">
          <el-option v-for="project in projects" :key="project.id" :label="project.name" :value="project.id" />
        </el-select>
      </label>
    </div>

    <div class="infra-architecture">
      <article class="infra-role-card eph">
        <span class="role-index">01 · BOOTSTRAP PLANE</span>
        <h3>EPH Node Agent</h3>
        <p>Runs in the EPH node's temporary single-node Kubernetes Pod: host preflight, CAPI / Metal3 discovery and bootstrap coordination.</p>
        <el-tag type="warning" effect="plain">RAM boot · temporary · reclaimed as target worker</el-tag>
      </article>
      <div class="infra-link"><span>Remote command channel</span><b>⇄</b></div>
      <article class="infra-role-card target">
        <span class="role-index">02 · TARGET PLANE</span>
        <h3>Target Cluster Agent</h3>
        <p>Bootstrapped after API readiness; performs Kubernetes health, node readiness, events and scoped read-only inspection.</p>
        <el-tag type="success" effect="plain">Joins after provisioning</el-tag>
      </article>
    </div>

    <div class="infra-columns">
      <section class="infra-panel">
        <div class="infra-panel-heading">
          <div><p class="eyebrow">NODE REGISTRY</p><h3>Enroll an Agent</h3></div>
          <el-tag effect="plain">{{ nodes.length }} registered</el-tag>
        </div>
        <div class="infra-form">
          <label>Agent type
            <el-select v-model="nodeType">
              <el-option label="EPH Agent (temporary RAM-boot node)" value="eph_node" />
              <el-option label="Target Cluster Agent" value="target_cluster" />
            </el-select>
          </label>
          <label>Node name
            <el-input v-model="nodeName" placeholder="eph-node-01" />
          </label>
          <label>Target cluster name (optional)
            <el-input v-model="clusterName" placeholder="edge-lab" />
          </label>
          <el-button type="primary" :loading="submitting" :disabled="!selectedProjectId || !nodeName.trim()" @click="enrollNode">
            Enroll node and issue one-time token
          </el-button>
        </div>

        <div v-if="enrollmentToken" class="enrollment-secret">
          <strong>One-time enrollment token</strong>
          <p>Save this value in a secret manager on the agent host. The API stores only its hash.</p>
          <el-input :model-value="enrollmentToken" readonly />
          <el-button size="small" @click="copyEnrollmentToken">Copy token</el-button>
          <code>AGENT_NODE_ID={{ enrollmentNodeId }}</code>
        </div>

        <div class="infra-node-list">
          <button
            v-for="node in internalNodes"
            :key="node.id"
            class="infra-node"
            :class="{ selected: selectedNodeId === node.id }"
            @click="selectedNodeId = node.id"
          >
            <span class="node-symbol">{{ node.node_type === "eph_node" ? "E" : "T" }}</span>
            <span class="node-main">
              <strong>{{ node.name }}</strong>
              <small>{{ node.node_type === "eph_node" ? "temporary RAM-boot EPH · later target worker" : "target cluster agent" }} · {{ node.cluster_name || "cluster not assigned" }}</small>
              <small>Last heartbeat: {{ formatTime(node.last_seen_at) }}</small>
            </span>
            <el-tag :type="statusType(node.status)" size="small">{{ node.status }}</el-tag>
          </button>
          <el-empty v-if="!loading && !nodes.length" description="No agents enrolled in this project" :image-size="72" />
        </div>
      </section>

      <section class="infra-panel">
        <div class="infra-panel-heading">
          <div><p class="eyebrow">INFRASTRUCTURE NETWORKS</p><h3>Network profile, cloud-init and Metal3 IP pools</h3></div>
          <el-button type="primary" :loading="infraNetworkSaving" @click="saveInfraNetworks">
            Validate and save profile
          </el-button>
        </div>
        <p class="infra-description">
          Define control, data, storage and SR-IOV segments once. The backend validates VLAN/CIDR/IP-pool isolation and generates
          role-specific cloud-init networkData plus Metal3 IPPools for BMH provisioning. Bonds are passed to the OS by interface
          and to the SR-IOV device plugin by PCI address.
          The EPH control stack installs Metal3 IPAM automatically, and the Target Agent installs the SR-IOV Network Operator before
          applying each SriovNetworkNodePolicy. The host-side check compares this profile with the network data reported by the OS
          (interfaces, bonds, MTU, VLAN and PCI); switch configuration is out of scope.
        </p>
        <ul
          v-if="portInventory && !portInventory.ok"
          class="readiness-blocked"
        >
          <li v-for="finding in portInventory.ports.filter((item) => !item.matched)" :key="finding.port">
            {{ finding.code }}: {{ finding.detail }}
            <span v-if="finding.missing_on.length">
              (missing on {{ finding.missing_on.join(", ") }})
            </span>
          </li>
        </ul>
        <div class="lld-import">
          <div class="lld-import-head">
            <div>
              <strong>{{ t("Import site LLD") }}</strong>
              <p>{{ t("Upload XLSX, YAML, JSON or CSV exported from the site LLD. The server normalizes VLANs, CIDRs, bonds, IP pools and host roles, then validates the profile before saving. With no LLD, use the built-in VLAN profile.") }}</p>
            </div>
            <el-tag effect="plain">{{ t("LLD / default VLAN") }}</el-tag>
          </div>
          <div class="lld-import-row">
            <input
              ref="lldInput"
              class="lld-file-input"
              type="file"
              accept=".json,.yaml,.yml,.csv,.xlsx,.txt"
              @change="chooseLldFile"
            />
            <el-button plain :disabled="lldBusy" @click="lldInput?.click()">{{ t("Choose LLD file") }}</el-button>
            <span class="lld-file-name">{{ lldFileName || t("No file selected") }}</span>
            <el-select v-model="lldFormat" style="width: 130px">
              <el-option label="Auto" value="auto" />
              <el-option label="YAML" value="yaml" />
              <el-option label="JSON" value="json" />
              <el-option label="CSV" value="csv" />
              <el-option label="XLSX" value="xlsx" />
            </el-select>
            <el-button type="primary" :loading="lldBusy" @click="importLld">{{ t("Import and save LLD") }}</el-button>
            <el-button :loading="lldBusy" @click="useDefaultNetwork">{{ t("Use system default VLAN network") }}</el-button>
          </div>
          <el-input
            v-model="lldContent"
            type="textarea"
            @input="onLldTextInput"
            :rows="4"
            :placeholder="t('Or paste the LLD network section here (YAML, JSON or CSV). XLSX must be chosen as a file.')"
          />
        </div>
        <el-alert
          v-if="infraNetworkStatus"
          :title="infraNetworkStatus"
          :type="infraNetworkStatus.startsWith('Network profile validated') ? 'success' : 'warning'"
          show-icon
          :closable="false"
        />
        <div class="infra-form">
          <div class="replica-fields">
            <label>Network name
              <el-input v-model="networkDraft.name" placeholder="data-network" />
            </label>
            <label>Network role
              <el-select v-model="networkDraft.role">
                <el-option v-for="role in NETWORK_ROLES" :key="role.value" :label="role.label" :value="role.value" />
              </el-select>
            </label>
            <label>VLAN
              <el-input v-model="networkDraft.vlan" placeholder="optional, 1-4094" />
            </label>
            <label>MTU
              <el-input-number v-model="networkDraft.mtu" :min="576" :max="9216" />
            </label>
            <label>Default route
              <el-checkbox v-model="networkDraft.defaultRoute">
                Route 0.0.0.0/0 through this network
              </el-checkbox>
            </label>
          </div>
          <div class="replica-fields">
            <label>IPv4 CIDR
              <el-input v-model="networkDraft.cidr" placeholder="10.0.61.0/24" />
            </label>
            <label>Gateway
              <el-input v-model="networkDraft.gateway" placeholder="10.0.61.1" />
            </label>
            <label>IP pool start
              <el-input v-model="networkDraft.poolStart" placeholder="10.0.61.10" />
            </label>
            <label>IP pool end
              <el-input v-model="networkDraft.poolEnd" placeholder="10.0.61.250" />
            </label>
            <label>Prefix
              <el-input-number v-model="networkDraft.prefix" :min="8" :max="32" />
            </label>
          </div>
          <div class="replica-fields">
            <label>NIC interface (when not bonded)
              <el-input v-model="networkDraft.interface" placeholder="eno5" />
            </label>
            <label>Bond name
              <el-input v-model="networkDraft.bondName" placeholder="bond-control" />
            </label>
            <label>Bond member NICs (comma separated)
              <el-input v-model="networkDraft.bondInterfaces" placeholder="ens1f0,ens1f1" />
            </label>
            <label>SR-IOV PCI addresses (comma separated)
              <el-input v-model="networkDraft.pciAddresses" placeholder="0000:af:00.1,0000:af:00.2" />
            </label>
            <label>SR-IOV VFs per PF
              <el-input-number v-model="networkDraft.numVfs" :min="1" :max="128" />
            </label>
            <label v-if="networkDraft.role === 'sriov'">SR-IOV device mode
              <el-select v-model="networkDraft.dataPlane">
                <el-option label="Kernel netdevice" value="netdevice" />
                <el-option label="DPDK / VFIO" value="vfio-pci" />
              </el-select>
            </label>
            <label>Host roles
              <el-select v-model="networkDraft.hostRoles" multiple collapse-tags>
                <el-option v-for="role in HOST_ROLES" :key="role.value" :label="role.label" :value="role.value" />
              </el-select>
            </label>
          </div>
          <el-button plain @click="addInfraNetwork">Add network to profile</el-button>
        </div>
        <el-table :data="infraNetworkProfile.networks" size="small" class="task-table">
          <el-table-column prop="name" label="Network" min-width="140" />
          <el-table-column prop="role" label="Role" min-width="150" />
          <el-table-column label="VLAN" width="80">
            <template #default="{ row }">{{ row.vlan ?? "untagged" }}</template>
          </el-table-column>
          <el-table-column prop="cidr" label="CIDR" min-width="140" />
          <el-table-column label="Link" min-width="150">
            <template #default="{ row }">{{ row.bond?.name || row.interface || "-" }}</template>
          </el-table-column>
          <el-table-column label="Host roles" min-width="180">
            <template #default="{ row }">{{ row.host_roles?.join(", ") }}</template>
          </el-table-column>
          <el-table-column label="" width="90">
            <template #default="{ $index }">
              <el-button size="small" text type="danger" @click="removeInfraNetwork($index)">Remove</el-button>
            </template>
          </el-table-column>
        </el-table>
        <el-empty
          v-if="!infraNetworkProfile.networks.length"
          description="No infrastructure network profile saved for this project"
          :image-size="72"
        />
      </section>

      <section class="infra-panel">
        <div class="infra-panel-heading">
          <div><p class="eyebrow">COMMAND DISPATCH</p><h3>Remote Agent Console</h3></div>
          <el-tag v-if="selectedNode" :type="statusType(selectedNode.status)">{{ selectedNode.status }}</el-tag>
        </div>
        <el-empty v-if="!selectedNode" description="Enroll or select an agent to dispatch a command" :image-size="82" />
        <template v-else>
          <div class="selected-node-summary">
            <strong>{{ selectedNode.name }}</strong>
            <span>{{ selectedNode.node_type }} · {{ selectedNode.agent_version || "version not reported" }}</span>
          </div>
          <div v-if="selectedNode.node_type === 'eph_node'" class="infra-form cluster-build-form">
            <div>
              <strong>Metal3 / CAPI cluster plan</strong>
              <p>Plan target cluster delivery from the temporary RAM-booted EPH node. The EPH host is expected to reboot and join the final cluster as a worker. This stage is dry-run only.</p>
            </div>
            <label>Target cluster name
              <el-input v-model="buildClusterName" placeholder="edge-lab" />
            </label>
            <label>Kubernetes version
              <el-input v-model="buildKubernetesVersion" placeholder="v1.x.y" />
            </label>
            <el-divider content-position="left">EPH host network (nmstate)</el-divider>
            <p>
              The EPH host gets its bonds, VLANs, MTUs and routes from the saved project
              network profile. Enter only the address this EPH owns; the backend renders
              the nmstate document and the agent applies it idempotently. SR-IOV PCI
              functions are filled from host inventory, not typed here.
            </p>
            <template v-if="ephAddressNetworks.length">
              <label v-for="network in ephAddressNetworks" :key="network.role">
                {{ network.name }} · {{ network.role }} address (ip/prefix)
                <el-input
                  v-model="ephNetworkAddresses[network.role]"
                  :placeholder="network.role === 'control' ? '172.18.0.3/24' : 'optional'"
                />
              </label>
              <small class="ironic-prefill-note">
                Address map preview:<br />
                <pre class="ironic-template">{{ ephNetworkTemplatePreview }}</pre>
              </small>
            </template>
            <small v-else>Save a control or provisioning network with a CIDR before configuring EPH addressing.</small>
            <p>
              The Ironic Standalone Operator is installed offline, but its workload CR is
              environment specific. Without it the EPH control stack cannot become ready;
              the EPH preflight reports the missing contract as a warning.
            </p>
            <el-switch v-model="buildIronicEnabled" active-text="Configure the Ironic workload CR" />
            <template v-if="buildIronicEnabled">
              <div class="ironic-prefill-row">
                <el-button size="small" plain @click="fillIronicFromProvisioning">
                  Fill interface / address from provisioning network
                </el-button>
                <small>
                  Interface {{ provisioningDefaults.interfaceName || "not declared" }} · address
                  {{ provisioningDefaults.ipAddress || "not available (no EPH address or no free host)" }}.
                  The address is the first free host of the provisioning subnet (never the
                  gateway); edit it if the EPH owns a different address.
                </small>
              </div>
              <div class="replica-fields">
                <label>API credentials Secret name
                  <el-input v-model="buildIronicCredentialsName" placeholder="ironic-auth" />
                </label>
                <label>Ironic version
                  <el-input v-model="buildIronicVersion" placeholder="37.0" />
                </label>
              </div>
              <label>Ironic image
                <el-input v-model="buildIronicImage" placeholder="registry.local/ironic:37.0" />
              </label>
              <label>Deploy ramdisk downloader image
                <el-input v-model="buildIronicRamdiskDownloaderImage" placeholder="registry.local/ipa-downloader:latest" />
              </label>
              <label>Keepalived image
                <el-input v-model="buildIronicKeepalivedImage" placeholder="registry.local/keepalived:2.2.4" />
              </label>
              <div class="replica-fields">
                <label>Provisioning interface
                  <el-input v-model="buildIronicInterface" placeholder="eno2" />
                </label>
                <label>Provisioning IP address
                  <el-input v-model="buildIronicIpAddress" placeholder="10.130.60.84" />
                </label>
              </div>
              <el-switch
                v-model="buildIronicHighAvailability"
                active-text="Ironic high availability"
              />
              <el-switch
                v-model="buildIronicDhcpEnabled"
                active-text="Enable Ironic dnsmasq DHCP for PXE"
              />
              <template v-if="buildIronicDhcpEnabled">
                <p>
                  This is the Ironic PXE DHCP server range, not the EPH interface DHCP client.
                  It requires Ironic host networking and cannot be combined with Ironic HA.
                </p>
                <div class="replica-fields">
                  <label>PXE DHCP network CIDR
                    <el-input v-model="buildIronicDhcpNetworkCidr" placeholder="10.130.60.0/24" />
                  </label>
                  <label>PXE DHCP range start
                    <el-input v-model="buildIronicDhcpRangeBegin" placeholder="10.130.60.100" />
                  </label>
                  <label>PXE DHCP range end
                    <el-input v-model="buildIronicDhcpRangeEnd" placeholder="10.130.60.180" />
                  </label>
                  <label>DHCP gateway (optional)
                    <el-input v-model="buildIronicDhcpGatewayAddress" placeholder="10.130.60.1" />
                  </label>
                  <label>DHCP DNS address (optional)
                    <el-input v-model="buildIronicDhcpDnsAddress" placeholder="10.130.60.1" />
                  </label>
                </div>
                <el-switch v-model="buildIronicDhcpServeDns" active-text="Serve DNS on provisioning network" />
              </template>
              <p>Payload template sent to the platform (it normalised and forwards it to the EPH):</p>
              <pre class="ironic-template">{{ ironicTemplate }}</pre>
              <div class="ironic-prefill-note">
                <strong>Platform-rendered Ironic template</strong>
                <small v-if="ironicPreview?.provisioning_network">
                  Provisioning network {{ ironicPreview.provisioning_network }} · defaults:
                  {{ ironicPreview.defaults_sources.join(", ") || "none" }}
                </small>
                <small v-if="ironicPreview">
                  Operator-owned fields: {{ ironicPreview.manual_fields.join(", ") }}
                </small>
                <small
                  v-for="warning in ironicPreview?.warnings || []"
                  :key="'ironic-template-' + warning"
                  class="readiness-blocked"
                >{{ warning }}</small>
                <small v-if="ironicPreviewError" class="readiness-blocked">{{ ironicPreviewError }}</small>
                <pre v-if="ironicPreview" class="ironic-template">{{ JSON.stringify({ ironic: ironicPreview.configuration }, null, 2) }}</pre>
              </div>
            </template>
            <el-divider content-position="left">Node time synchronization</el-divider>
            <p>
              Control-plane nodes sync to upstream NTP and serve the worker network planes.
              Workers sync only to Ironic internal NTP addresses; no external fallback is allowed.
            </p>
            <label>Control-plane upstream NTP (comma separated)
              <el-input v-model="buildNtpUpstream" placeholder="10.10.0.1, ntp.example.com" />
            </label>
            <label>Worker Ironic NTP addresses (comma separated)
              <el-input v-model="buildNtpIronic" placeholder="10.20.0.10, 10.30.0.10, 10.40.0.10, 10.50.0.10" />
            </label>
            <small>
              Worker network planes from the saved profile:
              {{ workerNtpNetworks.join(", ") || "none saved" }}
            </small>
            <label>Network profile override (optional JSON)
              <el-input
                v-model="buildNetworkProfile"
                type="textarea"
                :rows="6"
                spellcheck="false"
                placeholder="Leave empty to use the saved project infrastructure network profile."
              />
            </label>
            <el-divider content-position="left">Rook-Ceph storage addon</el-divider>
            <p>
              Control traffic stays on the control network. CNF/application data uses the data or
              SR-IOV network. Ceph replication uses the internal storage network and Ceph public
              traffic uses the external storage network; all four CIDRs must not overlap.
            </p>
            <el-switch v-model="buildStorageEnabled" active-text="Deploy Rook-Ceph" />
            <template v-if="buildStorageEnabled">
              <div class="replica-fields">
                <label>Rook version
                  <el-input v-model="buildRookVersion" placeholder="v1.17.4" />
                </label>
                <label>Ceph image
                  <el-input v-model="buildCephImage" placeholder="quay.io/ceph/ceph:v19.2.2" />
                </label>
              </div>
              <div class="replica-fields">
                <label>Internal network name
                  <el-input v-model="buildStorageInternalName" />
                </label>
                <label>Internal interface
                  <el-input v-model="buildStorageInternalInterface" placeholder="eno5" />
                </label>
                <label>Internal CIDR
                  <el-input v-model="buildStorageInternalCidr" placeholder="192.168.60.0/24" />
                </label>
              </div>
              <div class="replica-fields">
                <label>External network name
                  <el-input v-model="buildStorageExternalName" />
                </label>
                <label>External interface
                  <el-input v-model="buildStorageExternalInterface" placeholder="eno6" />
                </label>
                <label>External CIDR
                  <el-input v-model="buildStorageExternalCidr" placeholder="192.168.61.0/24" />
                </label>
              </div>
              <label>Storage nodes JSON
                <el-input
                  v-model="buildStorageNodes"
                  type="textarea"
                  :rows="4"
                  spellcheck="false"
                  placeholder='[{"name": "worker-0", "devices": ["/dev/nvme0n1"]}]'
                />
              </label>
            </template>
            <div class="replica-fields">
              <label>Control plane replicas
                <el-input-number v-model="buildControlPlaneReplicas" :min="1" :max="9" />
              </label>
              <label>Worker replicas
                <el-input-number v-model="buildWorkerReplicas" :min="0" :max="1000" />
              </label>
            </div>
            <el-button
              type="primary"
              plain
              :loading="submitting"
              :disabled="!buildClusterName.trim() || !buildKubernetesVersion.trim()"
              @click="generateClusterPlan"
            >
              Generate cluster plan
            </el-button>
          </div>
          <div class="infra-form">
            <label>Typed command
              <el-select v-model="commandType">
                <el-option v-for="item in availableCommands" :key="item" :label="item" :value="item" />
              </el-select>
            </label>
            <label>JSON payload
              <el-input v-model="commandPayload" type="textarea" :rows="8" spellcheck="false" />
            </label>
            <el-button type="primary" :loading="submitting" :disabled="selectedNode.status === 'revoked'" @click="dispatchCommand">
              Dispatch command
            </el-button>
          </div>
          <div class="memory-panel">
            <div class="infra-panel-heading">
              <h4>Agent memory</h4>
              <el-tag size="small" effect="plain">learned on the node</el-tag>
            </div>
            <p class="memory-copy">
              Query the durable experience store that drives repair ranking and quarantine. Nothing here is
              fabricated by the platform: the Agent answers from its own local memory.
            </p>
            <div class="memory-controls">
              <el-input v-model="memoryQuery" placeholder="Script name, for example pre.sh" clearable />
              <el-select v-model="memoryOutcome" placeholder="Any outcome" clearable style="width: 140px">
                <el-option label="Any outcome" value="" />
                <el-option label="Succeeded" value="succeeded" />
                <el-option label="Failed" value="failed" />
              </el-select>
              <el-button :loading="memoryBusy" @click="runMemory('stats')">Refresh memory</el-button>
              <el-button :loading="memoryBusy" @click="runMemory('recall')">Recall</el-button>
              <el-button :loading="memoryBusy" @click="runMemory('export')">Export lessons</el-button>
            </div>
            <small v-if="memoryStatus" class="memory-status">{{ memoryStatus }}</small>
            <pre v-if="memoryStats" class="memory-json">{{ JSON.stringify(memoryStats, null, 2) }}</pre>
            <div v-if="memoryExperiences.length" class="memory-list">
              <article v-for="(experience, index) in memoryExperiences" :key="String(experience.id ?? index)">
                <strong>{{ experience.script || "unknown script" }} · {{ experience.phase || "any phase" }}</strong>
                <span>{{ experience.outcome || "unknown" }} · {{ experience.failure_signature || "no signature" }}</span>
                <small>{{ experience.fix || experience.detail || "no recorded fix" }}</small>
              </article>
            </div>
            <el-empty
              v-else-if="!memoryStats && !memoryStatus"
              description="Refresh to inspect the Agent's own memory"
              :image-size="56"
            />
            <div class="memory-transfer">
              <el-button size="small" :disabled="!memoryLessons" @click="downloadLessons">
                {{ t("Download lessons") }}
              </el-button>
              <label class="memory-import">
                <input type="file" accept=".json,application/json" style="display: none" @change="readLessonFile" />
                <span>{{ memoryImportFileName || t("Choose lesson JSON") }}</span>
              </label>
              <el-button size="small" type="primary" plain :loading="memoryImportBusy" :disabled="!memoryImportText" @click="importLessons">
                {{ t("Import and review") }}
              </el-button>
            </div>
          </div>
          <div class="memory-panel">
            <div class="infra-panel-heading">
              <h4>Failure diagnosis</h4>
              <el-tag size="small" effect="plain">learned repairs</el-tag>
            </div>
            <p class="memory-copy">
              The Agent derives a failure signature, recalls its own failed attempts and ranks repair scripts by
              past success. A repair is marked trusted only after it has succeeded without later failures.
            </p>
            <div class="memory-controls">
              <el-input v-model="diagnosisScript" placeholder="Script name" style="max-width: 150px" />
              <el-input v-model="diagnosisErrorCode" placeholder="Error code" style="max-width: 150px" />
              <el-button :loading="diagnosisBusy" @click="runDiagnosis">Diagnose failure</el-button>
            </div>
            <label class="diagnosis-stderr">
              Optional stderr
              <el-input v-model="diagnosisStderr" type="textarea" :rows="2" placeholder="Last lines from the failed script" />
            </label>
            <small v-if="diagnosisStatus" class="memory-status">{{ diagnosisStatus }}</small>
            <template v-if="diagnosisResult">
              <p class="diagnosis-signature">
                Signature <code>{{ diagnosisResult.signature || "not derivable" }}</code>
                <el-tag v-if="diagnosisResult.trusted_repair" type="success" size="small">trusted repair available</el-tag>
              </p>
              <div v-if="Array.isArray(diagnosisResult.suggested_repairs) && diagnosisResult.suggested_repairs.length" class="memory-list">
                <article v-for="(repair, index) in diagnosisResult.suggested_repairs" :key="index">
                  <strong>{{ (repair as Record<string, unknown>).repair_script || "repair" }}</strong>
                  <span>
                    {{ Number((repair as Record<string, unknown>).successes ?? 0) }} successes ·
                    {{ Number((repair as Record<string, unknown>).failures ?? 0) }} failures ·
                    {{ (repair as Record<string, unknown>).trusted ? "trusted" : "unproven" }}
                  </span>
                </article>
              </div>
              <div v-if="Array.isArray(diagnosisResult.recent_failures) && diagnosisResult.recent_failures.length" class="memory-list">
                <article v-for="(failure, index) in diagnosisResult.recent_failures" :key="index">
                  <strong>{{ (failure as Record<string, unknown>).script || "unknown script" }} · {{ (failure as Record<string, unknown>).phase || "any phase" }}</strong>
                  <span>{{ (failure as Record<string, unknown>).outcome || "failed" }} · {{ (failure as Record<string, unknown>).failure_signature || "no signature" }}</span>
                </article>
              </div>
              <el-empty v-else description="No learned repair matches this failure yet" :image-size="44" />
            </template>
          </div>
          <div class="deployment-list">
            <div class="infra-panel-heading">
              <h4>Cluster delivery plans</h4>
              <span>{{ deployments.length }} recent</span>
            </div>
            <article v-for="deployment in deployments" :key="deployment.id" class="deployment-card">
              <div class="command-topline">
                <strong>{{ deployment.cluster_name }} · {{ deployment.kubernetes_version }}</strong>
                <el-tag :type="statusType(deployment.status)" size="small">{{ deployment.status }}</el-tag>
              </div>
              <small>{{ formatTime(deployment.created_at) }} · EPH {{ deployment.eph_node_id.slice(0, 8) }}</small>
              <div v-if="deployment.plan_result" class="plan-result">
                <span>Plan hash: {{ deployment.plan_hash || "not generated" }}</span>
                <small v-if="deployment.preflight_result?.network_defaults?.sriov_pci_sources">
                  SR-IOV PCI filled from inventory:
                  {{ Object.keys(deployment.preflight_result.network_defaults.sriov_pci_sources).join(", ") || "none" }}
                </small>
                <small
                  v-if="deployment.preflight_result?.network_defaults?.bmc_network"
                  :class="
                    deployment.preflight_result.network_defaults.bmc_network.ok
                      ? ''
                      : 'readiness-blocked'
                  "
                >
                  BMC fabric:
                  {{
                    deployment.preflight_result.network_defaults.bmc_network.subnets.join(", ") ||
                    "no control subnet declared"
                  }}
                  ·
                  {{ deployment.preflight_result.network_defaults.bmc_network.machines.length }}
                  BMC(s) checked
                </small>
                <small
                  v-for="warning in deployment.preflight_result?.network_defaults?.warnings || []"
                  :key="'net-' + warning"
                  class="readiness-blocked"
                >{{ warning }}</small>
                <pre
                  v-if="ephNetworkDocument(deployment)"
                  class="ironic-template"
                >{{ ephNetworkDocument(deployment) }}</pre>
                <p v-if="deployment.plan_result.network_profile">Dual-network profile passed input validation. Runtime dataplane connectivity remains a separate check.</p>
                <el-tag
                  :type="ironicWorkloadConfigured(deployment.spec) ? 'success' : 'warning'"
                  size="small"
                >
                  {{ ironicWorkloadConfigured(deployment.spec) ? "Ironic CR configured" : "Ironic CR missing" }}
                </el-tag>
                <el-tag
                  :type="deployment.plan_result.adapter_enabled === true ? 'success' : 'warning'"
                  size="small"
                >
                  {{ deployment.plan_result.adapter_enabled === true ? "Adapter enabled" : "Apply adapter disabled" }}
                </el-tag>
                <ul
                  v-if="deployment.preflight_result?.ironic_workload?.warnings?.length"
                  class="readiness-blocked"
                >
                  <li
                    v-for="warning in deployment.preflight_result.ironic_workload.warnings"
                    :key="warning"
                  >Ironic workload: {{ warning }}</li>
                </ul>
                <div class="eph-preflight">
                  <div class="command-topline">
                    <strong>EPH preflight</strong>
                    <el-button
                      size="small"
                      :loading="ephPreflightSyncing[deployment.id] === true"
                      @click="syncEphPreflight(deployment)"
                    >Sync EPH preflight</el-button>
                  </div>
                  <template v-if="deployment.preflight_result?.eph_preflight">
                    <el-tag
                      :type="ephPreflightVerdict(deployment.preflight_result.eph_preflight).tone"
                      size="small"
                    >
                      {{ ephPreflightVerdict(deployment.preflight_result.eph_preflight).label }}
                    </el-tag>
                    <small
                      v-if="ephPreflightVerdict(deployment.preflight_result.eph_preflight).detail"
                      class="readiness-blocked"
                    >{{ ephPreflightVerdict(deployment.preflight_result.eph_preflight).detail }}</small>
                    <small>
                      Observed {{ formatTime(deployment.preflight_result.eph_preflight.observed_at) }}
                      · Synced {{ formatTime(deployment.preflight_result.eph_preflight.synced_at) }}
                      <template v-if="deployment.preflight_result.eph_preflight.reason">
                        · {{ deployment.preflight_result.eph_preflight.reason }}
                      </template>
                    </small>
                    <ul
                      v-if="snapshotWarnings(deployment.preflight_result.eph_preflight).length"
                      class="readiness-blocked"
                    >
                      <li
                        v-for="warning in snapshotWarnings(deployment.preflight_result.eph_preflight)"
                        :key="'eph-' + warning"
                      >EPH preflight: {{ warning }}</li>
                    </ul>
                  </template>
                  <small v-else>Runtime EPH warnings are not synced yet.</small>
                  <small v-if="ephPreflightErrors[deployment.id]" class="readiness-blocked">
                    {{ ephPreflightErrors[deployment.id] }}
                  </small>
                </div>
                <div class="eph-preflight">
                  <div class="command-topline">
                    <strong>BMH inventory</strong>
                    <el-button
                      size="small"
                      :loading="bmhSyncBusy[deployment.id] === true"
                      @click="syncBmhInventory(deployment)"
                    >Sync BMH inspection</el-button>
                  </div>
                  <template v-if="deployment.preflight_result?.bmh_inventory_sync">
                    <el-tag
                      :type="bmhInventoryVerdict(deployment.preflight_result.bmh_inventory_sync).tone"
                      size="small"
                    >
                      {{ bmhInventoryVerdict(deployment.preflight_result.bmh_inventory_sync).label }}
                    </el-tag>
                    <small
                      v-if="bmhInventoryVerdict(deployment.preflight_result.bmh_inventory_sync).detail"
                      class="readiness-blocked"
                    >{{ bmhInventoryVerdict(deployment.preflight_result.bmh_inventory_sync).detail }}</small>
                    <small>
                      Observed {{ formatTime(deployment.preflight_result.bmh_inventory_sync.observed_at) }}
                      · Synced {{ formatTime(deployment.preflight_result.bmh_inventory_sync.synced_at) }}
                      <template v-if="deployment.preflight_result.bmh_inventory_sync.reason">
                        · {{ deployment.preflight_result.bmh_inventory_sync.reason }}
                      </template>
                    </small>
                    <ul
                      v-if="deployment.preflight_result.bmh_inventory_sync.unmatched.length"
                      class="readiness-blocked"
                    >
                      <li
                        v-for="name in deployment.preflight_result.bmh_inventory_sync.unmatched"
                        :key="'bmh-' + name"
                      >BMH unmatched: {{ name }}</li>
                    </ul>
                  </template>
                  <small v-else>BMH inspection is not synced yet.</small>
                  <small v-if="bmhSyncErrors[deployment.id]" class="readiness-blocked">
                    {{ bmhSyncErrors[deployment.id] }}
                  </small>
                </div>
                <ul v-if="missingRequirements(deployment).length">
                  <li v-for="item in missingRequirements(deployment)" :key="item">{{ item }}</li>
                </ul>
                <p v-else>Input prerequisites are complete. Compatibility and real provisioning are still separate gates.</p>
              </div>
              <div
                v-if="deployment.status === 'workers_ready' && deployment.plan_result?.adapter_enabled === true && deployment.plan_result?.provisioning_completed === true"
                class="target-postflight-row"
              >
                <el-select
                  v-model="deploymentTargetNodeIds[deployment.id]"
                  size="small"
                  placeholder="Target Cluster Agent"
                >
                  <el-option
                    v-for="node in availableTargetNodes.filter((item) => !item.cluster_name || item.cluster_name === deployment.cluster_name)"
                    :key="node.id"
                    :label="node.name + ' · ' + (node.cluster_name || 'unassigned')"
                    :value="node.id"
                  />
                </el-select>
                <el-button
                  size="small"
                  type="success"
                  plain
                  :disabled="!deploymentTargetNodeIds[deployment.id]"
                  :loading="submitting"
                  @click="runTargetPostflight(deployment)"
                >Run target postflight</el-button>
              </div>
              <el-button
                v-if="['preflight_queued', 'planning', 'plan_ready'].includes(deployment.status)"
                size="small"
                text
                type="danger"
                @click="cancelDeployment(deployment)"
              >
                Cancel plan
              </el-button>
            </article>
            <el-empty v-if="!deployments.length" description="No cluster plan workflows created" :image-size="56" />
          </div>
          <div class="command-list">
            <div class="infra-panel-heading"><h4>Command history</h4><span>{{ commands.length }} recent</span></div>
            <article v-for="command in commands" :key="command.id" class="command-card">
              <div class="command-topline">
                <strong>{{ command.command_type }}</strong>
                <el-tag :type="statusType(command.status)" size="small">{{ command.status }}</el-tag>
              </div>
              <small>{{ formatTime(command.created_at) }} · attempts {{ command.attempts }}</small>
              <p v-if="command.error" class="command-error">{{ command.error.code || "Execution failed" }}</p>
              <pre v-if="command.result">{{ JSON.stringify(command.result, null, 2) }}</pre>
              <div v-if="command.status === 'waiting_approval'" class="approval-row">
                <code>{{ command.plan_hash }}</code>
                <el-button size="small" type="warning" :loading="submitting" @click="approveCommand(command)">
                  Approve plan hash
                </el-button>
                <el-button size="small" text type="danger" :loading="submitting" @click="cancelCommand(command)">
                  Cancel
                </el-button>
              </div>
              <div v-else-if="command.status === 'queued'" class="approval-row">
                <el-button size="small" text type="danger" :loading="submitting" @click="cancelCommand(command)">
                  Cancel before claim
                </el-button>
              </div>
            </article>
            <el-empty v-if="!commands.length" description="No commands dispatched yet" :image-size="60" />
          </div>
        </template>
      </section>
    </div>

    <div class="infra-security-note">
      <strong>Execution safety boundary</strong>
      <p>
        This release supports enrollment, heartbeat, durable command polling, lease-protected results,
        approval-hash verification, host preflight, cluster-plan dry run and read-only Kubernetes API
        inspection. Cluster creation, raw manifest application, arbitrary shell, BMC power operations
        and target-agent bootstrap are not enabled until the CAPI / Metal3 / Ironic compatibility matrix
        and execution adapters are verified.
      </p>
    </div>
  </section>
</template>

<style scoped>
.lld-import { display: grid; gap: 10px; padding: 14px; border: 1px solid #dbe4ef; border-radius: 12px; background: #f8fafc; }
.lld-import-head { display: flex; align-items: flex-start; justify-content: space-between; gap: 12px; }
.lld-import-head strong { color: #0f172a; }
.lld-import-head p { margin: 4px 0 0; color: #64748b; font-size: 13px; line-height: 1.5; }
.lld-import-row { display: flex; flex-wrap: wrap; align-items: center; gap: 8px; }
.lld-file-input { display: none; }
.lld-file-name { color: #64748b; font-size: 13px; }
</style>
