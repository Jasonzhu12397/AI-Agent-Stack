<script setup lang="ts">
import { computed, onMounted, ref, watch } from "vue";
import {
  ApiError,
  createExternalAgent,
  deleteExternalAgent,
  getExternalAgents,
  getExternalAgentTasks,
  testExternalAgent,
  runExternalAgentPrompt,
  type ExternalAgent,
  type ExternalAgentDelegation,
} from "../services/api";
import type { ExternalAgentTask } from "../services/api";
import { activeProjectId, activeTenantId, loadWorkspace } from "../state/workspace";
import { t, tf } from "../i18n";

const agents = ref<ExternalAgent[]>([]);
const tasks = ref<ExternalAgentTask[]>([]);
const taskOpen = ref(false);
const taskSummary = computed(() => {
  const settled = tasks.value.filter((task) => task.status === "succeeded").length;
  const failed = tasks.value.filter(
    (task) => task.status === "failed" || task.status === "timed_out",
  ).length;
  const latencies = tasks.value
    .filter((task) => task.created_at && task.completed_at)
    .map((task) => new Date(task.completed_at as string).getTime() - new Date(task.created_at as string).getTime())
    .filter((value) => Number.isFinite(value) && value >= 0)
    .sort((left, right) => left - right);
  const median = latencies.length ? latencies[Math.floor(latencies.length / 2)] : null;
  return {
    total: tasks.value.length,
    settled,
    failed,
    running: tasks.value.filter((task) => task.status === "queued" || task.status === "running").length,
    median,
  };
});
const taskDetail = ref<ExternalAgentTask | null>(null);
const delegateOpen = ref(false);
const delegateAgent = ref<ExternalAgent | null>(null);
const delegatePrompt = ref("");
const delegateBusy = ref(false);
const delegateError = ref("");
const delegation = ref<ExternalAgentDelegation | null>(null);
const protocols = ref<string[]>([]);
const loading = ref(false);
const busy = ref<string | null>(null);
const message = ref("");
const error = ref("");
const form = ref({
  name: "",
  base_url: "",
  protocol: "rest",
  tool_name: "",
  source_url: "",
  source_commit: "",
  host_confirmed: false,
  auth_type: "none",
  priority: 0,
  api_key: "",
  oauth_token_url: "",
  oauth_client_id: "",
  oauth_client_secret: "",
  oauth_scope: "",
});
const hasScope = computed(() => Boolean(activeTenantId.value && activeProjectId.value));
const canCreate = computed(
  () =>
    hasScope.value &&
    form.value.name.trim() !== "" &&
    form.value.base_url.trim() !== "" &&
    (form.value.protocol !== "mcp" ||
      (form.value.source_url.trim() !== "" &&
        /^[0-9a-fA-F]{40}$/.test(form.value.source_commit.trim()) &&
        form.value.host_confirmed)) &&
    (form.value.auth_type === "none" ||
      (form.value.auth_type === "api_key" && form.value.api_key.trim() !== "") ||
      (form.value.auth_type === "oauth_client_credentials" &&
        form.value.oauth_token_url.trim() !== "" &&
        form.value.oauth_client_id.trim() !== "" &&
        form.value.oauth_client_secret.trim() !== "")),
);

function explain(cause: unknown): string {
  if (cause instanceof ApiError) return cause.message;
  return cause instanceof Error ? cause.message : String(cause);
}

function taskType(status: string): "success" | "warning" | "danger" | "info" {
  if (status === "succeeded") return "success";
  if (status === "queued" || status === "running") return "warning";
  if (status === "failed" || status === "timed_out") return "danger";
  return "info";
}

function inspectTask(task: ExternalAgentTask): void {
  taskDetail.value = task;
  taskOpen.value = true;
}

function shortId(id: string): string {
  return id.slice(0, 8);
}

function statusType(status: string): "success" | "warning" | "danger" | "info" {
  if (status === "online") return "success";
  if (status === "unauthorized") return "warning";
  if (status === "failed" || status === "blocked") return "danger";
  return "info";
}

async function load(refresh = false): Promise<void> {
  if (!hasScope.value) {
    agents.value = [];
    return;
  }
  loading.value = true;
  error.value = "";
  try {
    const response = await getExternalAgents(activeTenantId.value, activeProjectId.value);
    agents.value = response.results;
    protocols.value = response.protocols;
    const history = await getExternalAgentTasks(activeTenantId.value, activeProjectId.value);
    tasks.value = history.results;
  } catch (cause) {
    error.value = explain(cause);
  } finally {
    loading.value = false;
  }
}

