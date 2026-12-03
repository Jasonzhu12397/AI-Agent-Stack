<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, watch } from "vue";
import {
  getAgentNodes,
  getAuditEvents,
  getTasks,
  verifyAuditChain,
  type AgentNode,
  type Project,
  type Task,
  type Tenant,
} from "../services/api";
import { t } from "../i18n";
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
const latestTasks = computed(() => tasks.value.slice(0, 6));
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
  return date.toLocaleString();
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
    <header class="dashboard-head">
      <div>
        <p class="eyebrow">{{ t("Control plane") }}</p>
        <h3>{{ t("Overview") }}</h3>
        <p>{{ t("Live counts are scoped to the selected project. No demo metrics are substituted for missing backend data.") }}</p>
      </div>
      <div class="dashboard-actions">
        <el-select class="dashboard-context" :model-value="tenantId" @update:model-value="chooseTenant">
          <el-option v-for="tenant in tenants" :key="tenant.id" :label="tenant.name" :value="tenant.id" />
        </el-select>
        <el-select class="dashboard-context" :model-value="projectId" @update:model-value="chooseProject">
          <el-option v-for="project in projects" :key="project.id" :label="project.name" :value="project.id" />
        </el-select>
        <router-link class="dashboard-link" to="/workflows">{{ t("Run a workflow") }}</router-link>
        <el-button type="primary" plain :loading="loading" @click="refresh">{{ t("Refresh data") }}</el-button>
      </div>
    </header>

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

    <div class="dashboard-panels">
      <section class="dashboard-panel">
        <div class="dashboard-panel-heading">
          <h4>{{ t("Recent execution") }}</h4>
          <span>{{ databaseLabel.toUpperCase() }} TASK STATE</span>
        </div>
        <div v-for="task in latestTasks" :key="task.id" class="dashboard-task">
          <div class="dashboard-task-main">
            <strong>{{ task.task_type }}</strong>
            <small>{{ task.id.slice(0, 12) }} · {{ formatTime(task.created_at) }}</small>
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
        <el-empty v-if="!loading && !nodes.length" :description="t('Enroll an EPH or target agent to begin')" :image-size="72" />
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
