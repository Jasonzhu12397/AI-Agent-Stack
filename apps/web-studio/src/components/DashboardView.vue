<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, watch } from "vue";
import {
  getAgentNodes,
  getAuditEvents,
  getClusterDeployments,
  getFleetMachines,
  getTasks,
  getTelemetry,
  verifyAuditChain,
  type AgentNode,
  type ClusterDeployment,
  type FleetMachine,
  type Project,
  type Task,
  type TelemetrySnapshot,
  type Tenant,
} from "../services/api";
import { t } from "../i18n";
import WorkbenchWeatherMap from "./WorkbenchWeatherMap.vue";
import { apiStatus, databaseDialect, databaseStatus } from "../state/platformHealth";
import { databaseName, queueLabel } from "../domain/platformStatus";

const props = defineProps<{
  tenantId: string;
  projectId: string;
  tenants: Tenant[];
  projects: Project[];
}>();
const emit = defineEmits<{
  "update:tenantId": [value: string];
  "update:projectId": [value: string];
}>();

function chooseTenant(value: string): void {
  emit("update:tenantId", value);
}

function chooseProject(value: string): void {
  emit("update:projectId", value);
}
const tasks = ref<Task[]>([]);
const nodes = ref<AgentNode[]>([]);
const audit = ref<{ count: number; valid: boolean } | null>(null);
const hosts = ref<FleetMachine[]>([]);
const clusters = ref<ClusterDeployment[]>([]);
const telemetry = ref<TelemetrySnapshot[]>([]);
const error = ref("");
const loading = ref(false);

