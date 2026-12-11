<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, watch } from "vue";
import {
  cancelCodingRun,
  createCodingRepository,
  createCodingRun,
  getCodingRepositories,
  getCodingRunEvents,
  getCodingRuns,
  retryCodingRun,
  reviewCodingRun,
  rotateCodingRepositoryToken,
  type CodingRepository,
  type CodingRun,
  type CodingRunEvent,
} from "../services/api";
import { t } from "../i18n";

const props = defineProps<{ tenantId: string; projectId: string }>();

const repositories = ref<CodingRepository[]>([]);
const runs = ref<CodingRun[]>([]);
const events = ref<CodingRunEvent[]>([]);
const repositoryId = ref("");
const selectedRunId = ref("");
const reviewNote = ref("");
const objective = ref("");
const baseBranch = ref("");
const repositoryName = ref("");
const repositoryUrl = ref("");
const repositoryBranch = ref("main");
const error = ref("");
const notice = ref("");
const busy = ref(false);
const loading = ref(false);
const showRepositoryForm = ref(false);
const runnerToken = ref("");
const showToken = ref(false);
let timer: number | undefined;

const selectedRun = computed(
  () => runs.value.find((run) => run.id === selectedRunId.value) ?? null,
);
const selectedRepository = computed(
  () => repositories.value.find((repository) => repository.id === repositoryId.value) ?? null,
);

function statusType(status: string): "success" | "warning" | "danger" | "info" {
  if (status === "succeeded") return "success";
  if (status === "running") return "warning";
  if (status === "failed" || status === "cancelled") return "danger";
  return "info";
}

function shortSha(value: string): string {
  return value ? value.slice(0, 12) : "";
}

function relative(value: string | null): string {
  if (!value) return "";
  const delta = Date.now() - new Date(value).getTime();
  const minutes = Math.max(0, Math.round(delta / 60000));
  if (minutes < 1) return t("just now");
  if (minutes < 60) return `${minutes}m`;
  const hours = Math.round(minutes / 60);
  if (hours < 24) return `${hours}h`;
  return `${Math.round(hours / 24)}d`;
}

async function loadRepositories(): Promise<void> {
  if (!props.tenantId || !props.projectId) {
    repositories.value = [];
    return;
  }
  const page = await getCodingRepositories(props.tenantId, props.projectId);
  repositories.value = page.results;
  if (!repositoryId.value || !repositories.value.some((item) => item.id === repositoryId.value)) {
    repositoryId.value = repositories.value[0]?.id ?? "";
    baseBranch.value = selectedRepository.value?.default_branch ?? "";
  }
}

async function loadRuns(): Promise<void> {
  if (!props.tenantId || !props.projectId) {
    runs.value = [];
    return;
  }
  const page = await getCodingRuns(props.tenantId, props.projectId);
  runs.value = page.results;
  if (selectedRunId.value) {
    const updated = runs.value.find((run) => run.id === selectedRunId.value);
    if (updated) await loadEvents(updated.id);
  }
}

function selectRun(run: CodingRun): void {
  selectedRunId.value = run.id;
  void loadEvents(run.id);
}

async function loadEvents(runId: string): Promise<void> {
  if (!runId) {
    events.value = [];
    return;
  }
  events.value = (await getCodingRunEvents(runId)).results;
}

async function load(): Promise<void> {
  if (!props.tenantId || !props.projectId) return;
  loading.value = true;
  error.value = "";
  try {
    await Promise.all([loadRepositories(), loadRuns()]);
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Unable to load coding workbench.";
  } finally {
    loading.value = false;
  }
}

async function addRepository(): Promise<void> {
  if (!repositoryName.value.trim() || !repositoryUrl.value.trim()) return;
  busy.value = true;
  error.value = "";
  notice.value = "";
  try {
    const created = await createCodingRepository(props.tenantId, props.projectId, {
      name: repositoryName.value.trim(),
      remote_url: repositoryUrl.value.trim(),
      default_branch: repositoryBranch.value.trim() || "main",
    });
    repositories.value = [...repositories.value, created];
    repositoryId.value = created.id;
    baseBranch.value = created.default_branch;
    runnerToken.value = created.runner_token;
    showToken.value = true;
    showRepositoryForm.value = false;
    repositoryName.value = "";
    repositoryUrl.value = "";
    notice.value = t("Repository added. Copy the runner token now; it is shown once.");
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Unable to add repository.";
  } finally {
    busy.value = false;
  }
}

