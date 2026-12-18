<script setup lang="ts">
import { computed, ref, watch } from "vue";
import { t } from "../i18n";
import { ElMessage, ElMessageBox } from "element-plus";
import {
  createAgentCommand,
  createNetworkFabricSwitchCredential,
  getAgentCommands,
  getNetworkFabricDeployment,
} from "../services/api";

type Agent = { id: string; name: string; status: string };

const props = defineProps<{ agents: Agent[]; tenantId?: string; projectId?: string }>();

const agentId = ref("");
const busy = ref(false);
const error = ref("");
const result = ref<Record<string, unknown> | null>(null);
const deploymentId = ref(`nf-${Date.now().toString(36)}`);
const approvalId = ref("");

const onlineAgents = computed(() => props.agents.filter((agent) => agent.status === "online"));

watch(
  onlineAgents,
  (agents) => {
    if (!agentId.value && agents.length) agentId.value = agents[0].id;
  },
  { immediate: true },
);

type Plane = {
  enabled: boolean;
  interface: string;
  service_interface: string;
  vrf: string;
  cidr: string;
  gateway: string;
  mtu: number;
  service_pool: string;
  advertise: boolean;
  auto_assign: boolean;
};

const planes = ref<Record<"external_data" | "ovs_dpdk" | "roce_v2", Plane>>({
  external_data: {
    enabled: true,
    interface: "bond-data",
    service_interface: "",
    vrf: "vrf-external",
    cidr: "10.10.10.0/24",
    gateway: "10.10.10.1",
    mtu: 1500,
    service_pool: "10.10.20.0/24",
    advertise: true,
    auto_assign: true,
  },
  ovs_dpdk: {
    enabled: false,
    interface: "bond-dpdk",
    service_interface: "bond-data",
    vrf: "vrf-dpdk",
    cidr: "10.20.10.0/24",
    gateway: "10.20.10.1",
    mtu: 9000,
    service_pool: "",
    advertise: false,
    auto_assign: false,
  },
  roce_v2: {
    enabled: false,
    interface: "bond-roce",
    service_interface: "",
    vrf: "vrf-roce",
    cidr: "10.30.10.0/24",
    gateway: "10.30.10.1",
    mtu: 9000,
    service_pool: "",
    advertise: false,
    auto_assign: false,
  },
});

const bgp = ref({ local_asn: 65010 });
const peers = ref([
  {
    name: "dc-gateway-business",
    plane: "external_data",
    node_name: "",
    local_ip: "10.10.10.11",
    peer_ip: "10.10.10.1",
    peer_asn: 65000,
    peer_type: "external",
    vrf: "vrf-external",
    bfd: true,
    peer_group: "leaf-to-spine",
  },
]);
const peerGroups = ref([
  {
    name: "leaf-to-spine",
    peer_asn: 65010,
    keepalive_seconds: 3,
    hold_seconds: 9,
    bfd_enabled: true,
    address_families: ["ipv4"],
  },
]);
watch(
  () => bgp.value.local_asn,
  (localAsn) => {
    for (const group of peerGroups.value) group.peer_asn = localAsn;
  },
);
watch(
  peerGroups,
  (groups) => {
    const names = new Set(groups.map((group) => group.name));
    const fallback = groups[0]?.name ?? "";
    for (const peer of peers.value) {
      if (peer.peer_group && !names.has(peer.peer_group)) peer.peer_group = fallback;
    }
  },
  { deep: true },
);
const activePeers = computed(() =>
  peers.value.filter((peer) => peer.plane === "external_data" && planes.value.external_data.enabled),
);

const switchBgp = ref({ vendor: "sonic", local_asn: 65000, router_id: "10.10.10.1" });
const switchManagement = ref({
  transport: "ssh",
  host: "",
  port: 22,
  username: "",
  credential_ref: "env:SWITCH_PASSWORD",
  private_key_ref: "",
  host_key_sha256: "",
  privilege: "sudo",
  rest_path: "/ins",
  verify_tls: true,
  ca_ref: "",
});
const primaryPeerNames = ref<string[]>([]);
const additionalSwitches = ref<Array<{
  id: string;
  role: string;
  vendor: string;
  local_asn: number;
  router_id: string;
  transport: string;
  host: string;
  port: number;
  username: string;
  credential_ref: string;
  private_key_ref: string;
  host_key_sha256: string;
  privilege: string;
  rest_path: string;
  verify_tls: boolean;
  ca_ref: string;
  peer_names: string[];
  loopback: string;
  password: string;
  saving_password: boolean;
}>>([]);

const fabricTopologyEnabled = ref(false);
const fabricLinks = ref<Array<{
  id: string;
  cidr: string;
  device_a: string;
  interface_a: string;
  ip_a: string;
  device_b: string;
  interface_b: string;
  ip_b: string;
}>>([]);
const fabricTopologyDevices = computed(() =>
  additionalSwitches.value.filter((device) => ["spine", "leaf", "border_leaf"].includes(device.role)),
);
const fabricSpines = computed(() =>
  fabricTopologyDevices.value.filter((device) => device.role === "spine"),
);
const fabricClients = computed(() =>
  fabricTopologyDevices.value.filter((device) => ["leaf", "border_leaf"].includes(device.role)),
);

watch(
  () => ({
    spines: fabricSpines.value.map((device) => device.id),
    clients: fabricClients.value.map((device) => device.id),
  }),
  ({ spines, clients }) => {
    const allowedSpines = new Set(spines);
    const allowedClients = new Set(clients);
    fabricLinks.value = fabricLinks.value.filter(
      (link) => allowedSpines.has(link.device_a) && allowedClients.has(link.device_b),
    );
  },
);

const calicoBGPEnabled = ref(false);
const calicoASN = ref(64512);
const calicoMode = ref<"node_mesh" | "route_reflector">("node_mesh");
const calicoNodes = ref<Array<{
  name: string;
  role: "control_plane" | "worker";
  router_id: string;
  transport_ip: string;
  route_reflector: boolean;
}>>([]);
watch(
  () => switchBgp.value.local_asn,
  (localAsn) => {
    if (fabricTopologyEnabled.value) {
      for (const device of additionalSwitches.value) device.local_asn = localAsn;
    }
  },
);
watch(fabricTopologyEnabled, (enabled) => {
  if (enabled) {
    for (const device of additionalSwitches.value) device.local_asn = switchBgp.value.local_asn;
  }
});
watch(
  peers,
  (items) => {
    const names = new Set(items.map((peer) => peer.name));
    primaryPeerNames.value = [
      ...primaryPeerNames.value.filter((name) => names.has(name)),
      ...items.map((peer) => peer.name).filter((name) => !primaryPeerNames.value.includes(name)),
    ];
  },
  { deep: true, immediate: true },
);
const switchResult = ref<Record<string, unknown> | null>(null);
const switchPassword = ref("");
const savingCredential = ref(false);
const apiManager = ref("external_ha");

async function saveSwitchCredential() {
  if (!props.tenantId || !props.projectId) {
    ElMessage.error("Select a project before storing the switch password.");
    return;
  }
  const password = switchPassword.value;
  if (!password) {
    ElMessage.error("Enter the switch password first.");
    return;
  }
  savingCredential.value = true;
  try {
    const result = await createNetworkFabricSwitchCredential(
      props.tenantId,
      props.projectId,
      password,
    );
    switchManagement.value.credential_ref = result.credential_ref;
    switchPassword.value = "";
    ElMessage.success("Switch password stored. The agent receives it when it claims the command.");
  } catch (error) {
    ElMessage.error(error instanceof Error ? error.message : "Failed to store the switch password.");
  } finally {
    savingCredential.value = false;
  }
}

watch(
  () => switchManagement.value.transport,
  (transport) => {
    if (transport === "netconf") {
      switchManagement.value.port = 830;
      switchManagement.value.privilege = "direct";
    } else if (transport === "rest") {
      switchManagement.value.port = 443;
      switchManagement.value.privilege = "direct";
    } else {
      switchManagement.value.port = 22;
      switchManagement.value.privilege = "sudo";
    }
    if (transport === "rest" && switchBgp.value.vendor !== "cisco_nxos") {
      switchBgp.value.vendor = "cisco_nxos";
    }
    if (transport === "netconf" && switchBgp.value.vendor !== "cisco_ios") {
      switchBgp.value.vendor = "cisco_ios";
    }
  },
);