const activeTasks = computed(
  () => tasks.value.filter((task) => ["queued", "running", "cancel_requested"].includes(task.status)).length,
);
const successfulTasks = computed(
  () => tasks.value.filter((task) => task.status === "succeeded").length,
);
const failedTasks = computed(
  () => tasks.value.filter((task) => task.status === "failed" || task.status === "timed_out").length,
);
const onlineNodes = computed(
  () => nodes.value.filter((node) => node.status === "online").length,
);
const bareMetalHosts = computed(() => hosts.value.filter((host) => Boolean(host.machine_id)));
const onlineHosts = computed(
  () => bareMetalHosts.value.filter((host) => (host.observed_status || host.status) === "online").length,
);
const bmcReadyHosts = computed(() => bareMetalHosts.value.filter((host) => host.bmc_configured).length);
const latestByNode = computed(() => {
  const seen = new Map<string, TelemetrySnapshot>();
  for (const snapshot of telemetry.value) {
    if (snapshot.node_id && !seen.has(snapshot.node_id)) seen.set(snapshot.node_id, snapshot);
  }
  return [...seen.values()];
});
const telemetryNodeCount = computed(() => latestByNode.value.length);
const vmTotal = computed(() =>
  latestByNode.value.reduce((sum, snapshot) => sum + (snapshot.virtual_machines.total ?? 0), 0),
);
const vmRunning = computed(() =>
  latestByNode.value.reduce((sum, snapshot) => sum + (snapshot.virtual_machines.running ?? 0), 0),
);
const readyClusters = computed(
  () => clusters.value.filter((cluster) => ["ready", "running", "active", "succeeded"].includes(cluster.status.toLowerCase())).length,
);
const externalClusters = computed(() =>
  nodes.value.filter((node) => node.node_type === "target_cluster" && node.labels?.source === "external"),
);
const readyExternalClusters = computed(
  () => externalClusters.value.filter((node) => node.status === "online").length,
);
const k8sClusterTotal = computed(() => clusters.value.length + externalClusters.value.length);
const k8sClusterReady = computed(() => readyClusters.value + readyExternalClusters.value);
const latestTelemetry = computed(() => telemetry.value[0] ?? null);
const hostCpu = computed(() => latestTelemetry.value?.host.cpu_pct ?? null);
const hostMemory = computed(() => latestTelemetry.value?.host.memory_pct ?? null);
const hostNetwork = computed(() => latestTelemetry.value?.host.network_pct ?? null);
const hostNetworkRx = computed(() => latestTelemetry.value?.host.network_rx_bps ?? null);
const hostNetworkTx = computed(() => latestTelemetry.value?.host.network_tx_bps ?? null);
const hostThroughput = computed(() => {
  if (hostNetworkRx.value === null && hostNetworkTx.value === null) return null;
  return `↓${formatRate(hostNetworkRx.value)} ↑${formatRate(hostNetworkTx.value)}`;
});
function formatRate(value: number | null): string {
  if (value === null || !Number.isFinite(value)) return "—";
  if (value < 1024) return `${Math.round(value)} B/s`;
  if (value < 1024 * 1024) return `${(value / 1024).toFixed(1)} KB/s`;
  return `${(value / (1024 * 1024)).toFixed(1)} MB/s`;
}
type TrendPoint = { cpu: number | null; memory: number | null; network: number | null };
const orderedTelemetry = computed(() => telemetry.value.slice().reverse());
function averageOf(items: Array<Record<string, unknown>> | undefined, key: string): number | null {
  const values = (items ?? [])
    .map((item) => item[key])
    .filter((value): value is number => typeof value === "number" && Number.isFinite(value));
  if (!values.length) return null;
  return Math.round((values.reduce((sum, value) => sum + value, 0) / values.length) * 10) / 10;
}
const hostSeries = computed<TrendPoint[]>(() =>
  orderedTelemetry.value.map((snapshot) => ({
    cpu: snapshot.host.cpu_pct,
    memory: snapshot.host.memory_pct,
    network: snapshot.host.network_pct,
  })),
);
const vmSeries = computed<TrendPoint[]>(() =>
  orderedTelemetry.value.map((snapshot) => ({
    cpu: averageOf(snapshot.virtual_machines.items, "cpu_pct"),
    memory: averageOf(snapshot.virtual_machines.items, "memory_pct"),
    network: null,
  })),
);
const k8sSeries = computed<TrendPoint[]>(() =>
  orderedTelemetry.value.map((snapshot) => ({
    cpu: averageOf(snapshot.kubernetes.items, "cpu_pct"),
    memory: averageOf(snapshot.kubernetes.items, "memory_pct"),
    network: null,
  })),
);
function hasSeries(series: TrendPoint[], key: keyof TrendPoint): boolean {
  return series.some((point) => point[key] !== null);
}
function trendPath(series: TrendPoint[], key: keyof TrendPoint, width = 220, height = 48): string {
  const points: string[] = [];
  let drawing = false;
  series.forEach((point, index) => {
    const value = point[key];
    if (value === null || !Number.isFinite(value)) {
      drawing = false;
      return;
    }
    const x = series.length > 1 ? (index / (series.length - 1)) * width : width / 2;
    const y = height - (Math.max(0, Math.min(100, value)) / 100) * height;
    points.push(`${drawing ? "L" : "M"}${x.toFixed(1)},${y.toFixed(1)}`);
    drawing = true;
  });
  return points.join(" ");
}
function utilization(items: Array<Record<string, unknown>> | undefined, key: string): number | null {
  const values = (items ?? [])
    .map((item) => item[key])
    .filter((value): value is number => typeof value === "number" && Number.isFinite(value));
  if (!values.length) return null;
  return Math.round((values.reduce((sum, value) => sum + value, 0) / values.length) * 10) / 10;
}
const combinedVmItems = computed(() => latestByNode.value.flatMap((snapshot) => snapshot.virtual_machines.items ?? []));
const combinedK8sItems = computed(() => latestByNode.value.flatMap((snapshot) => snapshot.kubernetes.items ?? []));
const vmCpu = computed(() => utilization(combinedVmItems.value, "cpu_pct"));
const vmMemory = computed(() => utilization(combinedVmItems.value, "memory_pct"));
const k8sCpu = computed(() => utilization(combinedK8sItems.value, "cpu_pct"));
const k8sMemory = computed(() => utilization(combinedK8sItems.value, "memory_pct"));

