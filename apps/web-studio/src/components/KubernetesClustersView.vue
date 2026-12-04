<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, watch } from "vue";
import { ElMessageBox } from "element-plus";
import {
  enrollAgentNode,
  getAgentNodes,
  getClusterDeployments,
  getTelemetry,
  revokeAgentNode,
  type AgentNode,
  type ClusterDeployment,
  type EnrolledAgentNode,
  type TelemetrySnapshot,
} from "../services/api";
import { t } from "../i18n";
import { activeProjectId, activeTenantId, loadWorkspace } from "../state/workspace";

const hasScope = computed(() => Boolean(activeTenantId.value && activeProjectId.value));
const nodes = ref<AgentNode[]>([]);
const deployments = ref<ClusterDeployment[]>([]);
const telemetry = ref<TelemetrySnapshot[]>([]);
const loading = ref(false);
const error = ref("");
const dialogVisible = ref(false);
const clusterName = ref("");
const apiServer = ref("");
const distribution = ref("kubernetes");
const enrolling = ref(false);
const enrollment = ref<EnrolledAgentNode | null>(null);
const enrollmentError = ref("");

const externalClusters = computed(() =>
  nodes.value.filter((node) => node.node_type === "target_cluster" && node.labels?.source === "external"),
);
const managedAgents = computed(() =>
  nodes.value.filter((node) => node.node_type === "target_cluster" && node.labels?.source !== "external"),
);
const onlineExternal = computed(() => externalClusters.value.filter((node) => node.status === "online").length);
const readyDeployments = computed(
  () =>
    deployments.value.filter((cluster) =>
      ["ready", "running", "active", "succeeded"].includes(cluster.status.toLowerCase()),
    ).length,
);
const latestByNode = computed(() => {
  const seen = new Map<string, TelemetrySnapshot>();
  for (const snapshot of telemetry.value) {
    if (snapshot.node_id && !seen.has(snapshot.node_id)) seen.set(snapshot.node_id, snapshot);
  }
  return [...seen.values()];
});
const externalNodeIds = computed(() => new Set(externalClusters.value.map((node) => node.id)));
const externalSnapshots = computed(() =>
  latestByNode.value.filter((snapshot) => externalNodeIds.value.has(snapshot.node_id)),
);
const k8sItems = computed(() => externalSnapshots.value.flatMap((snapshot) => snapshot.kubernetes.items ?? []));
const readyNodes = computed(() =>
  externalSnapshots.value.reduce((sum, snapshot) => sum + (snapshot.kubernetes.ready ?? 0), 0),
);
const totalNodes = computed(() =>
  externalSnapshots.value.reduce((sum, snapshot) => sum + (snapshot.kubernetes.total ?? 0), 0),
);
const vmTotal = computed(() =>
  externalSnapshots.value.reduce((sum, snapshot) => sum + (snapshot.virtual_machines.total ?? 0), 0),
);
const vmRunning = computed(() =>
  externalSnapshots.value.reduce((sum, snapshot) => sum + (snapshot.virtual_machines.running ?? 0), 0),
);
const vmItems = computed(() =>
  externalSnapshots.value.flatMap((snapshot) => snapshot.virtual_machines.items ?? []),
);
const clusterTotal = computed(() => deployments.value.length + externalClusters.value.length);
const clusterReady = computed(() => readyDeployments.value + onlineExternal.value);
function average(items: Array<Record<string, unknown>>, key: string): number | null {
  const values = items
    .map((item) => item[key])
    .filter((value): value is number => typeof value === "number" && Number.isFinite(value));
  if (!values.length) return null;
  return Math.round((values.reduce((sum, value) => sum + value, 0) / values.length) * 10) / 10;
}
const avgCpu = computed(() => average(k8sItems.value, "cpu_pct"));
const avgMemory = computed(() => average(k8sItems.value, "memory_pct"));
const avgVmCpu = computed(() => average(vmItems.value, "cpu_pct"));
const avgVmMemory = computed(() => average(vmItems.value, "memory_pct"));
function nodeSnapshot(nodeId: string): TelemetrySnapshot | null {
  return latestByNode.value.find((snapshot) => snapshot.node_id === nodeId) ?? null;
}
function nodeStats(node: AgentNode): {
  total: number;
  ready: number;
  cpu: number | null;
  memory: number | null;
  vmTotal: number;
  vmRunning: number;
  vmCpu: number | null;
  vmMemory: number | null;
} {
  const snapshot = nodeSnapshot(node.id);
  if (!snapshot) {
    return { total: 0, ready: 0, cpu: null, memory: null, vmTotal: 0, vmRunning: 0, vmCpu: null, vmMemory: null };
  }
  return {
    total: snapshot.kubernetes.total,
    ready: snapshot.kubernetes.ready,
    cpu: average(snapshot.kubernetes.items, "cpu_pct"),
    memory: average(snapshot.kubernetes.items, "memory_pct"),
    vmTotal: snapshot.virtual_machines.total ?? 0,
    vmRunning: snapshot.virtual_machines.running ?? 0,
    vmCpu: average(snapshot.virtual_machines.items ?? [], "cpu_pct"),
    vmMemory: average(snapshot.virtual_machines.items ?? [], "memory_pct"),
  };
}
function seriesFor(nodeId: string): Array<{ cpu: number | null; memory: number | null }> {
  return telemetry.value
    .filter((snapshot) => snapshot.node_id === nodeId)
    .slice()
    .reverse()
    .map((snapshot) => ({
      cpu: average(snapshot.kubernetes.items, "cpu_pct"),
      memory: average(snapshot.kubernetes.items, "memory_pct"),
    }));
}
function sparkPath(series: Array<{ cpu: number | null; memory: number | null }>, key: "cpu" | "memory"): string {
  const points: string[] = [];
  let drawing = false;
  series.forEach((point, index) => {
    const value = point[key];
    if (value === null) {
      drawing = false;
      return;
    }
    const x = series.length > 1 ? (index / (series.length - 1)) * 220 : 110;
    const y = 44 - (Math.max(0, Math.min(100, value)) / 100) * 44;
    points.push(`${drawing ? "L" : "M"}${x.toFixed(1)},${y.toFixed(1)}`);
    drawing = true;
  });
  return points.join(" ");
}
function statusType(node: AgentNode): "success" | "warning" | "danger" | "info" {
  if (node.status === "online") return "success";
  if (node.status === "revoked") return "danger";
  return "warning";
}
function deploymentStatusType(status: string): "success" | "warning" | "danger" | "info" {
  const value = status.toLowerCase();
  if (["ready", "running", "active", "succeeded"].includes(value)) return "success";
  if (["failed", "error"].includes(value)) return "danger";
  return "warning";
}
function formatTime(value: string | null): string {
  if (!value) return "—";
  const date = new Date(value);
  if (!Number.isFinite(date.getTime())) return value;
  return `${date.getFullYear()}/${date.getMonth() + 1}/${date.getDate()} ${String(date.getHours()).padStart(2, "0")}:${String(date.getMinutes()).padStart(2, "0")}`;
}
function openEnroll(): void {
  clusterName.value = "";
  apiServer.value = "";
  distribution.value = "kubernetes";
  enrollment.value = null;
  enrollmentError.value = "";
  dialogVisible.value = true;
}
async function submitEnrollment(): Promise<void> {
  if (!hasScope.value) return;
  const name = clusterName.value.trim();
  if (!name) {
    enrollmentError.value = t("Cluster name is required.");
    return;
  }
  enrolling.value = true;
  enrollmentError.value = "";
  try {
    enrollment.value = await enrollAgentNode(activeTenantId.value, activeProjectId.value, {
      name,
      node_type: "target_cluster",
      cluster_name: name,
      capabilities: ["cluster.observe", "k8s.telemetry"],
      labels: {
        source: "external",
        api_server: apiServer.value.trim(),
        distribution: distribution.value,
      },
    });
    await refresh();
  } catch (cause) {
    enrollmentError.value = cause instanceof Error ? cause.message : t("Unable to enroll the external cluster.");
  } finally {
    enrolling.value = false;
  }
}
async function revoke(node: AgentNode): Promise<void> {
  try {
    await ElMessageBox.confirm(
      t("Revoke this external cluster Agent? Telemetry stops until it is enrolled again."),
      t("Revoke Agent"),
      { type: "warning" },
    );
  } catch {
    return;
  }
  try {
    await revokeAgentNode(node.id);
    await refresh();
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : t("Unable to revoke the Agent.");
  }
}
const runCommand = computed(() => {
  if (!enrollment.value) return "";
  const origin = window.location.origin;
  return `KUBECONFIG=/path/to/kubeconfig python3 apps/local-agent/external_k8s_agent.py \\\n  --base-url ${origin} \\\n  --node-id ${enrollment.value.id} \\\n  --token ${enrollment.value.enrollment_token}`;
});
async function refresh(): Promise<void> {
  if (!activeTenantId.value || !activeProjectId.value) return;
  loading.value = true;
  error.value = "";
  try {
    const [nodePage, deploymentPage, telemetryPage] = await Promise.all([
      getAgentNodes(activeTenantId.value, activeProjectId.value),
      getClusterDeployments(activeTenantId.value, activeProjectId.value),
      getTelemetry(activeTenantId.value, activeProjectId.value),
    ]);
    nodes.value = nodePage.results;
    deployments.value = deploymentPage.results;
    telemetry.value = telemetryPage.results;
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : t("Unable to load Kubernetes clusters.");
  } finally {
    loading.value = false;
  }
}
let poll: number | undefined;
onMounted(async () => {
  await loadWorkspace();
  void refresh();
  poll = window.setInterval(() => void refresh(), 15_000);
});
watch([activeTenantId, activeProjectId], () => void refresh());
onUnmounted(() => {
  if (poll !== undefined) window.clearInterval(poll);
});
</script>