async function submit(): Promise<void> {
  if (!canCreate.value) return;
  busy.value = "create";
  error.value = "";
  message.value = "";
  try {
    await createExternalAgent(activeTenantId.value, activeProjectId.value, {
      name: form.value.name.trim(),
      base_url: form.value.base_url.trim(),
      protocol: form.value.protocol,
      tool_name: form.value.protocol === "mcp" ? form.value.tool_name.trim() || undefined : undefined,
      source_url: form.value.protocol === "mcp" ? form.value.source_url.trim() : undefined,
      source_commit: form.value.protocol === "mcp" ? form.value.source_commit.trim() : undefined,
      host_confirmed: form.value.protocol === "mcp" ? form.value.host_confirmed : undefined,
      auth_type: form.value.auth_type,
      priority: form.value.priority,
      api_key: form.value.api_key.trim() || undefined,
      oauth_token_url: form.value.oauth_token_url.trim() || undefined,
      oauth_client_id: form.value.oauth_client_id.trim() || undefined,
      oauth_client_secret: form.value.oauth_client_secret.trim() || undefined,
      oauth_scope: form.value.oauth_scope.trim() || undefined,
    });
    message.value = tf("External agent {0} registered.", form.value.name.trim());
    form.value.name = "";
    form.value.base_url = "";
    form.value.tool_name = "";
    form.value.source_url = "";
    form.value.source_commit = "";
    form.value.host_confirmed = false;
    form.value.priority = 0;
    form.value.api_key = "";
    form.value.oauth_token_url = "";
    form.value.oauth_client_id = "";
    form.value.oauth_client_secret = "";
    form.value.oauth_scope = "";
    await load();
  } catch (cause) {
    error.value = explain(cause);
  } finally {
    busy.value = null;
  }
}

function openDelegation(agent: ExternalAgent): void {
  delegateAgent.value = agent;
  delegatePrompt.value = "";
  delegateError.value = "";
  delegation.value = null;
  delegateOpen.value = true;
}

async function runDelegation(): Promise<void> {
  const agent = delegateAgent.value;
  const prompt = delegatePrompt.value.trim();
  if (!agent || !prompt || delegateBusy.value) return;
  delegateBusy.value = true;
  delegateError.value = "";
  delegation.value = null;
  try {
    delegation.value = await runExternalAgentPrompt(
      activeTenantId.value,
      activeProjectId.value,
      agent.id,
      prompt,
    );
    await load();
  } catch (cause) {
    delegateError.value = explain(cause);
  } finally {
    delegateBusy.value = false;
  }
}

async function probe(agent: ExternalAgent): Promise<void> {
  busy.value = `${agent.id}:test`;
  error.value = "";
  message.value = "";
  try {
    const result = await testExternalAgent(activeTenantId.value, activeProjectId.value, agent.id);
    const findings = Array.isArray(result.security?.findings)
      ? result.security.findings.length
      : 0;
    message.value =
      result.status === "blocked"
        ? tf("MCP metadata blocked with {0} findings.", String(findings))
        : result.status === "online"
        ? result.tools?.length
          ? tf("External agent {0} is reachable with {1} MCP tools.", agent.name, String(result.tools.length))
          : tf("External agent {0} is reachable (HTTP {1}).", agent.name, String(result.http_status))
        : tf("External agent {0}: {1} (HTTP {2}).", agent.name, result.code ?? result.status, String(result.http_status));
    await load();
  } catch (cause) {
    error.value = explain(cause);
  } finally {
    busy.value = null;
  }
}

async function remove(agent: ExternalAgent): Promise<void> {
  busy.value = `${agent.id}:delete`;
  error.value = "";
  message.value = "";
  try {
    await deleteExternalAgent(activeTenantId.value, activeProjectId.value, agent.id);
    message.value = tf("External agent {0} removed.", agent.name);
    await load();
  } catch (cause) {
    error.value = explain(cause);
  } finally {
    busy.value = null;
  }
}

onMounted(async () => {
  await loadWorkspace();
  await load();
});

watch([activeTenantId, activeProjectId], () => void load());
</script>