function ratio(part: number, whole: number): number {
  return whole ? Math.round((part / whole) * 100) : 0;
}
const latestTasks = computed(() => tasks.value.slice(0, 6));
const finishedTasks = computed(() =>
  tasks.value.filter((task) => task.finished_at && Number.isFinite(new Date(task.finished_at).getTime())),
);
const settledTasks = computed(() =>
  tasks.value.filter((task) => ["succeeded", "failed", "timed_out", "cancelled"].includes(task.status)),
);
const successRate = computed(() => {
  if (!settledTasks.value.length) return 0;
  return Math.round((successfulTasks.value / settledTasks.value.length) * 100);
});
const medianLatency = computed(() => {
  const values = finishedTasks.value
    .map((task) => new Date(task.finished_at as string).getTime() - new Date(task.created_at).getTime())
    .filter((value) => Number.isFinite(value) && value >= 0)
    .sort((left, right) => left - right);
  if (!values.length) return null;
  return values[Math.floor(values.length / 2)];
});
const latencyBars = computed(() => {
  const recent = finishedTasks.value
    .slice(0, 8)
    .map((task) => {
      const start = new Date(task.created_at).getTime();
      const end = task.finished_at ? new Date(task.finished_at).getTime() : Number.NaN;
      const duration = Number.isFinite(end) && Number.isFinite(start) && end >= start ? end - start : 0;
      return { task, duration };
    })
    .reverse();
  const peak = Math.max(...recent.map((entry) => entry.duration), 1);
  return recent.map((entry) => ({
    id: entry.task.id,
    status: entry.task.status,
    at: entry.task.created_at,
    label: entry.duration ? formatDuration(entry.duration) : "—",
    width: entry.duration ? Math.max(2, Math.round((entry.duration / peak) * 100)) : 0,
  }));
});
function formatDuration(milliseconds: number): string {
  if (milliseconds < 1000) return `${milliseconds}ms`;
  if (milliseconds < 60_000) return `${(milliseconds / 1000).toFixed(1)}s`;
  const minutes = Math.floor(milliseconds / 60_000);
  return `${minutes}m ${Math.round((milliseconds % 60_000) / 1000)}s`;
}
function formatShortTime(value: string): string {
  const date = new Date(value);
  if (!Number.isFinite(date.getTime())) return "—";
  return [date.getHours(), date.getMinutes(), date.getSeconds()]
    .map((value) => String(value).padStart(2, "0"))
    .join(":");
}
function latencyClass(status: string): string {
  if (status === "succeeded") return "is-ok";
  if (status === "failed" || status === "timed_out") return "is-bad";
  return "is-live";
}
const databaseLabel = computed(() => databaseName(databaseDialect.value));
const workerLabel = computed(() => queueLabel(databaseDialect.value));

async function refresh(): Promise<void> {
  if (!props.tenantId || !props.projectId) {
    tasks.value = [];
    nodes.value = [];
    return;
  }
  loading.value = true;
  error.value = "";
  try {
    const [taskPage, nodePage] = await Promise.all([
      getTasks(props.tenantId, props.projectId),
      getAgentNodes(props.tenantId, props.projectId),
    ]);
    tasks.value = taskPage.results;
    nodes.value = nodePage.results;
    const resources = await Promise.allSettled([
      getFleetMachines(props.tenantId, props.projectId, { limit: 100 }),
      getClusterDeployments(props.tenantId, props.projectId),
      getTelemetry(props.tenantId, props.projectId),
    ]);
    if (resources[0].status === "fulfilled") hosts.value = resources[0].value.results;
    if (resources[1].status === "fulfilled") clusters.value = resources[1].value.results;
    if (resources[2].status === "fulfilled") telemetry.value = resources[2].value.results;
    try {
      const [events, proof] = await Promise.all([
        getAuditEvents(props.tenantId, props.projectId),
        verifyAuditChain(props.tenantId),
      ]);
      audit.value = { count: events.count, valid: proof.valid };
    } catch {
      audit.value = null;
    }
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Unable to load overview metrics.";
  } finally {
    loading.value = false;
  }
}