function switchManagementPayload(): Record<string, unknown> | null {
  if (!switchManagement.value.host.trim()) return null;
  return {
    transport: switchManagement.value.transport,
    host: switchManagement.value.host.trim(),
    port: switchManagement.value.port,
    username: switchManagement.value.username.trim(),
    credential_ref: switchManagement.value.credential_ref.trim(),
    private_key_ref: switchManagement.value.private_key_ref.trim() || undefined,
    host_key_sha256: switchManagement.value.host_key_sha256.trim() || undefined,
    privilege: switchManagement.value.privilege,
    rest_path: switchManagement.value.rest_path,
    verify_tls: switchManagement.value.verify_tls,
    ca_ref: switchManagement.value.ca_ref.trim() || undefined,
  };
}

function buildPayload(): Record<string, unknown> {
  const planePayload: Record<string, unknown> = {};
  for (const [name, plane] of Object.entries(planes.value)) {
    planePayload[name] = {
      enabled: plane.enabled,
      interface: plane.interface,
      service_interface: name === "ovs_dpdk" && plane.enabled ? (plane.service_interface || undefined) : undefined,
      vrf: plane.vrf,
      cidr: plane.cidr,
      gateway: plane.gateway,
      mtu: plane.mtu,
      service_pool: name === "external_data" && plane.service_pool ? { cidr: plane.service_pool } : null,
      advertise: name === "external_data" && Boolean(plane.service_pool) && plane.advertise,
      auto_assign: name === "external_data" && Boolean(plane.service_pool) && plane.auto_assign,
    };
  }
  return {
    network_fabric: {
      apiVersion: "infrastructure.ai/v1",
      kind: "NetworkFabric",
      spec: {
        enabled: true,
        change_approval_id: approvalId.value.trim() || undefined,
        addons: {
          metallb: { enabled: true, mode: "bgp", version: "v0.14.9", namespace: "metallb-system" },
          frr_k8s: { enabled: true, version: "v0.0.21", namespace: "frr-k8s-system" },
          ingress: { enabled: true, controller: "ingress-nginx", version: "v1.12.1" },
        },
        routing: {
          bgp: {
            local_asn: bgp.value.local_asn,
            router_id: activePeers.value[0]?.local_ip,
            peers: activePeers.value.map((peer) => ({
              ...peer,
              router_id: peer.local_ip,
              local_ip: peer.local_ip,
              peer_ip: peer.peer_ip,
              peer_asn: peer.peer_asn,
              bfd: { enabled: peer.bfd },
              address_families: ["ipv4"],
            })),
          },
        },
        planes: planePayload,
        ...(fabricTopologyEnabled.value ? {
          fabric_topology: {
            enabled: true,
            underlay_cidr: "10.254.0.0/16",
            loopback_cidr: "10.255.0.0/16",
            ibgp_mode: "spine_route_reflector",
            devices: fabricTopologyDevices.value.map((device) => ({
              id: device.id,
              role: device.role,
              loopback: device.loopback,
            })),
            links: fabricLinks.value.map((link) => ({
              id: link.id,
              cidr: link.cidr,
              endpoints: [
                { device_id: link.device_a, interface: link.interface_a, ip: link.ip_a },
                { device_id: link.device_b, interface: link.interface_b, ip: link.ip_b },
              ],
            })),
          },
        } : {}),
        ...(calicoBGPEnabled.value ? {
          calico_bgp: {
            local_asn: calicoASN.value,
            mode: calicoMode.value,
            expected_node_names: calicoNodes.value.map((node) => node.name.trim()),
            nodes: calicoNodes.value.map(({ route_reflector, ...node }) => ({
              ...node,
              name: node.name.trim(),
            })),
            route_reflectors: calicoMode.value === "route_reflector"
              ? calicoNodes.value.filter((node) => node.route_reflector).map((node) => node.name.trim())
              : [],
          },
        } : {}),
        switch_bgp: {
          enabled: true,
          vendor: switchBgp.value.vendor,
          local_asn: switchBgp.value.local_asn,
          router_id: switchBgp.value.router_id,
          peer_groups: peerGroups.value.map((group) => ({
            name: group.name.trim(),
            peer_asn: group.peer_asn,
            keepalive_seconds: group.keepalive_seconds,
            hold_seconds: group.hold_seconds,
            bfd_enabled: group.bfd_enabled,
            address_families: group.address_families,
          })),
          neighbors: activePeers.value.map((peer) => ({
            name: peer.name,
            plane: peer.plane,
            local_ip: peer.peer_ip,
            peer_ip: peer.local_ip,
            peer_asn: bgp.value.local_asn,
            peer_group: peer.peer_group || undefined,
          })),
          management: switchManagementPayload() ?? undefined,
          ...(additionalSwitches.value.length
            ? {
                devices: [
                  {
                    id: "gateway-01",
                    role: "gateway",
                    vendor: switchBgp.value.vendor,
                    local_asn: switchBgp.value.local_asn,
                    router_id: switchBgp.value.router_id,
                    management: switchManagementPayload(),
                    neighbors: switchDeviceNeighbors(primaryPeerNames.value),
                  },
                  ...additionalSwitches.value.map(additionalSwitchPayload),
                ],
              }
            : {}),
        },
        services: {
          kubernetes_api: { managed_by: apiManager.value },
          registry: { exposure: "internal_and_optional_external" },
        },
      },
    },
  };
}

function addPeer(): void {
  const index = peers.value.length + 1;
  const template = peers.value[0];
  peers.value.push({
    name: `dc-gateway-node-${index}`,
    plane: "external_data",
    node_name: "",
    local_ip: "",
    peer_ip: template?.peer_ip ?? "",
    peer_asn: template?.peer_asn ?? switchBgp.value.local_asn,
    peer_type: "external",
    vrf: "vrf-external",
    bfd: true,
    peer_group: peerGroups.value[0]?.name ?? "",
  });
}

function addFabricSwitch(): void {
  let index = additionalSwitches.value.length + 2;
  while (additionalSwitches.value.some((device) => device.id === `fabric-switch-${index}`)) index += 1;
  additionalSwitches.value.push({
    id: `fabric-switch-${index}`,
    role: "leaf",
    loopback: `10.255.0.${10 + index}/32`,
    vendor: switchBgp.value.vendor,
    local_asn: switchBgp.value.local_asn,
    router_id: "",
    transport: switchManagement.value.transport,
    host: "",
    port: switchManagement.value.port,
    username: switchManagement.value.username,
    credential_ref: switchManagement.value.credential_ref,
    private_key_ref: switchManagement.value.private_key_ref,
    host_key_sha256: switchManagement.value.host_key_sha256,
    privilege: switchManagement.value.privilege,
    rest_path: switchManagement.value.rest_path,
    verify_tls: switchManagement.value.verify_tls,
    ca_ref: switchManagement.value.ca_ref,
    peer_names: [],
    password: "",
    saving_password: false,
  });
}

async function saveFabricSwitchCredential(device: (typeof additionalSwitches.value)[number]): Promise<void> {
  if (!props.tenantId || !props.projectId) {
    ElMessage.error("Select a project before storing switch credentials.");
    return;
  }
  if (!device.password) {
    ElMessage.error("Enter the switch password first.");
    return;
  }
  device.saving_password = true;
  try {
    const stored = await createNetworkFabricSwitchCredential(
      props.tenantId,
      props.projectId,
      device.password,
    );
    device.credential_ref = stored.credential_ref;
    device.password = "";
    ElMessage.success(`Credential stored for ${device.id}.`);
  } catch (cause) {
    ElMessage.error(cause instanceof Error ? cause.message : "Failed to store switch credential.");
  } finally {
    device.saving_password = false;
  }
}

function removeFabricSwitch(id: string): void {
  additionalSwitches.value = additionalSwitches.value.filter((device) => device.id !== id);
}

function addFabricLink(): void {
  const spines = fabricSpines.value;
  const clients = fabricClients.value;
  if (!spines.length || !clients.length) {
    ElMessage.warning("Add at least one Spine and one Leaf / Border Leaf before creating links.");
    return;
  }
  let index = 0;
  let network = "";
  while (true) {
    const third = Math.floor(index / 128);
    const fourth = (index % 128) * 2;
    network = `10.254.${third}.${fourth}`;
    if (!fabricLinks.value.some((link) => link.cidr === `${network}/31`)) break;
    index += 1;
  }
  let linkNumber = index + 1;
  while (fabricLinks.value.some((link) => link.id === `fabric-link-${linkNumber}`)) linkNumber += 1;
  const third = Math.floor(index / 128);
  const fourth = (index % 128) * 2;
  fabricLinks.value.push({
    id: `fabric-link-${linkNumber}`,
    cidr: `${network}/31`,
    device_a: spines[0].id,
    interface_a: "Ethernet1/1",
    ip_a: network,
    device_b: clients[0].id,
    interface_b: "Ethernet1/1",
    ip_b: `10.254.${third}.${fourth + 1}`,
  });
}