<template>
  <section class="k8s-view">
    <header class="k8s-hero">
      <div>
        <p class="eyebrow">CLUSTERS / KUBERNETES</p>
        <h1>{{ t("Kubernetes clusters") }}</h1>
        <p>{{ t("Managed Metal3 clusters and external clusters enrolled through a read-only Agent. Metrics come from real kubectl observations.") }}</p>
      </div>
      <div class="k8s-actions">
        <el-button @click="refresh" :loading="loading">{{ t("Refresh") }}</el-button>
        <el-button type="primary" @click="openEnroll">{{ t("Connect external cluster") }}</el-button>
      </div>
    </header>

    <el-alert v-if="error" :title="error" type="error" show-icon :closable="true" />

    <div class="k8s-summary">
      <article><span>{{ t("Clusters") }}</span><strong>{{ clusterTotal }}</strong><small>{{ externalClusters.length }} {{ t("external") }}</small></article>
      <article><span>{{ t("Ready clusters") }}</span><strong>{{ clusterReady }}</strong><small>{{ clusterTotal - clusterReady }} {{ t("not ready") }}</small></article>
      <article><span>{{ t("Online external Agents") }}</span><strong>{{ onlineExternal }}</strong><small>{{ externalClusters.length }} {{ t("enrolled") }}</small></article>
      <article><span>{{ t("Nodes ready") }}</span><strong>{{ readyNodes }}<em>/{{ totalNodes }}</em></strong><small>{{ t("latest K8s telemetry") }}</small></article>
      <article><span>CPU</span><strong>{{ avgCpu === null ? "—" : avgCpu + "%" }}</strong><small>{{ t("average across reported nodes") }}</small></article>
      <article><span>{{ t("Memory") }}</span><strong>{{ avgMemory === null ? "—" : avgMemory + "%" }}</strong><small>{{ t("average across reported nodes") }}</small></article>
      <article><span>{{ t("Virtual machines") }}</span><strong>{{ vmRunning }}<em>/{{ vmTotal }}</em></strong><small>{{ t("running") }} · {{ t("VM CPU") }} {{ avgVmCpu === null ? "—" : avgVmCpu + "%" }} · {{ t("memory") }} {{ avgVmMemory === null ? "—" : avgVmMemory + "%" }}</small></article>
    </div>

    <section class="k8s-panel">
      <div class="k8s-panel-head">
        <h2>{{ t("External clusters") }}</h2>
        <span>{{ externalClusters.length }} ENROLLED</span>
      </div>
      <p class="k8s-note">{{ t("The external Agent only reads cluster state through kubectl. It never stores a kubeconfig or accepts write commands from the console.") }}</p>
      <div v-if="externalClusters.length" class="k8s-grid">
        <article v-for="cluster in externalClusters" :key="cluster.id" class="k8s-card">
          <header>
            <div>
              <span class="k8s-source">EXTERNAL</span>
              <h3>{{ cluster.cluster_name || cluster.name }}</h3>
              <small>{{ cluster.labels?.api_server || t("API server not recorded") }}</small>
            </div>
            <el-tag :type="statusType(cluster)" size="small">{{ cluster.status }}</el-tag>
          </header>
          <div class="k8s-facts">
            <span><b>{{ nodeStats(cluster).ready }}</b>/{{ nodeStats(cluster).total }} {{ t("nodes ready") }}</span>
            <span>CPU <b>{{ nodeStats(cluster).cpu === null ? "—" : nodeStats(cluster).cpu + "%" }}</b></span>
            <span>{{ t("Memory") }} <b>{{ nodeStats(cluster).memory === null ? "—" : nodeStats(cluster).memory + "%" }}</b></span>
            <span>{{ t("Virtual machines") }} <b>{{ nodeStats(cluster).vmRunning }}/{{ nodeStats(cluster).vmTotal }}</b></span>
            <span>{{ t("VM CPU") }} <b>{{ nodeStats(cluster).vmCpu === null ? "—" : nodeStats(cluster).vmCpu + "%" }}</b></span>
            <span>{{ t("VM memory") }} <b>{{ nodeStats(cluster).vmMemory === null ? "—" : nodeStats(cluster).vmMemory + "%" }}</b></span>
          </div>
          <div v-if="seriesFor(cluster.id).length > 1" class="k8s-spark">
            <svg viewBox="0 0 220 44" preserveAspectRatio="none">
              <path v-if="seriesFor(cluster.id).some((point) => point.cpu !== null)" :d="sparkPath(seriesFor(cluster.id), 'cpu')" class="is-cpu" />
              <path v-if="seriesFor(cluster.id).some((point) => point.memory !== null)" :d="sparkPath(seriesFor(cluster.id), 'memory')" class="is-memory" />
            </svg>
            <div><span class="is-cpu">CPU</span><span class="is-memory">{{ t("Memory") }}</span><b>{{ seriesFor(cluster.id).length }} {{ t("samples") }}</b></div>
          </div>
          <p v-else class="k8s-empty">{{ t("Waiting for the external Agent to report telemetry.") }}</p>
          <footer>
            <small>{{ t("Last sample") }} {{ formatTime(nodeSnapshot(cluster.id)?.captured_at ?? null) }} · {{ t("last heartbeat") }} {{ formatTime(cluster.last_seen_at) }}</small>
            <el-button size="small" text type="danger" @click="revoke(cluster)">{{ t("Revoke") }}</el-button>
          </footer>
        </article>
      </div>
      <el-empty v-else :description="t('No external cluster enrolled yet.')">
        <el-button type="primary" @click="openEnroll">{{ t("Connect external cluster") }}</el-button>
      </el-empty>
    </section>

    <section class="k8s-panel">
      <div class="k8s-panel-head">
        <h2>{{ t("Managed clusters") }}</h2>
        <span>{{ deployments.length }} DEPLOYMENTS</span>
      </div>
      <el-table v-if="deployments.length" :data="deployments" size="small" class="task-table">
        <el-table-column prop="cluster_name" :label="t('Cluster')" min-width="180" />
        <el-table-column prop="kubernetes_version" :label="t('Version')" min-width="120" />
        <el-table-column :label="t('Status')" min-width="130">
          <template #default="scope"><el-tag :type="deploymentStatusType(scope.row.status)" size="small">{{ scope.row.status }}</el-tag></template>
        </el-table-column>
        <el-table-column :label="t('Target Agent')" min-width="180">
          <template #default="scope">{{ scope.row.target_node_id || t("not handed off") }}</template>
        </el-table-column>
      </el-table>
      <el-empty v-else :description="t('No managed cluster deployment yet.')" :image-size="56">
        <router-link to="/infrastructure">{{ t("Open Metal3 fleet") }}</router-link>
      </el-empty>
    </section>

    <el-dialog v-model="dialogVisible" :title="t('Connect external cluster')" width="640px">
      <template v-if="!enrollment">
        <el-alert :title="t('The Agent runs next to the cluster and needs a kubeconfig with read-only permissions. The console never receives the kubeconfig.')" type="info" show-icon :closable="false" />
        <label>{{ t("Cluster name") }}<el-input v-model="clusterName" :placeholder="t('production-eu')" /></label>
        <label>{{ t("API server (metadata only)") }}<el-input v-model="apiServer" placeholder="https://10.0.0.1:6443" /></label>
        <label>{{ t("Distribution") }}
          <el-select v-model="distribution">
            <el-option label="Kubernetes" value="kubernetes" />
            <el-option label="K3s" value="k3s" />
            <el-option label="RKE2" value="rke2" />
            <el-option label="OpenShift" value="openshift" />
          </el-select>
        </label>
        <p v-if="enrollmentError" class="k8s-error">{{ enrollmentError }}</p>
      </template>
      <template v-else>
        <el-alert :title="t('Agent enrolled. The token is shown once; store it before closing this dialog.')" type="success" show-icon :closable="false" />
        <p class="k8s-note">{{ t("Run this inside the external cluster network:") }}</p>
        <pre class="k8s-command">{{ runCommand }}</pre>
        <p class="k8s-note">{{ t("The Agent reports nodes, readiness, CPU and memory every 15 seconds. It cannot execute writes.") }}</p>
      </template>
      <template #footer>
        <el-button @click="dialogVisible = false">{{ enrollment ? t("Close") : t("Cancel") }}</el-button>
        <el-button v-if="!enrollment" type="primary" :loading="enrolling" @click="submitEnrollment">{{ t("Enroll Agent") }}</el-button>
      </template>
    </el-dialog>
  </section>