function statusType(status: string): "success" | "warning" | "danger" | "info" {
  if (status === "succeeded" || status === "online") return "success";
  if (status === "running" || status === "queued" || status === "cancel_requested") return "warning";
  if (status === "failed" || status === "timed_out" || status === "revoked") return "danger";
  return "info";
}

function formatTime(value: string | null): string {
  if (!value) return "—";
  const date = new Date(value);
  if (!Number.isFinite(date.getTime())) return value;
  return `${date.getFullYear()}/${date.getMonth() + 1}/${date.getDate()} ${formatShortTime(value)}`;
}

let poll: number | undefined;

function refreshFromEvent(): void {
  void refresh();
}

watch(() => [props.tenantId, props.projectId], () => void refresh());
onMounted(() => {
  void refresh();
  window.addEventListener("workspace:task-change", refreshFromEvent);
  poll = window.setInterval(() => void refresh(), 15_000);
});
onUnmounted(() => {
  window.removeEventListener("workspace:task-change", refreshFromEvent);
  if (poll !== undefined) window.clearInterval(poll);
});
</script>

<template>
  <section class="dashboard-view">
    <header class="dashboard-hero">
      <div class="hero-badges">
        <span
          class="hero-status"
          :class="{ 'is-degraded': apiStatus !== 'Online' || databaseStatus !== 'Ready' }"
        >
          <i></i>{{ apiStatus === "Online" && databaseStatus === "Ready" ? t("Engine ready") : t("Engine degraded") }}
        </span>
        <span class="hero-meta">{{ databaseLabel }} · {{ workerLabel }}</span>
        <span class="hero-meta">{{ t("Live task state") }}</span>
        <div class="hero-context">
          <el-select class="dashboard-context" :model-value="tenantId" @update:model-value="chooseTenant">
            <el-option v-for="tenant in tenants" :key="tenant.id" :label="tenant.name" :value="tenant.id" />
          </el-select>
          <el-select class="dashboard-context" :model-value="projectId" @update:model-value="chooseProject">
            <el-option v-for="project in projects" :key="project.id" :label="project.name" :value="project.id" />
          </el-select>
        </div>
      </div>
      <div class="hero-main">
        <div>
          <p class="hero-eyebrow">CONTROL PLANE / {{ t("Workbench") }}</p>
          <h1>{{ t("Workbench") }}</h1>
          <p class="hero-subtitle">
            {{ t("Live counts are scoped to the selected project. No demo metrics are substituted for missing backend data.") }}
          </p>
        </div>
        <div class="hero-actions">
          <router-link class="hero-cta" to="/workflows">{{ t("Run a workflow") }}<span>→</span></router-link>
          <el-button class="hero-refresh" :loading="loading" @click="refresh">{{ t("Refresh data") }}</el-button>
        </div>
      </div>
    </header>

    <WorkbenchWeatherMap />

    <el-alert v-if="error" :title="error" type="error" :closable="true" show-icon />

    <div class="dashboard-health">
      <article>
        <span>{{ t("Platform API") }}</span>
        <el-tag :type="apiStatus === 'Online' ? 'success' : 'warning'" effect="plain">{{ apiStatus }}</el-tag>
      </article>
      <article>
        <span>{{ databaseLabel }}</span>
        <el-tag :type="databaseStatus === 'Ready' ? 'success' : 'warning'" effect="plain">{{ databaseStatus }}</el-tag>
      </article>
      <article>
        <span>Worker</span>
        <el-tag type="info" effect="plain">{{ workerLabel }}</el-tag>
      </article>
      <article>
        <span>{{ t("Audit chain") }}<em v-if="audit"> · {{ audit.count }}</em></span>
        <el-tag v-if="audit" :type="audit.valid ? 'success' : 'danger'" effect="plain">
          {{ audit.valid ? t("Verified") : t("Broken") }}
        </el-tag>
        <el-tag v-else type="info" effect="plain">{{ t("Unavailable") }}</el-tag>
      </article>
    </div>

    <div class="dashboard-metrics">
      <article class="metric metric--queue">
        <span>{{ t("Active queue") }}</span>
        <strong>{{ activeTasks }}</strong>
        <small>{{ t("Queued or running tasks") }}</small>
      </article>
      <article class="metric metric--run">
        <span>{{ t("Recent tasks") }}</span>
        <strong>{{ tasks.length }}</strong>
        <small>{{ t("Latest 50 project tasks") }}</small>
      </article>
      <article class="metric metric--ok">
        <span>{{ t("Successful tasks") }}</span>
        <strong>{{ successfulTasks }}</strong>
        <small>{{ failedTasks }} {{ t("failed") }}</small>
      </article>
      <article class="metric metric--agent">
        <span>{{ t("Online agents") }}</span>
        <strong>{{ onlineNodes }}<em>/{{ nodes.length }}</em></strong>
        <small>{{ t("EPH and target cluster agents") }}</small>
      </article>
    </div>

    <section class="resource-monitor">
      <header class="resource-head">
        <div>
          <span>CAPACITY / INVENTORY</span>
          <h4>{{ t("Resource monitoring") }}</h4>
        </div>
        <small>{{ t("Host, VM and K8s KPIs from the live resource APIs; zero means no record, never a fabricated sample.") }}</small>
      </header>
      <article class="resource-card">
        <div class="resource-title">
          <span>{{ t("HOST / BARE METAL") }}</span>
          <strong>{{ t("Bare-metal hosts") }}</strong>
          <b>{{ bareMetalHosts.length }}</b>
        </div>
        <div class="resource-facts">
          <span><em>{{ onlineHosts }}</em>{{ t("online") }}</span>
          <span><em>{{ bmcReadyHosts }}</em>{{ t("BMC configured") }}</span>
          <span><em>{{ bareMetalHosts.length - onlineHosts }}</em>{{ t("offline") }}</span>
          <span v-if="hostCpu !== null">CPU <em>{{ hostCpu }}%</em> {{ t("memory") }} <em>{{ hostMemory }}%</em></span>
          <span v-if="hostNetwork !== null">{{ t("network") }} <em>{{ hostNetwork }}%</em></span>
          <span v-else-if="hostThroughput !== null">{{ t("network") }} <em>{{ hostThroughput }}</em></span>
          <span v-else>{{ t("No host telemetry reported") }}</span>
        </div>
        <div class="resource-meter"><i :style="{ width: `${ratio(onlineHosts, bareMetalHosts.length)}%` }"></i></div>
        <div v-if="hostSeries.length > 1" class="resource-trend">
          <svg viewBox="0 0 220 48" preserveAspectRatio="none">
            <path v-if="hasSeries(hostSeries, 'cpu')" :d="trendPath(hostSeries, 'cpu')" class="trend-cpu" />
            <path v-if="hasSeries(hostSeries, 'memory')" :d="trendPath(hostSeries, 'memory')" class="trend-memory" />
            <path v-if="hasSeries(hostSeries, 'network')" :d="trendPath(hostSeries, 'network')" class="trend-network" />
          </svg>
          <div class="trend-legend"><span class="is-cpu">CPU</span><span class="is-memory">{{ t("memory") }}</span><span v-if="hasSeries(hostSeries, 'network')" class="is-network">{{ t("network") }}</span><b>{{ hostSeries.length }} {{ t("samples") }}</b></div>
        </div>
        <small>
          {{ telemetryNodeCount }} {{ t("telemetry nodes reporting") }}
          <template v-if="hostNetwork === null && hostThroughput !== null"> · {{ t("Link speed unknown; throughput only") }}</template>
        </small>
      </article>
      <article class="resource-card">
        <div class="resource-title">
          <span>{{ t("VIRTUAL MACHINE / TELEMETRY") }}</span>
          <strong>{{ t("Virtual machines") }}</strong>
          <b>{{ vmTotal }}</b>
        </div>
        <div class="resource-facts">
          <span><em>{{ vmRunning }}</em>{{ t("running") }}</span>
          <span><em>{{ vmTotal - vmRunning }}</em>{{ t("stopped or pending") }}</span>
          <span v-if="vmCpu !== null">CPU <em>{{ vmCpu }}%</em> {{ t("memory") }} <em>{{ vmMemory }}%</em></span>
          <span v-else>{{ t("No VM telemetry reported") }}</span>
        </div>
        <div class="resource-meter is-violet"><i :style="{ width: `${ratio(vmRunning, vmTotal)}%` }"></i></div>
        <div v-if="vmSeries.length > 1 && (hasSeries(vmSeries, 'cpu') || hasSeries(vmSeries, 'memory'))" class="resource-trend">
          <svg viewBox="0 0 220 48" preserveAspectRatio="none">
            <path v-if="hasSeries(vmSeries, 'cpu')" :d="trendPath(vmSeries, 'cpu')" class="trend-cpu" />
            <path v-if="hasSeries(vmSeries, 'memory')" :d="trendPath(vmSeries, 'memory')" class="trend-memory" />
          </svg>
          <div class="trend-legend"><span class="is-cpu">CPU</span><span class="is-memory">{{ t("memory") }}</span><b>{{ vmSeries.length }} {{ t("samples") }}</b></div>
        </div>
        <small>{{ t("Summed from the latest snapshot of each Agent; no cloud provider API is queried.") }}</small>
      </article>
      <article class="resource-card">
        <div class="resource-title">
          <span>{{ t("KUBERNETES / DEPLOYMENT") }}</span>
          <strong>{{ t("K8s clusters") }}</strong>
          <b>{{ k8sClusterTotal }}</b>
        </div>
        <div class="resource-facts">
          <span><em>{{ k8sClusterReady }}</em>{{ t("ready") }}</span>
          <span><em>{{ k8sClusterTotal - k8sClusterReady }}</em>{{ t("not ready") }}</span>
          <span v-if="k8sCpu !== null">CPU <em>{{ k8sCpu }}%</em> {{ t("memory") }} <em>{{ k8sMemory }}%</em></span>
          <span v-else>{{ t("No K8s telemetry reported") }}</span>
        </div>
        <div class="resource-meter is-blue"><i :style="{ width: `${ratio(readyClusters, clusters.length)}%` }"></i></div>
        <div v-if="k8sSeries.length > 1 && (hasSeries(k8sSeries, 'cpu') || hasSeries(k8sSeries, 'memory'))" class="resource-trend">
          <svg viewBox="0 0 220 48" preserveAspectRatio="none">
            <path v-if="hasSeries(k8sSeries, 'cpu')" :d="trendPath(k8sSeries, 'cpu')" class="trend-cpu" />
            <path v-if="hasSeries(k8sSeries, 'memory')" :d="trendPath(k8sSeries, 'memory')" class="trend-memory" />
          </svg>
          <div class="trend-legend"><span class="is-cpu">CPU</span><span class="is-memory">{{ t("memory") }}</span><b>{{ k8sSeries.length }} {{ t("samples") }}</b></div>
        </div>
        <small>{{ t("Managed and external clusters; derived from deployments, Agent nodes and telemetry") }}</small>
      </article>
    </section>

    <section class="dashboard-observability">
      <article class="observability-score">
        <div
          class="score-ring"
          :style="{ background: `conic-gradient(#31a77c 0 ${successRate}%, var(--hairline) ${successRate}% 100%)` }"
        >
          <div class="score-ring-core">
            <strong>{{ successRate }}%</strong>
            <small>{{ t("Settled success rate") }}</small>
          </div>
        </div>
        <div class="score-copy">
          <span>{{ t("Execution quality") }}</span>
          <strong>{{ settledTasks.length }} {{ t("settled runs") }}</strong>
          <small>{{ t("Median end-to-end latency") }} {{ medianLatency === null ? "—" : formatDuration(medianLatency) }}</small>
          <div class="score-breakdown">
            <span><b>{{ successfulTasks }}</b>{{ t("succeeded") }}</span>
            <span><b>{{ failedTasks }}</b>{{ t("failed") }}</span>
            <span><b>{{ activeTasks }}</b>{{ t("in flight") }}</span>
          </div>
        </div>
      </article>
      <article class="observability-latency">
        <div class="dashboard-panel-heading">
          <h4>{{ t("Recent run latency") }}</h4>
          <span>END-TO-END · LAST 8</span>
        </div>
        <div v-if="latencyBars.length" class="latency-list">
          <div v-for="bar in latencyBars" :key="bar.id" class="latency-row">
            <code>{{ formatShortTime(bar.at) }}</code>
            <div class="latency-track">
              <div class="latency-bar" :class="latencyClass(bar.status)" :style="{ width: `${bar.width}%` }"></div>
            </div>
            <span>{{ bar.label }}</span>
          </div>
        </div>
        <el-empty v-else :description="t('No finished runs yet')" :image-size="56" />
      </article>
    </section>

    <div class="dashboard-panels">
      <section class="dashboard-panel">
        <div class="dashboard-panel-heading">
          <h4>{{ t("Recent execution") }}</h4>
          <span>{{ databaseLabel.toUpperCase() }} TASK STATE</span>
        </div>
        <div v-for="task in latestTasks" :key="task.id" class="dashboard-task">
          <div class="dashboard-task-main">
            <strong>{{ task.task_type }}</strong>
            <small>
              {{ task.id.slice(0, 12) }} · {{ formatTime(task.created_at) }} ·
              {{ task.finished_at ? formatDuration(new Date(task.finished_at).getTime() - new Date(task.created_at).getTime()) : t("Running") }}
            </small>
          </div>
          <el-tag :type="statusType(task.status)" size="small">{{ task.status }}</el-tag>
        </div>
        <el-empty v-if="!loading && !latestTasks.length" :description="t('No task runs in this project')" :image-size="72">
          <router-link class="dashboard-link" to="/workflows">{{ t("Run a workflow") }}</router-link>
        </el-empty>
      </section>

      <section class="dashboard-panel">
        <div class="dashboard-panel-heading">
          <h4>{{ t("Infrastructure agents") }}</h4>
          <span>REMOTE EXECUTION NODES</span>
        </div>
        <div v-for="node in nodes.slice(0, 6)" :key="node.id" class="dashboard-task">
          <div class="dashboard-task-main">
            <strong>{{ node.name }}</strong>
            <small>{{ node.node_type }} · {{ node.cluster_name || t("unassigned cluster") }}</small>
          </div>
          <el-tag :type="statusType(node.status)" size="small">{{ node.status }}</el-tag>
        </div>
        <div v-if="!loading && !nodes.length" class="infra-onboarding">
          <span class="infra-step">01</span>
          <strong>{{ t("Connect the first execution node") }}</strong>
          <p>{{ t("EPH agents cover one-shot live environments; target agents stay enrolled against a cluster and execute remote work.") }}</p>
          <ol>
            <li>{{ t("Boot the Live-OS image on the target machine.") }}</li>
            <li>{{ t("Issue an enrollment token from Infrastructure, then start the agent.") }}</li>
            <li>{{ t("The node appears here with a live heartbeat and capability report.") }}</li>
          </ol>
          <div class="infra-actions">
            <router-link to="/infrastructure">{{ t("Open infrastructure") }}</router-link>
            <router-link to="/docs">{{ t("Docs and capability matrix") }}</router-link>
          </div>
        </div>
      </section>
    </div>

    <section class="dashboard-quick">
      <router-link to="/agents">
        <span>01</span>
        <strong>{{ t("Agent Studio") }}</strong>
        <small>{{ t("Create, publish and run a single agent.") }}</small>
      </router-link>
      <router-link to="/teams">
        <span>02</span>
        <strong>{{ t("Agent Teams") }}</strong>
        <small>{{ t("Coordinate specialists with shared or per-member budgets.") }}</small>
      </router-link>
      <router-link to="/external-ai">
        <span>03</span>
        <strong>{{ t("External AI") }}</strong>
        <small>{{ t("Register REST, OpenAI-compatible or A2A execution endpoints.") }}</small>
      </router-link>
    </section>
  </section>
</template>