async function addRun(): Promise<void> {
  if (!repositoryId.value || !objective.value.trim()) return;
  busy.value = true;
  error.value = "";
  notice.value = "";
  try {
    const run = await createCodingRun(props.tenantId, props.projectId, {
      repository_id: repositoryId.value,
      objective: objective.value.trim(),
      base_branch: baseBranch.value.trim() || undefined,
    });
    runs.value = [run, ...runs.value.filter((item) => item.id !== run.id)];
    selectedRunId.value = run.id;
    objective.value = "";
    await loadEvents(run.id);
    notice.value = t("Coding run queued. A runner can now claim it.");
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Unable to queue coding run.";
  } finally {
    busy.value = false;
  }
}

async function cancel(run: CodingRun): Promise<void> {
  if (busy.value) return;
  if (!window.confirm(t("Cancel this coding run?"))) return;
  busy.value = true;
  error.value = "";
  try {
    const updated = await cancelCodingRun(run.id);
    runs.value = runs.value.map((item) => (item.id === updated.id ? updated : item));
    await loadEvents(updated.id);
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Unable to cancel coding run.";
  } finally {
    busy.value = false;
  }
}

async function review(decision: "approve" | "reject"): Promise<void> {
  const run = selectedRun.value;
  if (!run || busy.value) return;
  if (decision === "reject" && !window.confirm(t("Reject this run and allow a retry?"))) return;
  busy.value = true;
  error.value = "";
  try {
    const updated = await reviewCodingRun(run.id, decision, reviewNote.value.trim());
    runs.value = runs.value.map((item) => (item.id === updated.id ? updated : item));
    await loadEvents(updated.id);
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Unable to review coding run.";
  } finally {
    busy.value = false;
  }
}

async function retry(run: CodingRun): Promise<void> {
  if (busy.value) return;
  busy.value = true;
  error.value = "";
  try {
    const created = await retryCodingRun(run.id);
    runs.value = [created, ...runs.value.filter((item) => item.id !== created.id)];
    selectedRunId.value = created.id;
    await loadEvents(created.id);
    notice.value = t("Retry queued. A runner can now claim it.");
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Unable to retry coding run.";
  } finally {
    busy.value = false;
  }
}

async function rotateToken(): Promise<void> {
  if (!repositoryId.value || busy.value) return;
  if (!window.confirm(t("Rotate the runner token? The current runner will lose access immediately."))) return;
  busy.value = true;
  error.value = "";
  try {
    const rotated = await rotateCodingRepositoryToken(props.tenantId, props.projectId, repositoryId.value);
    runnerToken.value = rotated.runner_token;
    showToken.value = true;
    notice.value = t("Runner token rotated. Copy it now; it is shown once.");
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Unable to rotate runner token.";
  } finally {
    busy.value = false;
  }
}

async function copyToken(): Promise<void> {
  if (!runnerToken.value) return;
  try {
    await navigator.clipboard.writeText(runnerToken.value);
    notice.value = t("Runner token copied.");
  } catch {
    notice.value = t("Copy failed. Select the token manually.");
  }
}

watch(
  () => [props.tenantId, props.projectId],
  () => {
    selectedRunId.value = "";
    events.value = [];
    void load();
  },
);
watch(repositoryId, () => {
  baseBranch.value = selectedRepository.value?.default_branch ?? "";
});
onMounted(() => {
  void load();
  timer = window.setInterval(() => {
    void loadRuns();
  }, 5000);
});
onUnmounted(() => {
  if (timer !== undefined) window.clearInterval(timer);
});
</script>

