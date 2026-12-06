<script setup lang="ts">
import { computed, onMounted, ref, watch } from "vue";
import { t } from "../i18n";
import {
  getAgentCommands,
  getAgentNodes,
  exportAuditEvents,
  exportGlobalAuditEvents,
  getAuditEvents,
  verifyAuditChain,
  getGlobalAuditEvents,
  verifyGlobalAuditChain,
  ApiError,
  type AuditEvent,
  type AuditChainVerification,
  type GlobalAuditEvent,
  getClusterDeployments,
  getTasks,
  type AgentCommand,
  type AgentNode,
  type ClusterDeployment,
  type Task,
} from "../services/api";

const props = defineProps<{ tenantId: string; projectId: string }>();
const nodes = ref<AgentNode[]>([]);
const commands = ref<AgentCommand[]>([]);
const deployments = ref<ClusterDeployment[]>([]);
const tasks = ref<Task[]>([]);
const auditEvents = ref<AuditEvent[]>([]);
const chainVerification = ref<AuditChainVerification | null>(null);
const exportingAudit = ref(false);
const exportingGlobalAudit = ref(false);
const globalAuditEvents = ref<GlobalAuditEvent[]>([]);
const globalChainVerification = ref<AuditChainVerification | null>(null);
const globalAuditAvailable = ref(false);
const globalAuditError = ref("");
const globalSearch = ref("");
const globalOutcome = ref("");
const globalRange = ref<[string, string] | null>(null);
const globalPage = ref(1);
const globalPageSize = ref(25);
const globalTotal = ref(0);
const globalLoading = ref(false);
const auditError = ref("");
const auditSearch = ref("");
const auditOutcome = ref("");
const auditRange = ref<[string, string] | null>(null);
const auditPage = ref(1);
const auditPageSize = ref(25);
const auditTotal = ref(0);
const auditLoading = ref(false);
const auditDetail = ref<AuditEvent | GlobalAuditEvent | null>(null);
const auditDetailOpen = ref(false);
const loading = ref(false);
const error = ref("");

type Activity = { id: string; at: string; source: string; action: string; status: string; detail: string };
const activities = computed<Activity[]>(() => [
  ...tasks.value.map((task) => ({
    id: "task-" + task.id, at: task.finished_at ?? task.created_at, source: "Task queue",
    action: task.task_type, status: task.status, detail: task.id,
  })),
  ...commands.value.map((command) => ({
    id: "command-" + command.id, at: command.finished_at ?? command.started_at ?? command.created_at,
    source: nodes.value.find((node) => node.id === command.node_id)?.name ?? "Agent node",
    action: command.command_type, status: command.status, detail: command.id,
  })),
  ...deployments.value.map((deployment) => ({
    id: "deployment-" + deployment.id, at: deployment.updated_at, source: "Cluster deployment",
    action: deployment.cluster_name, status: deployment.status, detail: deployment.id,
  })),
].sort((left, right) => right.at.localeCompare(left.at)).slice(0, 100));