<template>
  <section class="external-ai">
    <header class="page-head">
      <div>
        <p class="eyebrow">{{ t("Execution") }}</p>
        <h1>{{ t("External AI") }}</h1>
        <p class="subtitle">
          {{ t("Register third-party agents as an execution environment. Secrets are sealed and never returned to the browser.") }}
        </p>
      </div>
      <el-button :loading="loading" @click="load(true)">{{ t("Refresh") }}</el-button>
    </header>

    <el-alert v-if="error" :title="error" type="error" show-icon :closable="false" />
    <el-alert v-if="message" :title="message" type="success" show-icon :closable="false" />
    <el-alert
      v-if="!hasScope"
      :title="t('Select a tenant and project before registering an external agent.')"
      type="warning"
      show-icon
      :closable="false"
    />

    <section class="card">
      <div class="card-head">
        <h2>{{ t("Register an agent") }}</h2>
        <span class="hint">
          {{ t("REST, OpenAI-compatible, A2A and MCP Streamable HTTP endpoints are executable today.") }}
        </span>
      </div>
      <div class="form-grid">
        <label>
          <span>{{ t("Name") }}</span>
          <el-input v-model="form.name" maxlength="120" placeholder="remote-fleet-agent" />
        </label>
        <label>
          <span>{{ t("Base URL") }}</span>
          <el-input v-model="form.base_url" placeholder="https://agent.example.com" />
          <small>{{ t("HTTPS only. Loopback, private networks and metadata addresses are rejected.") }}</small>
        </label>
        <label>
          <span>{{ t("Routing priority") }}</span>
          <el-input-number v-model="form.priority" :min="-100" :max="100" />
          <small>{{ t("Higher priority is tried first when no agent is named. The top three verified agents form the failover set.") }}</small>
        </label>
        <label>
          <span>{{ t("Protocol") }}</span>
          <el-select v-model="form.protocol">
            <el-option
              v-for="protocol in protocols.length ? protocols : ['rest', 'openai_compatible']"
              :key="protocol"
              :label="protocol"
              :value="protocol"
            />
          </el-select>
        </label>
        <label v-if="form.protocol === 'mcp'" class="wide">
          <span>{{ t("MCP tool name (optional)") }}</span>
          <el-input v-model="form.tool_name" maxlength="120" :placeholder="'ask_agent'" />
          <small>{{ t("Leave empty when the endpoint exposes exactly one prompt tool. A pinned tool must accept prompt, message, query, input, text or content.") }}</small>
        </label>
        <template v-if="form.protocol === 'mcp'">
          <label class="wide">
            <span>{{ t("MCP source repository URL") }}</span>
            <el-input v-model="form.source_url" placeholder="https://github.com/org/mcp-server" />
            <small>{{ t("The reviewed repository, not the runtime endpoint. Public HTTPS only.") }}</small>
          </label>
          <label class="wide">
            <span>{{ t("MCP source commit (40 hex)") }}</span>
            <el-input v-model="form.source_commit" maxlength="40" :placeholder="'0123456789abcdef0123456789abcdef01234567'" />
            <small>{{ t("Pin the full reviewed commit. Short hashes and tags are rejected.") }}</small>
          </label>
          <label class="wide">
            <el-checkbox v-model="form.host_confirmed">
              {{ t("I reviewed the remote MCP origin and the OAuth domains manually") }}
            </el-checkbox>
            <small>{{ t("Registration is rejected until the remote host and token endpoint are confirmed. The tenant plugin egress policy still applies.") }}</small>
          </label>
        </template>
        <label>
          <span>{{ t("Authentication") }}</span>
          <el-select v-model="form.auth_type">
            <el-option :label="t('None')" value="none" />
            <el-option :label="t('API key')" value="api_key" />
            <el-option :label="t('OAuth 2.0 client credentials')" value="oauth_client_credentials" />
          </el-select>
        </label>
        <label v-if="form.auth_type === 'api_key'" class="wide">
          <span>{{ t("API key") }}</span>
          <el-input v-model="form.api_key" type="password" show-password />
          <small>{{ t("Stored encrypted with the platform key; never echoed back by the API.") }}</small>
        </label>
        <template v-if="form.auth_type === 'oauth_client_credentials'">
          <label class="wide">
            <span>{{ t("OAuth token URL") }}</span>
            <el-input v-model="form.oauth_token_url" placeholder="https://auth.example.com/oauth/token" />
            <small>{{ t("Public HTTPS only. The token endpoint is subject to the same SSRF checks as the agent URL.") }}</small>
          </label>
          <label>
            <span>{{ t("OAuth client ID") }}</span>
            <el-input v-model="form.oauth_client_id" />
          </label>
          <label>
            <span>{{ t("OAuth client secret") }}</span>
            <el-input v-model="form.oauth_client_secret" type="password" show-password />
          </label>
          <label class="wide">
            <span>{{ t("OAuth scope (optional)") }}</span>
            <el-input v-model="form.oauth_scope" placeholder="external-agent.invoke" />
          </label>
        </template>
      </div>
      <div class="actions">
        <el-button type="primary" :disabled="!canCreate" :loading="busy === 'create'" @click="submit">
          {{ t("Register") }}
        </el-button>
      </div>
    </section>

    <section class="card">
      <div class="card-head">
        <h2>{{ t("Registered agents") }}</h2>
      </div>
      <el-table :data="agents" empty-text="—">
        <el-table-column prop="name" :label="t('Name')" min-width="180" />
        <el-table-column prop="priority" :label="t('Routing priority')" width="130" />
        <el-table-column :label="t('Protocol')" width="170">
          <template #default="{ row }">
            <span>{{ row.protocol }}</span>
            <small v-if="row.tool_name" class="error-code">{{ row.tool_name }}</small>
            <small v-if="row.protocol === 'mcp' && row.source_commit" class="error-code">
              pin {{ row.source_commit.slice(0, 8) }}
            </small>
            <small v-if="row.schema_scan?.blocked" class="error-code">{{ t("Metadata blocked") }}</small>
          </template>
        </el-table-column>
        <el-table-column prop="auth_type" :label="t('Authentication')" width="140" />
        <el-table-column :label="t('Status')" width="150">
          <template #default="{ row }">
            <el-tag :type="statusType(row.last_status)">{{ row.last_status }}</el-tag>
            <small v-if="row.last_error" class="error-code">{{ row.last_error }}</small>
          </template>
        </el-table-column>
        <el-table-column prop="last_tested_at" :label="t('Last probe')" min-width="160" />
        <el-table-column width="320">
          <template #default="{ row }">
            <el-button size="small" :loading="busy === `${row.id}:test`" @click="probe(row)">
              {{ t("Test connection") }}
            </el-button>
            <el-button size="small" type="primary" plain @click="openDelegation(row)">
              {{ t("Run prompt") }}
            </el-button>
            <el-button size="small" type="danger" plain :loading="busy === `${row.id}:delete`" @click="remove(row)">
              {{ t("Remove") }}
            </el-button>
          </template>
        </el-table-column>
      </el-table>
    </section>

    <section class="card">
      <div class="card-head">
        <h2>{{ t("Delegated tasks") }}</h2>
        <span class="hint">
          {{ t("Every turn the Chat workspace delegated to an external agent, with its settled or failed state.") }}
        </span>
      </div>
      <div class="task-summary">
        <span><strong>{{ taskSummary.total }}</strong> {{ t("Calls") }}</span>
        <span><strong>{{ taskSummary.settled }}</strong> {{ t("Succeeded") }}</span>
        <span><strong>{{ taskSummary.failed }}</strong> {{ t("Failed") }}</span>
        <span v-if="taskSummary.running"><strong>{{ taskSummary.running }}</strong> {{ t("Running") }}</span>
        <span v-if="taskSummary.median !== null">
          {{ t("Median latency") }} <strong>{{ taskSummary.median }}ms</strong>
        </span>
      </div>
      <el-table :data="tasks" empty-text="—">
        <el-table-column :label="t('Task')" width="110">
          <template #default="{ row }">
            <code class="task-id">{{ shortId(row.id) }}</code>
          </template>
        </el-table-column>
        <el-table-column prop="agent_name" :label="t('Agent')" min-width="140" />
        <el-table-column :label="t('Status')" width="130">
          <template #default="{ row }">
            <el-tag :type="taskType(row.status)">{{ row.status }}</el-tag>
          </template>
        </el-table-column>
        <el-table-column prop="prompt" :label="t('Prompt')" min-width="220" show-overflow-tooltip />
        <el-table-column :label="t('Error')" min-width="180">
          <template #default="{ row }">
            <span class="error-code">{{ row.error || "—" }}</span>
          </template>
        </el-table-column>
        <el-table-column prop="created_at" :label="t('Created')" min-width="170" />
        <el-table-column prop="completed_at" :label="t('Settled')" min-width="170" />
        <el-table-column width="90">
          <template #default="{ row }">
            <el-button size="small" text @click="inspectTask(row)">{{ t("View") }}</el-button>
          </template>
        </el-table-column>
      </el-table>
      <el-drawer v-model="taskOpen" :title="t('Delegated task')" size="480px">
        <div v-if="taskDetail" class="task-detail">
          <dl>
            <dt>{{ t("Task") }}</dt><dd><code>{{ shortId(taskDetail.id) }}</code></dd>
            <dt>{{ t("Agent") }}</dt><dd>{{ taskDetail.agent_name }}</dd>
            <dt>{{ t("Status") }}</dt><dd><el-tag :type="taskType(taskDetail.status)">{{ taskDetail.status }}</el-tag></dd>
            <dt>{{ t("Created") }}</dt><dd>{{ taskDetail.created_at || "—" }}</dd>
            <dt>{{ t("Settled") }}</dt><dd>{{ taskDetail.completed_at || "—" }}</dd>
            <dt>{{ t("Error") }}</dt><dd>{{ taskDetail.error || "—" }}</dd>
          </dl>
          <h3>{{ t("Prompt") }}</h3>
          <pre>{{ taskDetail.prompt || "—" }}</pre>
          <h3>{{ t("Response") }}</h3>
          <pre>{{ taskDetail.response || "—" }}</pre>
        </div>
      </el-drawer>
    </section>
  </section>

    <el-dialog v-model="delegateOpen" :title="t('Run a delegation test')" width="640px">
      <p class="hint">
        {{ t("The prompt goes through the same gateway, SSRF guard, idempotency ledger and failover rules as a chat turn.") }}
      </p>
      <el-input v-model="delegatePrompt" type="textarea" :rows="5" maxlength="100000" :placeholder="t('Ask this agent to do something')" />
      <el-alert v-if="delegateError" :title="delegateError" type="error" show-icon :closable="false" class="delegate-result" />
      <section v-if="delegation" class="delegate-result">
        <div class="task-summary">
          <span><strong>{{ delegation.agent }}</strong></span>
          <span>{{ t("Task") }} <code>{{ delegation.task_id.slice(0, 8) }}</code></span>
          <span v-if="delegation.latency_ms !== undefined">{{ delegation.latency_ms }}ms</span>
          <span v-if="delegation.attempts">{{ tf("Attempts: {0}", String(delegation.attempts)) }}</span>
        </div>
        <pre class="delegate-output">{{ delegation.output }}</pre>
      </section>
      <template #footer>
        <el-button @click="delegateOpen = false">{{ t("Close") }}</el-button>
        <el-button type="primary" :loading="delegateBusy" :disabled="!delegatePrompt.trim()" @click="runDelegation">
          {{ t("Run prompt") }}
        </el-button>
      </template>
    </el-dialog>