function addCalicoNode(): void {
  calicoNodes.value.push({
    name: "",
    role: "worker",
    router_id: "",
    transport_ip: "",
    route_reflector: false,
  });
}

function removeFabricLink(id: string): void {
  fabricLinks.value = fabricLinks.value.filter((link) => link.id !== id);
}

function removeCalicoNode(selected: (typeof calicoNodes.value)[number]): void {
  calicoNodes.value = calicoNodes.value.filter((node) => node !== selected);
}

function switchDeviceNeighbors(peerNames: string[]): Record<string, unknown>[] {
  return activePeers.value
    .filter((peer) => peerNames.includes(peer.name))
    .map((peer) => ({
      name: peer.name,
      plane: peer.plane,
      local_ip: peer.peer_ip,
      peer_ip: peer.local_ip,
      peer_asn: bgp.value.local_asn,
      peer_group: peer.peer_group || undefined,
    }));
}

function additionalSwitchPayload(device: (typeof additionalSwitches.value)[number]): Record<string, unknown> {
  return {
    id: device.id.trim(),
    role: device.role,
    vendor: device.vendor,
    local_asn: device.local_asn,
    router_id: device.router_id.trim(),
    management: {
      transport: device.transport,
      host: device.host.trim(),
      port: device.port,
      username: device.username.trim(),
      credential_ref: device.credential_ref.trim(),
      private_key_ref: device.private_key_ref.trim() || undefined,
      host_key_sha256: device.host_key_sha256.trim() || undefined,
      privilege: device.privilege,
      rest_path: device.rest_path,
      verify_tls: device.verify_tls,
      ca_ref: device.ca_ref.trim() || undefined,
    },
    neighbors: switchDeviceNeighbors(device.peer_names),
  };
}

function addPeerGroup(): void {
  let index = peerGroups.value.length + 1;
  while (peerGroups.value.some((group) => group.name === `leaf-to-spine-${index}`)) index += 1;
  peerGroups.value.push({
    name: `leaf-to-spine-${index}`,
    peer_asn: bgp.value.local_asn,
    keepalive_seconds: 3,
    hold_seconds: 9,
    bfd_enabled: true,
    address_families: ["ipv4"],
  });
}

function removePeerGroup(name: string): void {
  if (activePeers.value.some((peer) => peer.peer_group === name)) {
    ElMessage.warning("Move all assigned peers to another group before removing this group.");
    return;
  }
  if (peerGroups.value.length <= 1) return;
  peerGroups.value = peerGroups.value.filter((group) => group.name !== name);
}

function removePeer(name: string): void {
  if (peers.value.length <= 1) return;
  peers.value = peers.value.filter((peer) => peer.name !== name);
}

function assignedAddresses(row: Record<string, unknown>): string {
  const addresses = row.assigned_addresses;
  return Array.isArray(addresses) ? addresses.join(", ") : "Pending";
}

function peerFor(plane: string) {
  return planes.value[plane as keyof typeof planes.value]?.enabled
    ? peers.value.find((peer) => peer.plane === plane)
    : undefined;
}

async function waitForCommand(
  id: string,
  agent = agentId.value,
): Promise<Record<string, unknown> | null> {
  if (!agent) return null;
  const deadline = Date.now() + 60000;
  while (Date.now() < deadline) {
    await new Promise((resolve) => window.setTimeout(resolve, 1500));
    const page = await getAgentCommands(agent);
    const command = page.results.find((entry) => entry.id === id);
    if (!command) continue;
    if (command.status === "failed" || command.status === "blocked") {
      const detail = command.error as Record<string, unknown> | null;
      error.value = String(detail?.code ?? detail?.detail ?? command.status);
      return null;
    }
    if (command.status === "succeeded") {
      return (command.result as Record<string, unknown> | null) ?? {};
    }
  }
  error.value = "Target Agent did not answer within 60s.";
  return null;
}

type NodeStatus = {
  agent: string;
  status: string;
  gate: boolean;
  missing: string[];
  detail: string;
};

const nodeStatus = ref<NodeStatus[]>([]);

async function refreshStatus(): Promise<void> {
  const deployment = deploymentId.value.trim();
  if (!deployment) {
    error.value = "Provide a deployment id.";
    return;
  }
  if (!props.tenantId || !props.projectId) {
    error.value = "Select a tenant and project before querying fabric state.";
    return;
  }
  busy.value = true;
  error.value = "";
  nodeStatus.value = [];
  try {
    const snapshot = await getNetworkFabricDeployment(props.tenantId, props.projectId, deployment);
    const reported = new Set<string>();
    for (const node of snapshot.nodes) {
      reported.add(node.node_id);
      const fabric = node.fabric;
      let status = "no answer";
      let detail = fabric?.bgp_observation_error ?? "";
      if (!fabric) {
        status = "no fabric record";
        detail = node.switch_bgp ? "switch BGP only" : "no fabric command recorded";
      } else if (fabric.command_status === "failed") {
        status = "failed";
        detail = fabric.error_code || "command failed";
      } else if (fabric.deployment_gate_ready) {
        status = "established";
      } else if (fabric.mode === "plan") {
        status = "planned";
      } else if (fabric.addon_ready) {
        status = "addons ready, BGP pending";
      }
      if (fabric && !detail && fabric.missing_bgp_peer_resources.length) {
        detail = "missing MetalLB BGPPeer resources: " + fabric.missing_bgp_peer_resources.join(", ");
      }
      if (fabric && !detail && fabric.missing_bfd_sessions.length) {
        detail = "BFD sessions not Up: " + fabric.missing_bfd_sessions.join(", ");
      }
      if (fabric && !detail && fabric.missing_bfd_profiles.length) {
        detail = "missing BFD profiles: " + fabric.missing_bfd_profiles.join(", ");
      }
      if (fabric && !detail && fabric.unadvertised_load_balancer_services.length) {
        detail = "LoadBalancer VIP routes missing on configured nodes: " +
          fabric.unadvertised_load_balancer_services
            .map((service) => {
              const nodes = Array.isArray(service.nodes) ? service.nodes.join(", ") : "unknown";
              return String(service.namespace) + "/" + String(service.name) + " (" + nodes + ")";
            })
            .join(", ");
      }
      if (fabric && !detail && fabric.bgp_missing_peers.length) {
        detail = "BGP sessions not established: " + fabric.bgp_missing_peers.join(", ");
      }
      const unreachable = fabric?.bgp_preflight?.unreachable ?? [];
      if (!detail && unreachable.length) {
        detail = "TCP/179 unreachable: " + unreachable.join(", ");
      }
      if (node.switch_bgp) {
        const switchState = node.switch_bgp;
        const switchText = switchState.gate_ready
          ? "Switch BGP verified"
          : switchState.command_status === "failed"
            ? "Switch BGP failed"
            : "Switch BGP not verified";
        detail = detail ? `${detail}; ${switchText}` : switchText;
      }
      nodeStatus.value.push({
        agent: node.node_name || node.node_id,
        status,
        gate: Boolean(fabric?.deployment_gate_ready),
        missing: fabric?.bgp_missing_peers ?? [],
        detail,
      });
    }
    for (const agent of props.agents.filter((agent) => agent.status === "online")) {
      if (!reported.has(agent.id)) {
        nodeStatus.value.push({
          agent: agent.name,
          status: "no record",
          gate: false,
          missing: [],
          detail: "No fabric command has been recorded for this node.",
        });
      }
    }
    const fabrics = snapshot.nodes
      .map((node) => node.fabric)
      .filter((fabric): fabric is NonNullable<typeof fabric> => Boolean(fabric));
    const serviceAssignments = new Map<string, Record<string, unknown>>();
    const observedPools = new Map<string, Record<string, unknown>>();
    const observedPeers = new Map<string, Record<string, unknown>>();
    for (const fabric of fabrics) {
      for (const service of fabric.load_balancer_services ?? []) {
        const key = `${String(service.namespace ?? "default")}/${String(service.name ?? "")}`;
        serviceAssignments.set(key, service);
      }
      for (const pool of fabric.metallb_pools ?? []) {
        const key = String(pool.name ?? "");
        if (key) observedPools.set(key, pool);
      }
      for (const peer of fabric.metallb_bgp_peers ?? []) {
        const key = String(peer.name ?? "");
        if (key) observedPeers.set(key, peer);
      }
    }
    result.value = {
      network_fabric_mode: "status",
      network_fabric_deployment_gate_ready:
        fabrics.length > 0 && fabrics.every((fabric) => fabric.deployment_gate_ready),
      network_fabric_plan_sha256: fabrics[0]?.plan_sha256 ?? "",
      bgp_missing_peers: [...new Set(fabrics.flatMap((fabric) => fabric.bgp_missing_peers ?? []))],
      bgp_sessions: fabrics.flatMap((fabric) => fabric.bgp_sessions ?? []),
      network_fabric_load_balancer_services: Array.from(serviceAssignments.values()),
      network_fabric_pools: Array.from(observedPools.values()),
      network_fabric_bgp_peers: Array.from(observedPeers.values()),
      network_fabric_switch_devices: snapshot.nodes.flatMap((node) => node.switch_bgp?.devices ?? []),
      network_fabric_switch_fleet_verified: snapshot.nodes
        .filter((node) => node.switch_bgp)
        .every((node) => Boolean(node.switch_bgp?.verified)),
      network_fabric_switch_failed_devices: snapshot.nodes
        .map((node) => node.switch_bgp?.failed_device)
        .filter((device): device is string => typeof device === "string" && device.length > 0),
      network_fabric_frr_node_states: fabrics.flatMap((fabric) => fabric.frr_node_states ?? []),
      network_fabric_unadvertised_load_balancer_services: fabrics.flatMap(
        (fabric) => fabric.unadvertised_load_balancer_services ?? [],
      ),
    };
    if (!snapshot.node_count) {
      error.value = "No fabric command has been recorded for this deployment id.";
    }
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : String(cause);
  } finally {
    busy.value = false;
  }
}