async function refresh(): Promise<void> {
  if (!props.tenantId || !props.projectId) {
    nodes.value = []; commands.value = []; deployments.value = []; tasks.value = []; auditEvents.value = []; chainVerification.value = null;
    globalAuditEvents.value = []; globalChainVerification.value = null;
    globalAuditAvailable.value = false; globalAuditError.value = "";
    return;
  }
  loading.value = true;
  error.value = "";
  try {
    const [taskPage, nodePage, deploymentPage] = await Promise.all([
      getTasks(props.tenantId, props.projectId),
      getAgentNodes(props.tenantId, props.projectId),
      getClusterDeployments(props.tenantId, props.projectId),
    ]);
    tasks.value = taskPage.results;
    nodes.value = nodePage.results;
    deployments.value = deploymentPage.results;
    const commandPages = await Promise.all(nodes.value.map((node) => getAgentCommands(node.id)));
    commands.value = commandPages.flatMap((page) => page.results);
    auditError.value = "";
    globalAuditError.value = "";
    try {
      const [page, verification] = await Promise.all([
        fetchAuditPage(),
        verifyAuditChain(props.tenantId),
      ]);
      auditEvents.value = page.results;
      auditTotal.value = page.count;
      chainVerification.value = verification;
    } catch (cause) {
      auditEvents.value = [];
      chainVerification.value = null;
      auditError.value = cause instanceof Error ? cause.message : "Audit access is unavailable.";
    }
    globalAuditAvailable.value = false;
    globalAuditEvents.value = [];
    globalChainVerification.value = null;
    try {
      const [globalPage, globalVerification] = await Promise.all([
        fetchGlobalAuditPage(),
        verifyGlobalAuditChain(),
      ]);
      globalAuditEvents.value = globalPage.results;
      globalTotal.value = globalPage.count;
      globalChainVerification.value = globalVerification;
      globalAuditAvailable.value = true;
    } catch (cause) {
      if (!(cause instanceof ApiError && cause.status === 403)) {
        globalAuditError.value =
          cause instanceof Error ? cause.message : "Global audit access is unavailable.";
      }
    }
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Unable to load operational history.";
  } finally {
    loading.value = false;
  }
}

function tagType(value: string): "success" | "warning" | "danger" | "info" {
  if (["succeeded", "online", "healthy"].includes(value)) return "success";
  if (["queued", "running", "waiting_approval", "preflight_queued", "provisioning"].includes(value)) return "warning";
  if (["failed", "revoked", "cancelled"].includes(value)) return "danger";
  return "info";
}

function fetchAuditPage() {
  return getAuditEvents(props.tenantId, {
    projectId: props.projectId,
    q: auditSearch.value,
    outcome: auditOutcome.value,
    from: auditRange.value?.[0],
    to: auditRange.value?.[1],
    limit: auditPageSize.value,
    offset: (auditPage.value - 1) * auditPageSize.value,
  });
}

async function loadAudit(): Promise<void> {
  auditLoading.value = true;
  auditError.value = "";
  try {
    const page = await fetchAuditPage();
    auditEvents.value = page.results;
    auditTotal.value = page.count;
  } catch (cause) {
    auditEvents.value = [];
    auditTotal.value = 0;
    auditError.value =
      cause instanceof Error ? cause.message : "Audit access is unavailable.";
  } finally {
    auditLoading.value = false;
  }
}

function applyAuditFilters(): void {
  auditPage.value = 1;
  void loadAudit();
}

function resetAuditFilters(): void {
  auditSearch.value = "";
  auditOutcome.value = "";
  auditRange.value = null;
  auditPage.value = 1;
  void loadAudit();
}

function changeAuditPage(page: number): void {
  auditPage.value = page;
  void loadAudit();
}

function showAuditEvent(row: AuditEvent | GlobalAuditEvent): void {
  auditDetail.value = row;
  auditDetailOpen.value = true;
}

function fetchGlobalAuditPage() {
  return getGlobalAuditEvents({
    q: globalSearch.value,
    outcome: globalOutcome.value,
    from: globalRange.value?.[0],
    to: globalRange.value?.[1],
    limit: globalPageSize.value,
    offset: (globalPage.value - 1) * globalPageSize.value,
  });
}

async function loadGlobalAudit(): Promise<void> {
  globalLoading.value = true;
  globalAuditError.value = "";
  try {
    const page = await fetchGlobalAuditPage();
    globalAuditEvents.value = page.results;
    globalTotal.value = page.count;
    globalAuditAvailable.value = true;
  } catch (cause) {
    globalAuditEvents.value = [];
    globalTotal.value = 0;
    if (!(cause instanceof ApiError && cause.status === 403)) {
      globalAuditError.value =
        cause instanceof Error ? cause.message : "Global audit access is unavailable.";
    }
  } finally {
    globalLoading.value = false;
  }
}

function applyGlobalFilters(): void {
  globalPage.value = 1;
  void loadGlobalAudit();
}

function resetGlobalFilters(): void {
  globalSearch.value = "";
  globalOutcome.value = "";
  globalRange.value = null;
  globalPage.value = 1;
  void loadGlobalAudit();
}