</template>

<style scoped>
.k8s-view { display: grid; gap: 16px; }
.k8s-hero { display: flex; justify-content: space-between; align-items: flex-end; gap: 18px; padding: 22px 24px; background: linear-gradient(135deg, #f3fbf7, #ffffff); border: 1px solid var(--hairline); border-radius: 14px; }
.k8s-hero h1 { margin: 6px 0; font-size: 28px; color: var(--text-strong); }
.k8s-hero p { margin: 0; max-width: 760px; color: var(--text-muted); line-height: 1.65; }
.k8s-actions { display: flex; gap: 8px; flex: none; }
.k8s-summary { display: grid; grid-template-columns: repeat(auto-fit, minmax(150px, 1fr)); gap: 10px; }
.k8s-summary article { display: grid; gap: 4px; padding: 14px 16px; background: var(--surface); border: 1px solid var(--hairline); border-radius: 10px; }
.k8s-summary article span { color: var(--text-muted); font-size: 10px; }
.k8s-summary strong { color: var(--text-strong); font: 700 24px "DM Mono", monospace; }
.k8s-summary small { color: var(--text-muted); font-size: 9px; }
.k8s-panel { display: grid; gap: 12px; padding: 18px; background: var(--surface); border: 1px solid var(--hairline); border-radius: 12px; }
.k8s-panel-head { display: flex; justify-content: space-between; align-items: baseline; }
.k8s-panel-head h2 { margin: 0; color: var(--text-strong); font-size: 16px; }
.k8s-panel-head span { color: var(--text-muted); font: 10px "DM Mono", monospace; }
.k8s-note { margin: 0; color: var(--text-muted); font-size: 11px; line-height: 1.6; }
.k8s-grid { display: grid; grid-template-columns: repeat(auto-fill, minmax(330px, 1fr)); gap: 12px; }
.k8s-card { display: grid; gap: 11px; padding: 16px; background: #fbfcfb; border: 1px solid var(--hairline); border-radius: 10px; }
.k8s-card header { display: flex; justify-content: space-between; gap: 12px; }
.k8s-card h3 { margin: 3px 0; color: var(--text-strong); font-size: 15px; }
.k8s-card header small { color: var(--text-muted); font-size: 10px; overflow-wrap: anywhere; }
.k8s-source { color: #1f7a5a; font: 9px "DM Mono", monospace; letter-spacing: .12em; }
.k8s-facts { display: flex; flex-wrap: wrap; gap: 8px 16px; color: var(--text-muted); font-size: 11px; }
.k8s-facts b { color: var(--text-strong); font: 600 13px "DM Mono", monospace; }
.k8s-spark { display: grid; gap: 3px; padding: 7px 9px; background: #fff; border: 1px solid var(--hairline); border-radius: 7px; }
.k8s-spark svg { width: 100%; height: 40px; }
.k8s-spark path { fill: none; stroke-width: 1.6; }
.k8s-spark .is-cpu { stroke: #1f7a5a; }
.k8s-spark .is-memory { stroke: #6a51a3; }
.k8s-spark div { display: flex; gap: 10px; font-size: 9px; }
.k8s-spark div .is-cpu { color: #1f7a5a; }
.k8s-spark div .is-memory { color: #6a51a3; }
.k8s-spark div b { margin-left: auto; color: var(--text-muted); font-weight: 500; }
.k8s-card footer { display: flex; justify-content: space-between; align-items: center; gap: 8px; }
.k8s-card footer small { color: var(--text-muted); font-size: 9px; }
.k8s-empty { margin: 0; color: var(--text-muted); font-size: 11px; }
.k8s-error { margin: 0; color: #c0362c; font-size: 11px; }
.k8s-command { padding: 12px; background: #0f1f1a; color: #d7f5e7; border-radius: 8px; font: 11px/1.6 ui-monospace, SFMono-Regular, Menlo, monospace; white-space: pre-wrap; overflow-wrap: anywhere; }
@media (max-width: 1100px) { .k8s-summary { grid-template-columns: repeat(3, minmax(0, 1fr)); } }
@media (max-width: 700px) { .k8s-hero { flex-direction: column; align-items: flex-start; } .k8s-summary { grid-template-columns: repeat(2, minmax(0, 1fr)); } }
</style>