async function run(action: "plan" | "execute"): Promise<void> {
  if (
    activePeers.value.some(
      (peer) =>
        !peer.name.trim() ||
        !peer.node_name.trim() ||
        !peer.local_ip.trim() ||
        !peer.peer_ip.trim(),
    )
  ) {
    error.value = "Complete each BGP peer name, Kubernetes node, bond-data IP and gateway IP.";
    return;
  }
  if (!agentId.value) {
    error.value = "Select an online Target Agent first.";
    return;
  }
  if (action === "execute") {
    if (!approvalId.value.trim()) {
      error.value = "A change approval id is required for Execute.";
      return;
    }
    await ElMessageBox.confirm(
      `Apply Network Fabric on ${deploymentId.value} with ${approvalId.value}?`,
      "Execute Network Fabric",
      { type: "warning" },
    );
  }
  busy.value = true;
  error.value = "";
  result.value = null;
  try {
    const payload = buildPayload();
    const submitted = await createAgentCommand(
      agentId.value,
      action === "plan" ? "target.network.fabric.plan" : "target.network.fabric.apply",
      { ...payload, deployment_id: deploymentId.value, change_approval_id: approvalId.value.trim() },
    );
    result.value = await waitForCommand(submitted.id);
    if (result.value) {
      ElMessage.success(action === "plan" ? "Plan rendered." : "Network Fabric applied.");
    }
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : String(cause);
  } finally {
    busy.value = false;
  }
}

async function runSwitch(action: "apply" | "status"): Promise<void> {
  if (
    activePeers.value.some(
      (peer) =>
        !peer.name.trim() ||
        !peer.node_name.trim() ||
        !peer.local_ip.trim() ||
        !peer.peer_ip.trim(),
    )
  ) {
    error.value = "Complete each per-node BGP peer before configuring switch neighbors.";
    return;
  }
  if (!agentId.value) {
    error.value = "Select an online Target Agent first.";
    return;
  }
  if (
    additionalSwitches.value.length &&
    (
      !switchManagement.value.host.trim() ||
      !switchManagement.value.username.trim() ||
      !switchManagement.value.credential_ref.trim() ||
      (switchManagement.value.transport !== "rest" && !switchManagement.value.host_key_sha256.trim())
    )
  ) {
    error.value = "The primary switch needs a management endpoint, credential reference and pinned host key.";
    return;
  }
  if (additionalSwitches.value.some((device) =>
    !device.id.trim() || !device.router_id.trim() || !device.host.trim() ||
    !device.username.trim() || !device.credential_ref.trim() ||
    (device.transport !== "rest" && !device.host_key_sha256.trim()) ||
    !device.peer_names.length
  )) {
    error.value = "Complete each switch inventory row, management security settings and at least one BGP peer assignment.";
    return;
  }
  if (additionalSwitches.value.length) {
    const covered = new Set([
      ...primaryPeerNames.value,
      ...additionalSwitches.value.flatMap((device) => device.peer_names),
    ]);
    if (activePeers.value.some((peer) => !covered.has(peer.name))) {
      error.value = "Every configured BGP peer must be assigned to at least one fabric switch.";
      return;
    }
  }
  if (
    !switchManagement.value.host.trim() ||
    !switchManagement.value.username.trim() ||
    (switchManagement.value.transport !== "rest" &&
      !switchManagement.value.host_key_sha256.trim())
  ) {
    error.value =
      switchManagement.value.transport === "rest"
        ? "Switch management host and username are required."
        : "Switch management host, username and pinned host key are required.";
    return;
  }
  if (action === "apply") {
    if (!approvalId.value.trim()) {
      error.value = "A change approval id is required to apply switch BGP.";
      return;
    }
    await ElMessageBox.confirm(
      `Apply BGP to ${additionalSwitches.value.length + 1} fabric switch(es) under ${approvalId.value}?`,
      "Apply switch BGP",
      { type: "warning" },
    );
  }
  busy.value = true;
  error.value = "";
  switchResult.value = null;
  try {
    const payload = buildPayload();
    const submitted = await createAgentCommand(
      agentId.value,
      action === "apply"
        ? "target.network.fabric.switch.apply"
        : "target.network.fabric.switch.status",
      { ...payload, deployment_id: deploymentId.value.trim(), change_approval_id: approvalId.value.trim() },
    );
    switchResult.value = await waitForCommand(submitted.id);
    if (switchResult.value) {
      ElMessage.success(
        action === "apply"
          ? (additionalSwitches.value.length ? "Fabric BGP batch applied." : "Switch BGP applied.")
          : "Switch BGP checked.",
      );
    }
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : String(cause);
  } finally {
    busy.value = false;
  }
}

const planGate = computed(() => Boolean(result.value?.network_fabric_deployment_gate_ready));
const sessions = computed(() => (result.value?.bgp_sessions as Array<Record<string, unknown>>) ?? []);
const missingPeers = computed(() => (result.value?.bgp_missing_peers as string[]) ?? []);
const switchFleetDevices = computed(
  () => (switchResult.value?.switch_fabric_devices as Array<Record<string, unknown>>) ?? [],
);
const switchSessions = computed(() => {
  if (switchFleetDevices.value.length) {
    return switchFleetDevices.value.flatMap((device) =>
      ((device.switch_bgp_sessions as Array<Record<string, unknown>>) ?? []).map((session) => ({
        ...session,
        device_id: device.switch_device_id,
      })),
    );
  }
  return (switchResult.value?.switch_bgp_sessions as Array<Record<string, unknown>>) ?? [];
});
const switchMissing = computed(() => {
  if (switchFleetDevices.value.length) {
    return switchFleetDevices.value.flatMap((device) =>
      ((device.switch_bgp_missing_peers as string[]) ?? []).map((peer) =>
        `${String(device.switch_device_id)}/${peer}`,
      ),
    );
  }
  return (switchResult.value?.switch_bgp_missing_peers as string[]) ?? [];
});
const switchVerified = computed(() =>
  Boolean(switchResult.value?.switch_fabric_verified ?? switchResult.value?.switch_bgp_verified),
);
const switchText = computed(
  () => ((result.value?.switch_bgp_config as Record<string, string> | undefined)?.text ?? ""),
);
const renderedObjects = computed(
  () => (result.value?.network_fabric_rendered_objects as Array<Record<string, string>>) ?? [],
);
const loadBalancerServices = computed(
  () =>
    (result.value?.network_fabric_load_balancer_services as Array<Record<string, unknown>>) ?? [],
);
const metallbPools = computed(
  () => (result.value?.network_fabric_pools as Array<Record<string, unknown>>) ?? [],
);
const metallbPeers = computed(
  () => (result.value?.network_fabric_bgp_peers as Array<Record<string, unknown>>) ?? [],
);
const calicoBGPStatus = computed(
  () => (result.value?.network_fabric_calico_bgp as Record<string, unknown> | undefined) ?? undefined,
);
const calicoNodeRows = computed(() =>
  Array.isArray(calicoBGPStatus.value?.nodes)
    ? (calicoBGPStatus.value.nodes as string[]).map((name) => ({ name }))
    : [],
);
const calicoPeerRows = computed(() =>
  Array.isArray(calicoBGPStatus.value?.peers)
    ? (calicoBGPStatus.value.peers as string[]).map((name) => ({ name }))
    : [],
);
const observedSwitchDevices = computed(
  () => switchFleetDevices.value.length
    ? switchFleetDevices.value
    : (result.value?.network_fabric_switch_devices as Array<Record<string, unknown>>) ?? [],
);
const failedSwitchDevices = computed(() => {
  const failed = switchResult.value?.switch_fabric_failed_device;
  if (typeof failed === "string" && failed) return [failed];
  return (result.value?.network_fabric_switch_failed_devices as string[]) ?? [];
});
const pendingLoadBalancerServices = computed(
  () => loadBalancerServices.value.filter((service) => service.pending),
);
</script>