function changeGlobalPage(page: number): void {
  globalPage.value = page;
  void loadGlobalAudit();
}

watch(() => [props.tenantId, props.projectId], () => void refresh());

function downloadBlob(blob: Blob, filename: string): void {
  const url = URL.createObjectURL(blob);
  const link = document.createElement("a");
  link.href = url;
  link.download = filename;
  link.click();
  URL.revokeObjectURL(url);
}

async function exportAuditCsv(): Promise<void> {
  exportingAudit.value = true;
  auditError.value = "";
  try {
    const blob = await exportAuditEvents(props.tenantId, {
      projectId: props.projectId,
      q: auditSearch.value,
      outcome: auditOutcome.value,
      from: auditRange.value?.[0],
      to: auditRange.value?.[1],
    });
    downloadBlob(blob, `audit-events-${props.projectId}.csv`);
  } catch (cause) {
    auditError.value =
      cause instanceof Error ? cause.message : "Unable to export audit events.";
  } finally {
    exportingAudit.value = false;
  }
}

async function exportGlobalAuditCsv(): Promise<void> {
  exportingGlobalAudit.value = true;
  globalAuditError.value = "";
  try {
    const blob = await exportGlobalAuditEvents({
      q: globalSearch.value,
      outcome: globalOutcome.value,
      from: globalRange.value?.[0],
      to: globalRange.value?.[1],
    });
    downloadBlob(blob, "audit-events-global.csv");
  } catch (cause) {
    globalAuditError.value =
      cause instanceof Error ? cause.message : "Unable to export audit events.";
  } finally {
    exportingGlobalAudit.value = false;
  }
}

onMounted(() => void refresh());
</script>