<template>
  <section class="coding-workbench">
    <header class="coding-header">
      <div>
        <h2>{{ t("Coding Workbench") }}</h2>
        <p>
          {{ t("Queue coding objectives, let a trusted runner claim them, and review the diff, tests and pull request before merge.") }}
        </p>
      </div>
      <el-button text type="primary" @click="showRepositoryForm = !showRepositoryForm">
        ＋ {{ t("Repository") }}
      </el-button>
    </header>

    <el-alert v-if="error" :title="error" type="error" show-icon :closable="true" @close="error = ''" />
    <el-alert v-if="notice" :title="notice" type="success" show-icon :closable="true" @close="notice = ''" />

    <div v-if="showRepositoryForm" class="coding-form">
      <el-input v-model="repositoryName" :placeholder="t('Repository name')" />
      <el-input v-model="repositoryUrl" :placeholder="t('HTTPS Git repository URL')" />
      <el-input v-model="repositoryBranch" :placeholder="t('Default branch')" />
      <el-button type="primary" :loading="busy" :disabled="!repositoryName || !repositoryUrl" @click="addRepository">
        {{ t("Add repository") }}
      </el-button>
    </div>

    <div v-if="showToken" class="token-panel">
      <div>
        <strong>{{ t("Runner token") }}</strong>
        <p>{{ t("Store it in the runner secret store. It is not shown again.") }}</p>
        <code>{{ runnerToken }}</code>
      </div>
      <div class="token-actions">
        <el-button size="small" @click="copyToken">{{ t("Copy") }}</el-button>
        <el-button size="small" text @click="showToken = false">{{ t("Hide") }}</el-button>
      </div>
    </div>

    <div class="coding-grid">
      <aside class="coding-sidebar">
        <div class="repository-row">
          <el-select v-model="repositoryId" :placeholder="t('Select repository')" class="full-width">
            <el-option v-for="repository in repositories" :key="repository.id" :label="repository.name" :value="repository.id" />
          </el-select>
          <el-button v-if="repositoryId" text type="primary" :loading="busy" @click="rotateToken">
            {{ t("Rotate token") }}
          </el-button>
        </div>
        <el-input
          v-model="objective"
          type="textarea"
          :rows="4"
          :placeholder="t('What should the runner change? Include acceptance criteria.')"
        />
        <el-input v-model="baseBranch" :placeholder="t('Base branch')" />
        <el-button
          type="primary"
          class="full-width"
          :loading="busy"
          :disabled="!repositoryId || !objective.trim()"
          @click="addRun"
        >
          {{ t("Queue coding run") }}
        </el-button>
        <el-empty v-if="!loading && repositories.length === 0" :description="t('Add a repository to start')" :image-size="64" />
        <div class="coding-run-list">
          <button
            v-for="run in runs"
            :key="run.id"
            type="button"
            class="coding-run-item"
            :class="{ active: run.id === selectedRunId }"
            @click="selectRun(run)"
          >
            <span class="run-objective">{{ run.objective }}</span>
            <span class="run-meta">
              <el-tag size="small" :type="statusType(run.status)">{{ t(run.status) }}</el-tag>
              <small>{{ relative(run.created_at) }}</small>
            </span>
          </button>
        </div>
      </aside>

      <main class="coding-detail">
        <el-empty v-if="!selectedRun" :description="t('Select a coding run to inspect its evidence.')" />
        <template v-else>
          <div class="detail-head">
            <div>
              <h3>{{ selectedRun.objective }}</h3>
              <small>
                {{ selectedRun.base_branch }} · {{ selectedRun.runner_id || t("Unclaimed") }}
                <span v-if="selectedRun.lease_expires_at"> · {{ t("lease") }} {{ relative(selectedRun.lease_expires_at) }}</span>
              </small>
            </div>
            <el-tag :type="statusType(selectedRun.status)">{{ t(selectedRun.status) }}</el-tag>
          </div>
          <div class="detail-actions">
            <el-button
              v-if="selectedRun.status === 'queued' || selectedRun.status === 'running'"
              size="small"
              type="danger"
              plain
              :loading="busy"
              @click="cancel(selectedRun)"
            >
              {{ t("Cancel run") }}
            </el-button>
            <template v-if="selectedRun.status === 'succeeded' && selectedRun.review_status === 'pending'">
              <el-input v-model="reviewNote" size="small" :placeholder="t('Review note')" />
              <el-button size="small" type="success" :loading="busy" @click="review('approve')">
                {{ t("Approve run") }}
              </el-button>
              <el-button size="small" type="danger" plain :loading="busy" @click="review('reject')">
                {{ t("Reject run") }}
              </el-button>
            </template>
            <el-button
              v-if="selectedRun.status === 'failed' || selectedRun.status === 'cancelled' || (selectedRun.status === 'succeeded' && selectedRun.review_status === 'rejected')"
              size="small"
              :loading="busy"
              @click="retry(selectedRun)"
            >
              {{ t("Retry run") }}
            </el-button>
            <a v-if="selectedRun.pull_request_url" :href="selectedRun.pull_request_url" target="_blank" rel="noopener">
              {{ t("Open pull request") }} ↗
            </a>
          </div>
          <el-alert v-if="selectedRun.review_status !== 'pending'" :title="t('Review') + ': ' + t('review ' + selectedRun.review_status)" :type="selectedRun.review_status === 'approved' ? 'success' : 'warning'" :closable="false">
            <span v-if="selectedRun.review_note">{{ selectedRun.review_note }}</span>
            <span v-if="selectedRun.retry_of"> · {{ t("Retry of") }} {{ selectedRun.retry_of.slice(0, 8) }}</span>
          </el-alert>
          <el-alert v-if="selectedRun.error" :title="selectedRun.error" type="error" :closable="false" />
          <div v-if="selectedRun.commit_sha" class="evidence-row">
            <span>{{ t("Commit") }}</span>
            <code>{{ shortSha(selectedRun.commit_sha) }}</code>
          </div>
          <section v-if="selectedRun.diff" class="evidence">
            <h4>{{ t("Diff") }}</h4>
            <pre>{{ selectedRun.diff }}</pre>
          </section>
          <section v-if="selectedRun.test_report" class="evidence">
            <h4>{{ t("Test report") }}</h4>
            <pre>{{ selectedRun.test_report }}</pre>
          </section>
          <section class="evidence">
            <h4>{{ t("Runner log") }}</h4>
            <div v-if="events.length === 0" class="empty-log">{{ t("No runner events yet.") }}</div>
            <ol v-else class="event-list">
              <li v-for="event in events" :key="event.id" :class="event.level">
                <small>{{ relative(event.created_at) }}</small>
                <span>{{ event.message }}</span>
              </li>
            </ol>
          </section>
        </template>
      </main>
    </div>
  </section>