</template>

<style scoped>
.external-ai {
  display: flex;
  flex-direction: column;
  gap: 16px;
  padding: 24px;
}
.page-head {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 16px;
}
.eyebrow {
  margin: 0;
  font-size: 12px;
  letter-spacing: 0.08em;
  text-transform: uppercase;
  opacity: 0.6;
}
.subtitle {
  margin: 6px 0 0;
  max-width: 720px;
  opacity: 0.75;
}
.card {
  border: 1px solid var(--el-border-color);
  border-radius: 12px;
  padding: 16px;
  background: var(--el-bg-color);
}
.card-head {
  display: flex;
  align-items: baseline;
  gap: 12px;
  margin-bottom: 12px;
}
.hint,
.error-code {
  font-size: 12px;
  opacity: 0.65;
}
.form-grid {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(240px, 1fr));
  gap: 12px;
}
.form-grid label {
  display: flex;
  flex-direction: column;
  gap: 6px;
}
.form-grid .wide {
  grid-column: 1 / -1;
}
.actions {
  margin-top: 12px;
}
.task-detail dl {
  display: grid;
  grid-template-columns: 90px 1fr;
  gap: 6px 12px;
  margin: 0 0 16px;
  font-size: 13px;
}
.task-detail dt {
  opacity: 0.6;
}
.task-detail dd {
  margin: 0;
  word-break: break-all;
}
.task-detail pre {
  white-space: pre-wrap;
  word-break: break-word;
  font-size: 12px;
  padding: 10px;
  border-radius: 8px;
  background: var(--el-fill-color-light);
}
.task-summary {
  display: flex;
  flex-wrap: wrap;
  gap: 18px;
  margin-bottom: 10px;
  font-size: 12px;
  color: var(--el-text-color-secondary);
}
.task-summary strong {
  color: var(--el-text-color-primary);
  font-weight: 600;
}
.task-id {
  font-size: 11px;
  opacity: 0.75;
}
.delegate-result {
  margin-top: 14px;
}
.delegate-output {
  white-space: pre-wrap;
  word-break: break-word;
  max-height: 320px;
  overflow: auto;
  font-size: 12px;
  padding: 12px;
  border-radius: 8px;
  background: var(--el-fill-color-light);
}
</style>