<template>
  <section class="operations-view">
    <header class="operations-heading">
      <div><p class="eyebrow">EXECUTION TRACE</p><h3>Audit & Activity</h3>
        <p>Timeline assembled from persisted tasks, agent commands and cluster deployment records.</p>
      </div>
      <div class="operations-heading-actions">
        <el-button plain :loading="exportingAudit" @click="exportAuditCsv">
          Export CSV
        </el-button>
        <el-button plain :loading="loading" @click="refresh">Refresh</el-button>
      </div>
    </header>
    <el-alert v-if="chainVerification?.valid" type="success" :closable="false" show-icon :title="'Audit hash chain verified: ' + chainVerification.verified_count + ' events.'">
    </el-alert>
    <el-alert v-else-if="chainVerification && !chainVerification.valid" type="error" :closable="false" show-icon :title="'Audit chain integrity failure at event ' + chainVerification.invalid_event_id" />
    <el-alert v-if="auditError" :title="auditError" type="warning" show-icon :closable="true" @close="auditError = ''" />
    <el-alert v-if="error" :title="error" type="error" show-icon :closable="true" @close="error = ''" />
    <div class="operations-panel">
      <div class="operations-panel-heading"><h4>Security audit events</h4><span>APPEND-ONLY · HASH-CHAINED</span></div>
      <div style="display: flex; flex-wrap: wrap; gap: 8px; margin: 12px 0">
        <el-input
          v-model="auditSearch"
          clearable
          style="width: 280px"
          :placeholder="t('Search event, resource or actor')"
          @keyup.enter="applyAuditFilters"
          @clear="applyAuditFilters"
        />
        <el-select
          v-model="auditOutcome"
          clearable
          style="width: 150px"
          :placeholder="t('Outcome')"
          @change="applyAuditFilters"
        >
          <el-option value="success" label="success" />
          <el-option value="denied" label="denied" />
          <el-option value="failure" label="failure" />
        </el-select>
        <el-date-picker
          v-model="auditRange"
          type="daterange"
          value-format="YYYY-MM-DD"
          :start-placeholder="t('From')"
          :end-placeholder="t('To')"
          @change="applyAuditFilters"
        />
        <el-button plain @click="applyAuditFilters">{{ t("Apply") }}</el-button>
        <el-button text @click="resetAuditFilters">{{ t("Reset") }}</el-button>
      </div>
      <el-table v-loading="auditLoading" :data="auditEvents" size="small" class="task-table" @row-click="showAuditEvent">
        <el-table-column label="Time" min-width="165">
          <template #default="scope">{{ new Date(scope.row.created_at).toLocaleString() }}</template>
        </el-table-column>
        <el-table-column prop="actor_username" label="Actor" min-width="120" />
        <el-table-column prop="event_type" label="Event" min-width="210" />
        <el-table-column prop="resource_type" label="Resource" min-width="140" />
        <el-table-column label="Outcome" min-width="100">
          <template #default="scope"><el-tag :type="scope.row.outcome === 'success' ? 'success' : scope.row.outcome === 'denied' ? 'warning' : 'danger'" size="small">{{ scope.row.outcome }}</el-tag></template>
        </el-table-column>
        <el-table-column label="Event hash" min-width="150">
          <template #default="scope"><code>{{ scope.row.event_hash.slice(0, 16) }}</code></template>
        </el-table-column>
      </el-table>
      <el-empty v-if="!auditLoading && !auditEvents.length && !auditError" :description="t('No security audit events recorded yet')" :image-size="56" />
      <el-pagination
        v-if="auditTotal > auditPageSize"
        layout="total, prev, pager, next"
        :total="auditTotal"
        :page-size="auditPageSize"
        :current-page="auditPage"
        @current-change="changeAuditPage"
      />
      <el-drawer v-model="auditDetailOpen" size="520px" :title="t('Audit event detail')">
        <el-descriptions v-if="auditDetail" :column="1" border size="small">
          <el-descriptions-item :label="t('Event')">{{ auditDetail.event_type }}</el-descriptions-item>
          <el-descriptions-item :label="t('Actor')">{{ auditDetail.actor_username || "—" }}</el-descriptions-item>
          <el-descriptions-item :label="t('Resource')">{{ auditDetail.resource_type }} / {{ auditDetail.resource_id }}</el-descriptions-item>
          <el-descriptions-item :label="t('Outcome')">{{ auditDetail.outcome }}</el-descriptions-item>
          <el-descriptions-item :label="t('Request ID')">{{ auditDetail.request_id || "—" }}</el-descriptions-item>
          <el-descriptions-item :label="t('Remote address')">{{ auditDetail.remote_addr || "—" }}</el-descriptions-item>
          <el-descriptions-item :label="t('User agent')">{{ auditDetail.user_agent || "—" }}</el-descriptions-item>
          <el-descriptions-item :label="t('Previous hash')"><code>{{ auditDetail.previous_hash || "—" }}</code></el-descriptions-item>
          <el-descriptions-item :label="t('Event hash')"><code>{{ auditDetail.event_hash }}</code></el-descriptions-item>
        </el-descriptions>
        <p class="eyebrow" style="margin-top: 16px">{{ t("Metadata") }}</p>
        <pre style="white-space: pre-wrap; word-break: break-word">{{ JSON.stringify(auditDetail?.metadata ?? {}, null, 2) }}</pre>
      </el-drawer>
      <p class="operations-note">The per-tenant hash chain detects event alteration or removal within the retained chain. Current event coverage includes tenant member changes, Agent node enrollment/revocation, command queue/approval, connector approval/installation/status changes and cluster deployment create/cancel/handoff. A hash chain detects alteration and middle-of-chain deletion; deletion of the latest tail requires an externally anchored head hash. Backup, retention and external WORM export are still required for production-grade immutability.</p>
    </div>
    <div v-if="globalAuditAvailable" class="operations-panel">
      <div class="operations-panel-heading"><h4>Platform authentication chain</h4><span>PLATFORM ADMIN · GLOBAL</span>
        <el-button plain :loading="exportingGlobalAudit" @click="exportGlobalAuditCsv">Export CSV</el-button>
      </div>
      <div style="display: flex; flex-wrap: wrap; gap: 8px; margin: 12px 0">
        <el-input
          v-model="globalSearch"
          clearable
          style="width: 280px"
          :placeholder="t('Search event, resource or actor')"
          @keyup.enter="applyGlobalFilters"
          @clear="applyGlobalFilters"
        />
        <el-select
          v-model="globalOutcome"
          clearable
          style="width: 150px"
          :placeholder="t('Outcome')"
          @change="applyGlobalFilters"
        >
          <el-option value="success" label="success" />
          <el-option value="denied" label="denied" />
          <el-option value="failure" label="failure" />
        </el-select>
        <el-date-picker
          v-model="globalRange"
          type="daterange"
          value-format="YYYY-MM-DD"
          :start-placeholder="t('From')"
          :end-placeholder="t('To')"
          @change="applyGlobalFilters"
        />
        <el-button plain @click="applyGlobalFilters">{{ t("Apply") }}</el-button>
        <el-button text @click="resetGlobalFilters">{{ t("Reset") }}</el-button>
      </div>
      <el-alert v-if="globalChainVerification?.valid" type="success" :closable="false" show-icon :title="'Global authentication chain verified: ' + globalChainVerification.verified_count + ' events.'" />
      <el-alert v-else-if="globalChainVerification && !globalChainVerification.valid" type="error" :closable="false" show-icon :title="'Global authentication chain integrity failure at event ' + globalChainVerification.invalid_event_id" />
      <el-table v-loading="globalLoading" :data="globalAuditEvents" size="small" class="task-table" @row-click="showAuditEvent">
        <el-table-column label="Time" min-width="165">
          <template #default="scope">{{ new Date(scope.row.created_at).toLocaleString() }}</template>
        </el-table-column>
        <el-table-column prop="actor_username" label="Actor" min-width="120" />
        <el-table-column prop="event_type" label="Event" min-width="210" />
        <el-table-column prop="resource_type" label="Resource" min-width="140" />
        <el-table-column label="Outcome" min-width="100">
          <template #default="scope"><el-tag :type="scope.row.outcome === 'success' ? 'success' : scope.row.outcome === 'denied' ? 'warning' : 'danger'" size="small">{{ scope.row.outcome }}</el-tag></template>
        </el-table-column>
        <el-table-column label="Event hash" min-width="150">
          <template #default="scope"><code>{{ scope.row.event_hash.slice(0, 16) }}</code></template>
        </el-table-column>
      </el-table>
      <el-empty v-if="!globalLoading && !globalAuditEvents.length" :description="t('No global authentication events recorded yet')" :image-size="56" />
      <el-pagination
        v-if="globalTotal > globalPageSize"
        layout="total, prev, pager, next"
        :total="globalTotal"
        :page-size="globalPageSize"
        :current-page="globalPage"
        @current-change="changeGlobalPage"
      />
      <p class="operations-note">Authentication success, failure and sign-out events are recorded before a tenant is known, so they live in a separate global hash chain. This chain is read-only and visible only to platform administrators.</p>
    </div>
    <el-alert v-if="globalAuditError" :title="globalAuditError" type="warning" show-icon :closable="true" @close="globalAuditError = ''" />
    <div class="operations-panel">
      <div class="operations-panel-heading"><h4>Recent activity</h4><span>LAST 100 RECORDS</span></div>
      <el-table :data="activities" size="small" class="task-table">
        <el-table-column label="Time" min-width="165">
          <template #default="scope">{{ new Date(scope.row.at).toLocaleString() }}</template>
        </el-table-column>
        <el-table-column prop="source" label="Source" min-width="140" />
        <el-table-column prop="action" label="Action" min-width="170" />
        <el-table-column label="Status" min-width="125">
          <template #default="scope"><el-tag :type="tagType(scope.row.status)" size="small">{{ scope.row.status }}</el-tag></template>
        </el-table-column>
        <el-table-column label="Record ID" min-width="140">
          <template #default="scope"><code>{{ scope.row.detail.slice(0, 12) }}</code></template>
        </el-table-column>
      </el-table>
      <el-empty v-if="!loading && !activities.length" description="No persisted execution records in this project" :image-size="60" />
    </div>
  </section>
</template>