</template>

<style scoped>
.coding-workbench {
  display: flex;
  flex-direction: column;
  gap: 16px;
  min-width: 0;
}
.coding-header {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 16px;
}
.coding-header h2 {
  margin: 0 0 4px;
}
.coding-header p {
  margin: 0;
  max-width: 760px;
  color: var(--el-text-color-secondary);
  line-height: 1.5;
}
.coding-form {
  display: grid;
  grid-template-columns: repeat(3, minmax(0, 1fr)) auto;
  gap: 8px;
  padding: 12px;
  border: 1px solid var(--el-border-color);
  border-radius: 8px;
}
.token-panel {
  display: flex;
  justify-content: space-between;
  gap: 16px;
  padding: 12px;
  border: 1px solid var(--el-color-warning-light-5);
  border-radius: 8px;
  background: var(--el-color-warning-light-9);
}
.token-panel p {
  margin: 4px 0 8px;
  color: var(--el-text-color-secondary);
}
.token-panel code {
  word-break: break-all;
}
.token-actions {
  display: flex;
  align-items: flex-start;
  gap: 4px;
}
.coding-grid {
  display: grid;
  grid-template-columns: 320px minmax(0, 1fr);
  gap: 16px;
  min-height: 480px;
}
.coding-sidebar {
  display: flex;
  flex-direction: column;
  gap: 8px;
  min-width: 0;
}
.repository-row {
  display: flex;
  align-items: center;
  gap: 4px;
}
.repository-row .el-select {
  min-width: 0;
}
.coding-run-list {
  display: flex;
  flex-direction: column;
  gap: 6px;
  margin-top: 8px;
  max-height: 420px;
  overflow: auto;
}
.coding-run-item {
  display: flex;
  flex-direction: column;
  gap: 6px;
  padding: 10px;
  text-align: left;
  border: 1px solid var(--el-border-color);
  border-radius: 8px;
  background: var(--el-bg-color);
  cursor: pointer;
}
.coding-run-item.active {
  border-color: var(--el-color-primary);
  background: var(--el-color-primary-light-9);
}
.run-objective {
  overflow: hidden;
  display: -webkit-box;
  -webkit-line-clamp: 2;
  -webkit-box-orient: vertical;
}
.run-meta {
  display: flex;
  align-items: center;
  justify-content: space-between;
}
.coding-detail {
  min-width: 0;
  padding: 16px;
  border: 1px solid var(--el-border-color);
  border-radius: 8px;
}
.detail-head {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 12px;
}
.detail-head h3 {
  margin: 0 0 4px;
}
.detail-actions {
  display: flex;
  align-items: center;
  gap: 12px;
  margin: 12px 0;
}
.evidence-row {
  display: flex;
  align-items: center;
  gap: 8px;
  margin: 8px 0;
}
.evidence {
  margin-top: 16px;
}
.evidence h4 {
  margin: 0 0 8px;
}
.evidence pre {
  max-height: 320px;
  overflow: auto;
  padding: 12px;
  border-radius: 8px;
  background: var(--el-fill-color-light);
  white-space: pre-wrap;
  word-break: break-word;
}
.event-list {
  margin: 0;
  padding-left: 20px;
}
.event-list li {
  margin-bottom: 6px;
}
.event-list li.error {
  color: var(--el-color-danger);
}
.event-list li.warning {
  color: var(--el-color-warning);
}
.event-list small {
  margin-right: 8px;
  color: var(--el-text-color-secondary);
}
.empty-log {
  color: var(--el-text-color-secondary);
}
.full-width {
  width: 100%;
}
@media (max-width: 900px) {
  .coding-grid {
    grid-template-columns: 1fr;
  }
  .coding-form {
    grid-template-columns: 1fr;
  }
}
</style>