<template>
  <section class="fleet-panel network-fabric-panel">
    <div class="fleet-panel-head">
      <div>
        <h3>Network Fabric</h3>
        <p class="fleet-hint">
          MetalLB LoadBalancer IP pool and BGP advertisement use bond-data. bond-control is management;
          bond-dpdk and bond-roce stay isolated from LoadBalancer VIP routing.
        </p>
      </div>
      <div class="nf-actions">
        <el-select v-model="agentId" size="small" placeholder="Target Agent" style="width: 240px">
          <el-option
            v-for="agent in onlineAgents"
            :key="agent.id"
            :label="`${agent.name} · ${agent.status}`"
            :value="agent.id"
          />
        </el-select>
        <el-button size="small" :loading="busy" :disabled="!agentId" @click="run('plan')">
          Plan (read-only)
        </el-button>
        <el-button type="primary" size="small" :loading="busy" :disabled="!agentId" @click="run('execute')">
          Execute
        </el-button>
        <el-button size="small" :loading="busy" @click="refreshStatus">
          Refresh by deployment ID
        </el-button>
      </div>
    </div>

    <el-alert v-if="error" type="error" :title="error" show-icon :closable="false" />

    <div class="nf-grid">
      <article v-for="(plane, name) in planes" :key="name" class="addon-card nf-card">
        <div class="addon-card-head">
          <strong>{{ name }}</strong>
          <el-switch v-model="plane.enabled" size="small" :disabled="name === 'external_data'" />
        </div>
        <el-form label-position="top" size="small">
          <el-form-item :label="name === 'external_data' ? 'Business data NIC (Linux / OVS)' : name === 'ovs_dpdk' ? 'Dedicated DPDK NIC (VFIO)' : 'Dedicated RoCEv2 / RDMA NIC'">
            <el-input v-model="plane.interface" />
          </el-form-item>
          <el-form-item v-if="name === 'ovs_dpdk' && plane.enabled" label="Linux service interface">
            <el-input
              v-model="plane.service_interface"
              placeholder="bond-data (may equal external_data.interface)"
            />
            <p class="nf-peer">
              May share the ordinary business interface; must not use the DPDK VFIO or RoCE NIC.
            </p>
          </el-form-item>
          <el-form-item label="VRF">
            <el-input v-model="plane.vrf" />
          </el-form-item>
          <el-form-item label="Plane CIDR">
            <el-input v-model="plane.cidr" />
          </el-form-item>
          <el-form-item label="MTU">
            <el-input-number v-model="plane.mtu" :min="1280" :max="9216" controls-position="right" />
          </el-form-item>
          <el-form-item v-if="name === 'external_data'" label="MetalLB LoadBalancer IP pool CIDR">
            <el-input v-model="plane.service_pool" placeholder="10.10.20.0/24" />
          </el-form-item>
          <el-form-item v-if="name === 'external_data'">
            <el-checkbox v-model="plane.auto_assign" :disabled="!plane.service_pool">
              Automatically assign IPs to LoadBalancer Services
            </el-checkbox>
          </el-form-item>
          <el-form-item v-if="name === 'external_data'">
            <el-checkbox v-model="plane.advertise" :disabled="!plane.service_pool">
              Advertise LoadBalancer VIPs through BGP on bond-data
            </el-checkbox>
          </el-form-item>
          <p v-if="name === 'external_data'" class="nf-peer">
            MetalLB / BGP peer: {{ peerFor(name)?.peer_ip ?? "—" }} / AS{{ peerFor(name)?.peer_asn ?? "—" }}
          </p>
          <p v-else class="nf-peer">
            This dedicated interface is not used to advertise MetalLB LoadBalancer VIPs.
          </p>
        </el-form>
      </article>
    </div>

    <div class="nf-grid nf-bgp-grid">
      <article class="addon-card nf-card">
        <div class="addon-card-head"><strong>MetalLB / FRR-K8s BGP peers</strong></div>
        <el-form label-position="top" size="small">
          <el-form-item label="Local ASN"><el-input-number v-model="bgp.local_asn" :min="1" controls-position="right" /></el-form-item>
          <p class="fleet-hint">
            Configure one peer per node-to-gateway session; a node may have multiple gateway peers. Each BGPPeer is restricted by
            kubernetes.io/hostname so every speaker uses that node's bond-data IP.
            The node's BGP router ID is derived from its bond-data IP.
          </p>
          <div class="nf-peer-actions">
            <el-button size="small" @click="addPeer">Add node peer</el-button>
          </div>
          <el-table :data="activePeers" size="small">
            <el-table-column label="Peer name" min-width="150">
              <template #default="{ row }"><el-input v-model="row.name" /></template>
            </el-table-column>
            <el-table-column label="Kubernetes node" min-width="150">
              <template #default="{ row }">
                <el-input v-model="row.node_name" placeholder="worker-01" />
              </template>
            </el-table-column>
            <el-table-column label="Node bond-data IP" min-width="150">
              <template #default="{ row }">
                <el-input v-model="row.local_ip" placeholder="10.10.10.11" />
              </template>
            </el-table-column>
            <el-table-column label="Gateway peer IP" min-width="140">
              <template #default="{ row }">
                <el-input v-model="row.peer_ip" placeholder="10.10.10.1" />
              </template>
            </el-table-column>
            <el-table-column label="Peer ASN" width="120">
              <template #default="{ row }"><el-input-number v-model="row.peer_asn" :min="1" /></template>
            </el-table-column>
            <el-table-column label="BFD" width="75">
              <template #default="{ row }"><el-checkbox v-model="row.bfd" /></template>
            </el-table-column>
            <el-table-column label="Action" width="90">
              <template #default="{ row }">
                <el-button
                  link
                  type="danger"
                  :disabled="peers.length <= 1"
                  @click="removePeer(row.name)"
                >Remove</el-button>
              </template>
            </el-table-column>
          </el-table>
        </el-form>
      </article>
      <article class="addon-card nf-card">
        <div class="addon-card-head">
          <strong>DC Gateway BGP (switch)</strong>

        </div>
        <el-form label-position="top" size="small">
          <el-form-item label="Vendor">
            <el-select v-model="switchBgp.vendor">
              <el-option label="SONiC" value="sonic" />
              <el-option label="NVIDIA Cumulus" value="cumulus" />
              <el-option label="Cisco IOS" value="cisco_ios" />
              <el-option label="Cisco IOS XR" value="cisco_ios_xr" />
              <el-option label="Cisco NX-OS" value="cisco_nxos" />
              <el-option label="FRR" value="frr" />
            </el-select>
          </el-form-item>
          <el-form-item label="Switch Local ASN"><el-input-number v-model="switchBgp.local_asn" :min="1" controls-position="right" /></el-form-item>
          <el-form-item label="Switch Router ID"><el-input v-model="switchBgp.router_id" /></el-form-item>
          <el-divider content-position="left">BGP Peer Groups</el-divider>
          <p class="nf-hint">
            Define shared neighbour policy once, then bind multiple switch peers to the group.
            Group ASN must match the Kubernetes BGP local ASN. IPv4 is currently supported by this executor.
          </p>
          <div class="nf-peer-actions">
            <el-button size="small" @click="addPeerGroup">Add BGP Group</el-button>
          </div>
          <el-table :data="peerGroups" size="small">
            <el-table-column label="Group name" min-width="150">
              <template #default="{ row }"><el-input v-model="row.name" /></template>
            </el-table-column>
            <el-table-column label="Remote ASN" width="120">
              <template #default="{ row }"><el-input-number v-model="row.peer_asn" :min="1" /></template>
            </el-table-column>
            <el-table-column label="Keepalive" width="110">
              <template #default="{ row }"><el-input-number v-model="row.keepalive_seconds" :min="1" :max="65535" /></template>
            </el-table-column>
            <el-table-column label="Hold" width="100">
              <template #default="{ row }"><el-input-number v-model="row.hold_seconds" :min="row.keepalive_seconds * 3" :max="65535" /></template>
            </el-table-column>
            <el-table-column label="BFD" width="75">
              <template #default="{ row }"><el-checkbox v-model="row.bfd_enabled" /></template>
            </el-table-column>
            <el-table-column label="Action" width="90">
              <template #default="{ row }">
                <el-button link type="danger" :disabled="peerGroups.length <= 1" @click="removePeerGroup(row.name)">Remove</el-button>
              </template>
            </el-table-column>
          </el-table>
          <el-divider content-position="left">Group members / BGP Peers</el-divider>
          <el-table :data="activePeers" size="small">
            <el-table-column prop="name" label="Neighbour" min-width="160" />
            <el-table-column label="BGP Group" min-width="160">
              <template #default="{ row }">
                <el-select v-model="row.peer_group" placeholder="Select group">
                  <el-option v-for="group in peerGroups" :key="group.name" :label="group.name" :value="group.name" />
                </el-select>
              </template>
            </el-table-column>
            <el-table-column prop="peer_ip" label="K8s Peer IP" width="130" />
            <el-table-column label="K8s Peer ASN" width="120">
              <template #default>{{ bgp.local_asn }}</template>
            </el-table-column>
          </el-table>
          <el-divider content-position="left">Fabric switch inventory</el-divider>
          <p class="nf-hint">
            Add switches to the same fabric. Assign each node-to-switch BGP session to one or more devices.
            Apply is staged spine → border leaf → leaf → gateway; peer read-back starts only after all switch configurations are applied.
          </p>
          <div class="nf-peer-actions">
            <el-button size="small" @click="addFabricSwitch">Add switch to fabric</el-button>
          </div>
          <el-table :data="[{ id: 'gateway-01', role: 'gateway', vendor: switchBgp.vendor, local_asn: switchBgp.local_asn, router_id: switchBgp.router_id, host: switchManagement.host, transport: switchManagement.transport, peer_names: primaryPeerNames }, ...additionalSwitches]" size="small" border>
            <el-table-column label="Switch ID" min-width="140">
              <template #default="{ row }">{{ row.id }}</template>
            </el-table-column>
            <el-table-column label="Role" min-width="130">
              <template #default="{ row }">
                <el-tag v-if="row.id === 'gateway-01'" size="small">Primary gateway</el-tag>
                <el-select v-else v-model="row.role" size="small">
                  <el-option label="Spine" value="spine" />
                  <el-option label="Border leaf" value="border_leaf" />
                  <el-option label="Leaf" value="leaf" />
                  <el-option label="Gateway" value="gateway" />
                </el-select>
              </template>
            </el-table-column>
            <el-table-column label="Vendor" min-width="130">
              <template #default="{ row }">
                <span v-if="row.id === 'gateway-01'">{{ row.vendor }}</span>
                <el-select v-else v-model="row.vendor" size="small">
                  <el-option label="SONiC" value="sonic" />
                  <el-option label="Cumulus" value="cumulus" />
                  <el-option label="FRR" value="frr" />
                  <el-option label="Cisco IOS" value="cisco_ios" />
                  <el-option label="Cisco IOS XR" value="cisco_ios_xr" />
                  <el-option label="Cisco NX-OS" value="cisco_nxos" />
                </el-select>
              </template>
            </el-table-column>
            <el-table-column label="Local ASN" min-width="120">
              <template #default="{ row }">
                <span v-if="row.id === 'gateway-01'">{{ row.local_asn }}</span>
                <el-input-number v-else v-model="row.local_asn" :min="1" size="small" :disabled="fabricTopologyEnabled" />
              </template>
            </el-table-column>
            <el-table-column label="Router ID" min-width="140">
              <template #default="{ row }">
                <span v-if="row.id === 'gateway-01'">{{ row.router_id }}</span>
                <el-input v-else v-model="row.router_id" size="small" />
              </template>
            </el-table-column>
            <el-table-column label="Fabric Loopback (/32)" min-width="170">
              <template #default="{ row }">
                <el-input v-if="row.id !== 'gateway-01' && row.role !== 'gateway'" v-model="row.loopback" size="small" placeholder="10.255.x.x/32" />
                <span v-else>—</span>
              </template>
            </el-table-column>
            <el-table-column label="Management host" min-width="170">
              <template #default="{ row }">
                <span v-if="row.id === 'gateway-01'">{{ row.host || "Configure below" }}</span>
                <el-input v-else v-model="row.host" size="small" placeholder="Mgmt IP / DNS" />
              </template>
            </el-table-column>
            <el-table-column label="Peer assignment" min-width="220">
              <template #default="{ row }">
                <el-select v-if="row.id === 'gateway-01'" v-model="primaryPeerNames" multiple collapse-tags size="small">
                  <el-option v-for="peer in activePeers" :key="peer.name" :label="peer.name" :value="peer.name" />
                </el-select>
                <el-select v-else v-model="row.peer_names" multiple collapse-tags size="small">
                  <el-option v-for="peer in activePeers" :key="peer.name" :label="peer.name" :value="peer.name" />
                </el-select>
              </template>
            </el-table-column>
            <el-table-column label="Action" width="90" fixed="right">
              <template #default="{ row }">
                <el-button v-if="row.id !== 'gateway-01'" link type="danger" @click="removeFabricSwitch(row.id)">Remove</el-button>
                <span v-else class="nf-peer">Primary</span>
              </template>
            </el-table-column>
          </el-table>
          <el-divider content-position="left">Switch Fabric underlay and iBGP</el-divider>
          <el-form-item label="Enable reserved Switch Fabric routing domain">
            <el-switch v-model="fabricTopologyEnabled" />
          </el-form-item>
          <p class="nf-hint">
            Product-reserved address plan: routed switch links use 10.254.0.0/16 as /31;
            switch loopbacks use 10.255.0.0/16 as /32. These ranges are fixed and cannot be overridden.
            Every link requires the real physical interface on both switches.
          </p>
          <template v-if="fabricTopologyEnabled">
            <div class="nf-peer-actions">
              <el-button size="small" @click="addFabricLink">Add routed underlay link</el-button>
            </div>
            <el-table :data="fabricLinks" size="small" border>
              <el-table-column prop="id" label="Link" width="120" />
              <el-table-column label="Reserved /31" width="150">
                <template #default="{ row }"><el-input v-model="row.cidr" size="small" /></template>
              </el-table-column>
              <el-table-column label="Endpoint A device" min-width="150">
                <template #default="{ row }">
                  <el-select v-model="row.device_a" size="small">
                    <el-option v-for="device in fabricSpines" :key="device.id" :label="device.id" :value="device.id" />
                  </el-select>
                </template>
              </el-table-column>
              <el-table-column label="Interface A" min-width="130">
                <template #default="{ row }"><el-input v-model="row.interface_a" size="small" placeholder="Ethernet1/1" /></template>
              </el-table-column>
              <el-table-column label="IP A" min-width="130">
                <template #default="{ row }"><el-input v-model="row.ip_a" size="small" /></template>
              </el-table-column>
              <el-table-column label="Endpoint B device" min-width="150">
                <template #default="{ row }">
                  <el-select v-model="row.device_b" size="small">
                    <el-option v-for="device in fabricClients" :key="device.id" :label="device.id" :value="device.id" />
                  </el-select>
                </template>
              </el-table-column>
              <el-table-column label="Interface B" min-width="130">
                <template #default="{ row }"><el-input v-model="row.interface_b" size="small" placeholder="Ethernet1/1" /></template>
              </el-table-column>
              <el-table-column label="IP B" min-width="130">
                <template #default="{ row }"><el-input v-model="row.ip_b" size="small" /></template>
              </el-table-column>
              <el-table-column label="Action" width="85" fixed="right">
                <template #default="{ row }">
                  <el-button link type="danger" @click="removeFabricLink(row.id)">Remove</el-button>
                </template>
              </el-table-column>
            </el-table>
          </template>
          <el-divider content-position="left">Kubernetes Calico iBGP domain</el-divider>
          <el-form-item label="Enable independent Calico BGP">
            <el-switch v-model="calicoBGPEnabled" />
          </el-form-item>
          <template v-if="calicoBGPEnabled">
            <el-form-item label="Calico ASN">
              <el-input-number v-model="calicoASN" :min="1" :max="4294967295" />
            </el-form-item>
            <el-form-item label="Calico peering mode">
              <el-select v-model="calicoMode">
                <el-option label="All-node iBGP mesh" value="node_mesh" />
                <el-option label="Route Reflector" value="route_reflector" />
              </el-select>
            </el-form-item>
            <p class="nf-hint">
              Include every Kubernetes Control Plane and Worker node. Calico peers are managed separately
              from Switch Fabric iBGP and MetalLB / FRR-K8s Workload eBGP.
            </p>
            <div class="nf-peer-actions">
              <el-button size="small" @click="addCalicoNode">Add Kubernetes node</el-button>
            </div>
            <el-table :data="calicoNodes" size="small" border>
              <el-table-column label="Node name" min-width="150">
                <template #default="{ row }"><el-input v-model="row.name" size="small" placeholder="Kubernetes node name" /></template>
              </el-table-column>
              <el-table-column label="Role" width="150">
                <template #default="{ row }">
                  <el-select v-model="row.role" size="small">
                    <el-option label="Control Plane" value="control_plane" />
                    <el-option label="Worker" value="worker" />
                  </el-select>
                </template>
              </el-table-column>
              <el-table-column label="Router ID" min-width="140">
                <template #default="{ row }"><el-input v-model="row.router_id" size="small" placeholder="Unique IPv4" /></template>
              </el-table-column>
              <el-table-column label="Transport IP" min-width="140">
                <template #default="{ row }"><el-input v-model="row.transport_ip" size="small" placeholder="Calico node IP" /></template>
              </el-table-column>
              <el-table-column v-if="calicoMode === 'route_reflector'" label="Route Reflector" width="140">
                <template #default="{ row }"><el-checkbox v-model="row.route_reflector" /></template>
              </el-table-column>
              <el-table-column label="Action" width="85" fixed="right">
                <template #default="{ row }">
                  <el-button link type="danger" @click="removeCalicoNode(row)">Remove</el-button>
                </template>
              </el-table-column>
            </el-table>
          </template>
          <template v-for="device in additionalSwitches" :key="device.id">
            <el-divider content-position="left">{{ device.id }} management</el-divider>
            <el-form-item label="Transport">
              <el-select v-model="device.transport">
                <el-option label="SSH CLI / vtysh" value="ssh" />
                <el-option label="NETCONF (Cisco IOS XE)" value="netconf" />
                <el-option label="REST API (Cisco NX-API)" value="rest" />
              </el-select>
            </el-form-item>
            <el-form-item label="Management port / username">
              <div class="nf-inline">
                <el-input-number v-model="device.port" :min="1" :max="65535" />
                <el-input v-model="device.username" placeholder="Automation username" />
              </div>
            </el-form-item>
            <el-form-item label="Switch password (stored sealed)">
              <div class="nf-inline">
                <el-input v-model="device.password" type="password" show-password placeholder="Enter once; never sent in command payload" />
                <el-button :loading="device.saving_password" @click="saveFabricSwitchCredential(device)">Store password</el-button>
              </div>
            </el-form-item>
            <el-form-item label="Credential reference">
              <el-input v-model="device.credential_ref" placeholder="plugin://… / env:NAME / file:/run/secrets/switch" />
            </el-form-item>
            <el-form-item v-if="device.transport !== 'rest'" label="Pinned SSH / NETCONF host key SHA-256">
              <el-input v-model="device.host_key_sha256" placeholder="64 lowercase hex characters" />
            </el-form-item>
            <el-form-item v-if="device.transport !== 'rest'" label="Private key reference">
              <el-input v-model="device.private_key_ref" placeholder="env:SWITCH_KEY_PATH or file:/run/secrets/key" />
            </el-form-item>
            <el-form-item v-if="device.transport === 'rest'" label="REST TLS verification">
              <el-switch v-model="device.verify_tls" />
            </el-form-item>
          </template>
          <el-divider content-position="left">Switch management transport (primary gateway)</el-divider>
          <el-form-item label="Transport">
            <el-select v-model="switchManagement.transport">
              <el-option label="SSH CLI / vtysh" value="ssh" />
              <el-option label="NETCONF (Cisco IOS XE)" value="netconf" />
              <el-option label="REST API (Cisco NX-API)" value="rest" />
            </el-select>
            <div class="nf-hint">
              NETCONF uses Cisco IOS XE CLI blocks and NETCONF operational read-back. REST uses
              Cisco NX-API <code>/ins</code>.
            </div>
          </el-form-item>
          <el-form-item label="Management host / port">
            <div class="nf-inline">
              <el-input v-model="switchManagement.host" placeholder="switch management IP or DNS" />
              <el-input-number v-model="switchManagement.port" :min="1" :max="65535" controls-position="right" />
            </div>
          </el-form-item>
          <el-form-item label="Management username"><el-input v-model="switchManagement.username" /></el-form-item>
          <el-form-item label="Switch management password">
            <div class="nf-inline">
              <el-input
                v-model="switchPassword"
                type="password"
                show-password
                placeholder="Enter once; stored sealed, never sent in the command payload"
              />
              <el-button :loading="savingCredential" @click="saveSwitchCredential">Store password</el-button>
            </div>
            <div class="nf-hint">
              The password is sealed with the platform key and referenced as
              <code>plugin://…</code>; the Target Agent receives it only when it claims the command.
            </div>
          </el-form-item>
          <el-form-item label="Password or passphrase reference">
            <el-input v-model="switchManagement.credential_ref" placeholder="plugin://…, env:SWITCH_PASSWORD or file:/run/secrets/switch" />
          </el-form-item>
          <el-form-item v-if="switchManagement.transport !== 'rest'" label="Private key reference (optional)">
            <el-input v-model="switchManagement.private_key_ref" placeholder="env:SWITCH_KEY_PATH or file:/run/secrets/switch_key" />
          </el-form-item>
          <el-form-item v-if="switchManagement.transport !== 'rest'" label="Pinned SSH host key SHA-256">
            <el-input v-model="switchManagement.host_key_sha256" placeholder="64 hex characters, no literal secret in the payload" />
          </el-form-item>
          <el-form-item v-if="switchManagement.transport === 'rest'" label="REST path">
            <el-input v-model="switchManagement.rest_path" placeholder="/ins" />
          </el-form-item>
          <el-form-item v-if="switchManagement.transport === 'rest'" label="Verify switch TLS certificate">
            <el-switch v-model="switchManagement.verify_tls" />
          </el-form-item>
          <el-form-item v-if="switchManagement.transport === 'rest'" label="CA file reference (optional)">
            <el-input v-model="switchManagement.ca_ref" placeholder="env:SWITCH_CA_PATH or file:/run/secrets/switch-ca.pem" />
          </el-form-item>
          <el-form-item v-if="switchManagement.transport === 'ssh'" label="Privilege escalation">
            <el-select v-model="switchManagement.privilege">
              <el-option label="sudo -n" value="sudo" />
              <el-option label="direct login" value="direct" />
            </el-select>
          </el-form-item>
          <div class="nf-actions">
            <el-button size="small" :loading="busy" :disabled="!agentId" @click="runSwitch('status')">Check switch BGP</el-button>
            <el-button type="primary" size="small" :loading="busy" :disabled="!agentId" @click="runSwitch('apply')">Apply switch BGP</el-button>
          </div>
        </el-form>
      </article>
      <article class="addon-card nf-card">
        <div class="addon-card-head"><strong>Change gate</strong></div>
        <el-form label-position="top" size="small">
          <el-form-item label="Deployment ID"><el-input v-model="deploymentId" /></el-form-item>
          <el-form-item label="Change approval id"><el-input v-model="approvalId" :placeholder="t('Change approval id')" /></el-form-item>
          <el-form-item label="Kubernetes API VIP owner">
            <el-select v-model="apiManager">
              <el-option label="External HA" value="external_ha" />
              <el-option label="Control plane" value="control_plane" />
            </el-select>
          </el-form-item>
          <p class="nf-peer">MetalLB never owns the API VIP. Registry stays internal, optionally external.</p>
        </el-form>
      </article>
    </div>

    <div v-if="switchResult" class="nf-result">
      <div class="nf-tags">
        <el-tag :type="switchVerified ? 'success' : 'warning'" size="small">
          Switch BGP: {{ switchVerified ? "verified" : "not verified" }}
        </el-tag>
        <el-tag size="small" effect="plain">vendor: {{ switchResult.switch_bgp_vendor ?? "multi-vendor" }}</el-tag>
        <el-tag size="small" effect="plain">mode: {{ switchResult.switch_fabric_mode ?? switchResult.switch_bgp_mode }}</el-tag>
        <el-tag v-if="switchMissing.length" type="danger" size="small">
          missing switch peers: {{ switchMissing.join(", ") }}
        </el-tag>
      </div>
      <el-alert
        v-if="switchResult.switch_bgp_observation_error"
        type="error"
        :title="String(switchResult.switch_bgp_observation_error)"
        :closable="false"
      />
      <el-table v-if="switchSessions.length" :data="switchSessions" size="small">
        <el-table-column v-if="switchFleetDevices.length" prop="device_id" label="Switch" min-width="140" />
        <el-table-column prop="peer" label="BGP peer" min-width="140" />
        <el-table-column prop="state" label="State" width="120" />
        <el-table-column prop="bfd_state" label="BFD" width="100" />
      </el-table>
    </div>

    <div v-if="result" class="nf-result">
      <div class="nf-tags">
        <el-tag :type="planGate ? 'success' : 'warning'" size="small">
          Deployment gate: {{ planGate ? "ready" : "closed" }}
        </el-tag>
        <el-tag size="small" effect="plain">mode: {{ result.network_fabric_mode }}</el-tag>
        <el-tag size="small" effect="plain">plan: {{ result.network_fabric_plan_sha256 }}</el-tag>
        <el-tag v-if="missingPeers.length" type="danger" size="small">
          missing BGP peers: {{ missingPeers.join(", ") }}
        </el-tag>
      </div>
      <el-table v-if="nodeStatus.length" :data="nodeStatus" size="small">
        <el-table-column prop="agent" label="Target Agent" min-width="180" />
        <el-table-column prop="status" label="Command" width="120" />
        <el-table-column label="Gate" width="100">
          <template #default="{ row }">{{ row.gate ? "ready" : "closed" }}</template>
        </el-table-column>
        <el-table-column prop="missing" label="Missing BGP peers" min-width="200" />
        <el-table-column prop="detail" label="Detail" min-width="200" />
      </el-table>
      <el-table v-if="sessions.length" :data="sessions" size="small">
        <el-table-column prop="node" label="Kubernetes node" min-width="150" />
        <el-table-column prop="peer" label="Peer" min-width="140" />
        <el-table-column prop="state" label="State" width="120" />
        <el-table-column prop="asn" label="Remote ASN" width="110" />
        <el-table-column prop="prefixes_received" label="Prefixes" width="100" />
      </el-table>
      <div v-if="failedSwitchDevices.length" class="nf-lb-status">
        <el-alert
          type="error"
          title="Fabric batch stopped; see failed device below."
          :description="failedSwitchDevices.join(', ')"
          :closable="false"
        />
      </div>
      <div v-if="observedSwitchDevices.length" class="nf-lb-status">
        <strong>Fabric switch inventory read-back</strong>
        <el-table :data="observedSwitchDevices" size="small">
          <el-table-column prop="switch_device_id" label="Switch" min-width="150" />
          <el-table-column prop="switch_device_role" label="Role" width="120" />
          <el-table-column prop="switch_bgp_vendor" label="Vendor" width="120" />
          <el-table-column label="BGP verification" width="150">
            <template #default="{ row }">
              <el-tag :type="row.switch_bgp_verified ? 'success' : 'danger'" size="small">
                {{ row.switch_bgp_verified ? "Established" : "Not verified" }}
              </el-tag>
            </template>
          </el-table-column>
          <el-table-column label="Missing peers" min-width="180">
            <template #default="{ row }">
              {{ Array.isArray(row.switch_bgp_missing_peers) ? row.switch_bgp_missing_peers.join(", ") : "—" }}
            </template>
          </el-table-column>
        </el-table>
      </div>
      <div v-if="metallbPeers.length" class="nf-lb-status">
        <strong>MetalLB BGPPeer resources</strong>
        <el-table :data="metallbPeers" size="small">
          <el-table-column prop="name" label="Peer resource" min-width="180" />
          <el-table-column prop="node_name" label="Kubernetes node" min-width="150" />
          <el-table-column prop="peer_address" label="Gateway IP" min-width="140" />
          <el-table-column prop="router_id" label="Node router ID" min-width="140" />
          <el-table-column prop="peer_asn" label="Gateway ASN" width="120" />
        </el-table>
      </div>
      <div v-if="metallbPools.length" class="nf-lb-status">
        <strong>MetalLB IPAddressPool</strong>
        <el-table :data="metallbPools" size="small">
          <el-table-column prop="name" label="Pool" min-width="180" />
          <el-table-column label="Addresses" min-width="200">
            <template #default="{ row }">
              {{ Array.isArray(row.addresses) ? row.addresses.join(", ") : "" }}
            </template>
          </el-table-column>
          <el-table-column label="Auto assign" width="120">
            <template #default="{ row }">{{ row.auto_assign ? "Enabled" : "Disabled" }}</template>
          </el-table-column>
        </el-table>
      </div>
      <div v-if="loadBalancerServices.length" class="nf-lb-status">
        <strong>MetalLB LoadBalancer Service assignments</strong>
        <el-alert
          v-if="pendingLoadBalancerServices.length"
          type="warning"
          :closable="false"
          :title="`${pendingLoadBalancerServices.length} LoadBalancer Service(s) are still waiting for an IP.`"
        />
        <el-table :data="loadBalancerServices" size="small">
          <el-table-column prop="namespace" label="Namespace" min-width="140" />
          <el-table-column prop="name" label="Service" min-width="160" />
          <el-table-column prop="requested_ip" label="Requested IP" min-width="140" />
          <el-table-column label="Assigned addresses" min-width="180">
            <template #default="{ row }">{{ assignedAddresses(row) || "Pending" }}</template>
          </el-table-column>
          <el-table-column label="BGP route" width="150">
            <template #default="{ row }">
              {{
                row.pending
                  ? "Waiting for IP"
                  : row.advertisement_state === "disabled"
                    ? "Disabled"
                    : row.advertisement_state === "no-local-endpoints"
                      ? "No local endpoints"
                      : row.advertisement_state === "advertised"
                        ? "Advertised"
                        : row.advertisement_state === "not-advertised"
                          ? "Not advertised"
                          : "Not in this pool"
              }}
            </template>
          </el-table-column>
          <el-table-column prop="external_traffic_policy" label="Traffic policy" width="130" />
        </el-table>
      </div>
      <div v-if="calicoBGPStatus?.enabled" class="nf-lb-status">
        <strong>Calico iBGP configuration read-back</strong>
        <el-tag :type="calicoBGPStatus.ready ? 'success' : 'warning'" size="small">
          {{ calicoBGPStatus.ready ? "Configuration verified" : "Configuration not verified" }}
        </el-tag>
        <el-tag size="small" effect="plain">ASN: {{ calicoBGPStatus.local_asn }}</el-tag>
        <el-tag size="small" effect="plain">Mode: {{ calicoBGPStatus.mode }}</el-tag>
        <div class="nf-hint">
          This is configuration read-back, not a claim that every Calico BGP session is Established.
        </div>
        <el-table v-if="calicoNodeRows.length" :data="calicoNodeRows" size="small">
          <el-table-column prop="name" label="Calico Kubernetes node" min-width="200" />
        </el-table>
        <el-table v-if="calicoPeerRows.length" :data="calicoPeerRows" size="small">
          <el-table-column prop="name" label="Calico BGPPeer resource" min-width="240" />
        </el-table>
      </div>
      <el-table v-if="renderedObjects.length" :data="renderedObjects" size="small">
        <el-table-column prop="kind" label="Rendered object" min-width="180" />
        <el-table-column prop="name" label="Name" min-width="200" />
      </el-table>
      <el-input
        v-if="switchText"
        :model-value="switchText"
        type="textarea"
        :rows="10"
        readonly
        label="Switch configuration preview"
      />
    </div>
  </section>
</template>

<style scoped>
.nf-peer-actions {
  display: flex;
  justify-content: flex-end;
  margin-bottom: 8px;
}
.nf-inline {
  display: flex;
  gap: 8px;
  width: 100%;
}
.nf-inline > :first-child {
  flex: 1;
}
.nf-actions {
  display: flex;
  gap: 8px;
  align-items: center;
  flex-wrap: wrap;
}
.nf-grid {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(280px, 1fr));
  gap: 12px;
  margin-top: 12px;
}
.nf-card {
  padding: 14px;
  border: 1px solid var(--el-border-color-light);
  border-radius: 10px;
  background: var(--el-bg-color);
}
.nf-peer {
  margin: 0;
  font-size: 12px;
  color: var(--el-text-color-secondary);
}
 .nf-lb-status {
  display: grid;
  gap: 8px;
}
.nf-result {
  margin-top: 16px;
  display: grid;
  gap: 12px;
}
.nf-tags {
  display: flex;
  gap: 8px;
  flex-wrap: wrap;
}
</style>
