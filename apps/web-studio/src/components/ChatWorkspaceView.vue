<script setup lang="ts">
import { computed, nextTick, onMounted, ref, watch } from "vue";
import { useRouter } from "vue-router";
import { t } from "../i18n";
import { renderMarkdown } from "../services/markdown";
import { targetDescription, targetIcon, targetTitle, VISIBLE_EXECUTION_TARGETS } from "../chat/executionTargets";
import {
  chatAttachmentUrl,
  createChatThread,
  deleteChatAttachment,
  getChatAttachments,
  getChatContext,
  installChatPlugin,
  getChatThread,
  getExecutionTargets,
  getExternalAgents,
  getKnowledgeBases,
  getKnowledgeDocuments,
  sendChatMessage,
  updateChatThread,
  uploadChatAttachment,
  type ChatAttachment,
  type ChatCatalogEntry,
  type ChatContext,
  type ChatMessage,
  type ChatThread,
  type ChatToolCall,
  type ExecutionTarget,
  type ExecutionTargetInfo,
  type KnowledgeBase,
  type KnowledgeDocument,
} from "../services/api";
import {
  activeProjectId,
  activeTenantId,
  activeThreadId,
  createWorkspaceProject,
  projectTemplates,
  newChatMode,
  newChatSignal,
  projects,
  refreshThreads,
  selectProject,
  setActiveThread,
  threads,
} from "../state/workspace";

const router = useRouter();

const context = ref<ChatContext | null>(null);
const thread = ref<(ChatThread & { attachments?: ChatAttachment[] }) | null>(null);
const messages = ref<ChatMessage[]>([]);
const attachments = ref<ChatAttachment[]>([]);
const draft = ref("");
const sending = ref(false);
const error = ref("");
const notice = ref("");
const startedAt = ref(0);
const elapsed = ref(0);
const detailOpen = ref(false);
const abortController = ref<AbortController | null>(null);

const selectedSkills = ref<string[]>([]);
const installingPlugin = ref("");
const toolTag = (kind: string) =>
  kind === "plugin" ? "PLUGIN" : kind === "local" ? "LOCAL" : "PLATFORM";

const selectedPlugins = ref<string[]>([]);
async function installCatalogPlugin(entry: ChatCatalogEntry): Promise<void> {
  if (!activeTenantId.value || !activeProjectId.value) return;
  installingPlugin.value = entry.key;
  try {
    const installation = await installChatPlugin(
      activeTenantId.value,
      activeProjectId.value,
      entry.key,
      entry.capabilities,
    );
    await loadContext();
    selectedPlugins.value = toggleIn(selectedPlugins.value, installation.id);
  } catch (caught) {
    error.value = caught instanceof Error ? caught.message : String(caught);
  } finally {
    installingPlugin.value = "";
  }
}
const selectedAttachments = ref<string[]>([]);
const selectedDocuments = ref<string[]>([]);
const selectedModelId = ref("");
const knowledgeDocuments = ref<{ id: string; title: string; base: string }[]>([]);

// Menu visibility, one popover per composer control, the way the reference
// workspace opens each selector in place.
const addOpen = ref(false);
const skillOpen = ref(false);
const pluginOpen = ref(false);
const envOpen = ref(false);
const effortOpen = ref(false);
const projectOpen = ref(false);
const newProjectName = ref("");
const creatingProject = ref(false);
const projectError = ref("");
const projectSearch = ref("");
const visibleProjects = computed(() => {
  const query = projectSearch.value.trim().toLocaleLowerCase();
  if (!query) return projects.value;
  return projects.value.filter((project) =>
    `${project.name} ${project.slug}`.toLocaleLowerCase().includes(query),
  );
});


const goalOpen = ref(false);
const goalDraft = ref("");
const knowledgeOpen = ref(false);
const pendingTarget = ref<ExecutionTarget | null>(null);
const pendingAgentId = ref<string | null>(null);
const externalAgents = ref<{ id: string; name: string; base_url: string; enabled: boolean; last_status: string }[]>([]);
const agentTouched = ref(false);

const fileInput = ref<HTMLInputElement | null>(null);
const transcript = ref<HTMLElement | null>(null);
const composer = ref<HTMLTextAreaElement | null>(null);

const hasWorkspace = computed(() => Boolean(activeTenantId.value && activeProjectId.value));
const title = computed(() => thread.value?.title ?? t("New conversation"));
const target = computed<ExecutionTarget>(() => thread.value?.execution_target ?? "cloud");
const envTargets = ref<ExecutionTargetInfo[]>([]);
// The panel answers from the server, so an offline boundary cannot be shown as
// selectable just because the browser has a cached conversation.
const visibleEnvTargets = computed(() =>
  envTargets.value.filter((item) => VISIBLE_EXECUTION_TARGETS.includes(item.key)),
);
const targetInfo = computed(() => envTargets.value.find((item) => item.key === target.value));
const selectedExternalAgent = computed(() =>
  externalAgents.value.find((item) => item.id === thread.value?.external_agent_id) ?? null,
);
const targetLabel = computed(() => {
  const title = t(targetTitle(target.value));
  if (thread.value?.execution_target === "external_ai" && selectedExternalAgent.value) {
    return `${title} · ${selectedExternalAgent.value.name}`;
  }
  return title;
});

const effort = computed<"auto" | "low">(() => thread.value?.effort ?? "auto");
const planFirst = computed(() => thread.value?.plan_first ?? false);
const goal = computed(() => thread.value?.goal ?? "");
const models = computed(() => (context.value?.models ?? []).filter((item) => item.ready !== false));
const activeModel = computed(
  () => models.value.find((item) => item.id === selectedModelId.value) ?? models.value[0] ?? null,
);
// A conversation belongs to exactly one project. Label the composer and the
// details drawer with that project, never with a global selection that could
// point at another project (or at a cluster inside one).
const conversationProjectId = computed(
  () => thread.value?.project_id || activeProjectId.value,
);
const projectName = computed(
  () => projects.value.find((item) => item.id === conversationProjectId.value)?.name ?? "",
);
const canSend = computed(
  () => draft.value.trim().length > 0 && !sending.value && targetInfo.value?.available !== false,
);
const usageTotals = computed(() => {
  let input = 0;
  let output = 0;
  for (const message of messages.value) {
    const usage = message.usage ?? {};
    input += Number(usage.input_tokens ?? 0);
    output += Number(usage.output_tokens ?? 0);
  }
  return { input, output };
});

function isExternalTurn(message: ChatMessage): boolean {
  return message.role === "assistant" && message.usage?.execution_target === "external_ai";
}

function usageText(message: ChatMessage, key: string): string {
  const value = message.usage?.[key];
  return value === null || value === undefined ? "" : String(value);
}

function delegationType(message: ChatMessage): "success" | "warning" | "danger" | "info" {
  const status = usageText(message, "external_status") || (message.error_code ? "failed" : "succeeded");
  if (status === "succeeded") return "success";
  if (status === "queued" || status === "running") return "warning";
  if (status === "failed" || status === "timed_out") return "danger";
  return "info";
}

function shortTask(id: string): string {
  return id ? id.slice(0, 8) : "";
}

function bubbleText(message: ChatMessage): string {
  if (message.error_code) return message.content || message.error_code;
  return message.content;
}

function rendered(message: ChatMessage): string {
  if (message.role === "user" || message.error_code) return bubbleText(message);
  return renderMarkdown(bubbleText(message));
}

function scrollToLatest(): void {
  const el = transcript.value;
  if (el) el.scrollTop = el.scrollHeight;
}

async function loadContext(): Promise<void> {
  if (!hasWorkspace.value) return;
  try {
    context.value = await getChatContext(activeTenantId.value, activeProjectId.value);
    const previousModel = selectedModelId.value;
    const platformDefault = context.value.default_model_id ?? "";
    selectedModelId.value = models.value.some((item) => item.id === previousModel)
      ? previousModel
      : models.value.some((item) => item.id === platformDefault)
        ? platformDefault
        : models.value[0]?.id ?? "";
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : String(cause);
  }
}

async function loadThread(threadId: string): Promise<void> {
  if (!threadId) {
    thread.value = null;
    messages.value = [];
    attachments.value = [];
    selectedAttachments.value = [];
    return;
  }
  try {
    const loaded = await getChatThread(threadId);
    if (loaded.project_id && loaded.project_id !== activeProjectId.value) {
      // The store cleared the thread when the project changed; a thread that
      // still points elsewhere must not be shown as part of this project.
      thread.value = null;
      messages.value = [];
      attachments.value = [];
      selectedAttachments.value = [];
      return;
    }
    thread.value = loaded;
    messages.value = loaded.messages ?? [];
    attachments.value = loaded.attachments ?? [];
    selectedModelId.value = loaded.model_config_id ?? selectedModelId.value;
    selectedAttachments.value = (loaded.attachments ?? []).map((item) => item.id);
    await nextTick();
    scrollToLatest();
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : String(cause);
  }
}

async function ensureThread(): Promise<string> {
  if (thread.value?.id) return thread.value.id;
  if (!hasWorkspace.value) throw new Error(t("Choose a project first"));
  const created = await createChatThread(activeTenantId.value, activeProjectId.value, {
    model_config_id: selectedModelId.value || null,
    execution_target: pendingTarget.value ?? undefined,
    ...(pendingTarget.value === "external_ai" && pendingAgentId.value
      ? { external_agent_id: pendingAgentId.value }
      : {}),
  });
  setActiveThread(created.id);
  thread.value = created;
  await refreshThreads();
  return created.id;
}

async function patchThread(payload: Partial<ChatThread>): Promise<void> {
  try {
    const threadId = await ensureThread();
    const updated = await updateChatThread(threadId, payload);
    thread.value = { ...(thread.value as ChatThread), ...updated };
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : String(cause);
  }
}

async function loadTargets(): Promise<void> {
  if (!hasWorkspace.value) {
    envTargets.value = [];
    return;
  }
  try {
    const response = await getExecutionTargets(activeTenantId.value, activeProjectId.value);
    envTargets.value = response.results;
  } catch (cause) {
    envTargets.value = [];
    error.value = cause instanceof Error ? cause.message : String(cause);
  }
}

async function loadExternalAgents(): Promise<void> {
  if (!hasWorkspace.value) return;
  try {
    const snapshot = await getExternalAgents(activeTenantId.value, activeProjectId.value);
    externalAgents.value = snapshot.results;
  } catch (cause) {
    externalAgents.value = [];
    error.value = cause instanceof Error ? cause.message : String(cause);
  }
}

function openEnvironments(): void {
  addOpen.value = false;
  envOpen.value = true;
  if (!agentTouched.value) void loadExternalAgents();
}

function setTarget(value: ExecutionTarget): void {
  const info = envTargets.value.find((item) => item.key === value);
  if (info && !info.available) {
    error.value = `${info.label}: ${info.detail}`;
    return;
  }
  if (value === target.value) {
    envOpen.value = false;
    return;
  }
  // The external boundary must name the agent it delegates to, so the card
  // opens the registered agent list instead of creating a thread immediately.
  if (value === "external_ai") {
    agentTouched.value = true;
    void loadExternalAgents();
    return;
  }
  pendingAgentId.value = null;
  envOpen.value = false;
  // Switching boundaries starts a fresh conversation: a thread keeps the
  // target it was created under, so reusing it would run the old executor.
  void startConversationIn(value);
}

function chooseExternalAgent(agent: {
  id: string;
  name: string;
  enabled: boolean;
  last_status: string;
}): void {
  if (!agent.enabled) {
    error.value = `${agent.name}: ${t("This external agent is disabled")}`;
    return;
  }
  // The gateway only delegates to agents whose connectivity test passed, so the
  // picker refuses an unverified row instead of letting the turn fail later.
  if (agent.last_status !== "online") {
    error.value = `${agent.name}: ${t("Run a connection test in External AI before delegating to this agent")}`;
    return;
  }
  pendingAgentId.value = agent.id;
  envOpen.value = false;
  void startConversationIn("external_ai");
}

async function startConversationIn(value: ExecutionTarget): Promise<void> {
  if (thread.value?.id) {
    setActiveThread("");
    thread.value = null;
    messages.value = [];
    attachments.value = [];
    selectedAttachments.value = [];
  }
  pendingTarget.value = value;
  try {
    await newConversation("chat");
  } finally {
    pendingTarget.value = null;
    pendingAgentId.value = null;
  }
}

function setEffort(value: "auto" | "low"): void {
  effortOpen.value = false;
  void patchThread({ effort: value });
}

function togglePlan(): void {
  void patchThread({ plan_first: !planFirst.value });
}

function saveGoal(value: string): void {
  goalOpen.value = false;
  goalDraft.value = "";
  void patchThread({ goal: value.trim() });
}

async function pickProject(projectId: string): Promise<void> {
  projectOpen.value = false;
  await selectProject(projectId);
  await loadContext();
  await loadThread(activeThreadId.value);
}

async function submitProject(): Promise<void> {
  const name = newProjectName.value.trim();
  if (!name || creatingProject.value) return;
  creatingProject.value = true;
  projectError.value = "";
  try {
    await createWorkspaceProject(name);
    newProjectName.value = "";
    projectOpen.value = false;
    await loadContext();
    await loadThread("");
    notice.value = t("Project created");
  } catch (cause) {
    projectError.value = cause instanceof Error ? cause.message : String(cause);
  } finally {
    creatingProject.value = false;
  }
}

async function useProjectTemplate(template: (typeof projectTemplates.value)[number]): Promise<void> {
  if (creatingProject.value) return;
  const existing = projects.value.find((project) => project.template === template.id);
  if (existing) {
    await pickProject(existing.id);
    return;
  }
  creatingProject.value = true;
  projectError.value = "";
  try {
    await createWorkspaceProject(template.name, template.id, template.id);
    projectOpen.value = false;
    await loadContext();
    await loadThread("");
    notice.value = t("Project created");
  } catch (cause) {
    projectError.value = cause instanceof Error ? cause.message : String(cause);
  } finally {
    creatingProject.value = false;
  }
}

function projectDescription(project: { slug: string; name: string; template?: string }): string {
  return projectTemplates.value.find((item) => item.id === project.template)?.description
    ?? t("Project-specific conversations, knowledge, tools, and execution history.");
}

async function newConversation(mode: "chat" | "task" = "chat"): Promise<void> {
  if (!hasWorkspace.value) {
    error.value = t("Choose a project first");
    return;
  }
  try {
    const created = await createChatThread(activeTenantId.value, activeProjectId.value, {
      model_config_id: selectedModelId.value || null,
      execution_target: pendingTarget.value ?? undefined,
      ...(pendingTarget.value === "external_ai" && pendingAgentId.value
        ? { external_agent_id: pendingAgentId.value }
        : {}),
    });
    if (mode === "task") {
      const updated = await updateChatThread(created.id, { plan_first: true });
      thread.value = updated;
    } else {
      thread.value = created;
    }
    messages.value = [];
    attachments.value = [];
    selectedAttachments.value = [];
    setActiveThread(created.id);
    await refreshThreads();
    await nextTick();
    composer.value?.focus();
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : String(cause);
  }
}

async function uploadFiles(files: FileList | null): Promise<void> {
  if (!files || !files.length) return;
  addOpen.value = false;
  try {
    const threadId = await ensureThread();
    for (const file of Array.from(files).slice(0, 5)) {
      const stored = await uploadChatAttachment(threadId, file);
      attachments.value = [...attachments.value, stored];
      selectedAttachments.value = [...selectedAttachments.value, stored.id];
    }
    notice.value = t("Files attached to this conversation");
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : String(cause);
  } finally {
    if (fileInput.value) fileInput.value.value = "";
  }
}

async function removeAttachment(id: string): Promise<void> {
  try {
    await deleteChatAttachment(id);
    attachments.value = attachments.value.filter((item) => item.id !== id);
    selectedAttachments.value = selectedAttachments.value.filter((item) => item !== id);
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : String(cause);
  }
}

async function openKnowledge(): Promise<void> {
  addOpen.value = false;
  knowledgeOpen.value = true;
  if (knowledgeDocuments.value.length) return;
  try {
    const page = await getKnowledgeBases(activeTenantId.value, activeProjectId.value);
    const bases: KnowledgeBase[] = page.results ?? [];
    const docs: { id: string; title: string; base: string }[] = [];
    for (const base of bases) {
      const documents = await getKnowledgeDocuments(base.id);
      for (const doc of documents.results ?? []) {
        docs.push({ id: doc.id, title: doc.title, base: base.name });
      }
    }
    knowledgeDocuments.value = docs;
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : String(cause);
  }
}

function toggleIn(list: string[], value: string): string[] {
  return list.includes(value) ? list.filter((item) => item !== value) : [...list, value];
}

async function send(): Promise<void> {
  if (!canSend.value) return;
  if (!hasWorkspace.value) {
    error.value = t("Choose a project first");
    return;
  }
  const content = draft.value.trim();
  draft.value = "";
  error.value = "";
  notice.value = "";
  sending.value = true;
  startedAt.value = Date.now();
  elapsed.value = 0;
  const ticker = window.setInterval(() => {
    elapsed.value = Math.round((Date.now() - startedAt.value) / 1000);
  }, 1000);
  const controller = new AbortController();
  abortController.value = controller;
  try {
    const threadId = await ensureThread();
    const result = await sendChatMessage(
      threadId,
      {
        content,
        model_config_id: selectedModelId.value || null,
        context: {
          skills: selectedSkills.value,
          plugins: selectedPlugins.value,
          attachments: selectedAttachments.value,
          knowledge_documents: selectedDocuments.value,
        },
      },
      { signal: controller.signal },
    );
    messages.value = [...messages.value, result.user, result.assistant];
    await nextTick();
    scrollToLatest();
    await loadThread(threadId);
    await refreshThreads();
  } catch (cause) {
    if (controller.signal.aborted) {
      notice.value = t("Generation stopped from this console");
      if (thread.value?.id) await loadThread(thread.value.id);
    } else {
      error.value = cause instanceof Error ? cause.message : String(cause);
    }
  } finally {
    window.clearInterval(ticker);
    sending.value = false;
    abortController.value = null;
  }
}

function stop(): void {
  abortController.value?.abort();
}

function footerStatus(message: ChatMessage): string {
  const usage = message.usage ?? {};
  const parts: string[] = [t("Control Agent")];
  const usageTarget = (usage.execution_target as ExecutionTarget) ?? target.value;
  parts.push(
    envTargets.value.find((item) => item.key === usageTarget)?.label ?? t("Cloud computer"),
  );
  if (usage.effort) parts.push(usage.effort === "low" ? t("Reasoning low") : t("Reasoning auto"));
  if (usage.model) parts.push(String(usage.model));
  if (usage.fallback_from) parts.push(`${t("Fallback from")} ${String(usage.fallback_from)}`);
  if (usage.latency_ms) parts.push(`${Math.round(Number(usage.latency_ms) / 100) / 10}s`);
  return parts.join(" · ");
}

function onKeydown(event: KeyboardEvent): void {
  if (event.key === "Enter" && !event.shiftKey && !event.isComposing) {
    event.preventDefault();
    void send();
  }
}

function relativeTime(value: string | null): string {
  if (!value) return t("never");
  const delta = Date.now() - new Date(value).getTime();
  const minutes = Math.round(delta / 60000);
  if (minutes < 1) return t("just now");
  if (minutes < 60) return `${minutes} ${t("min")}`;
  const hours = Math.round(minutes / 60);
  if (hours < 24) return `${hours} ${t("h")}`;
  return `${Math.round(hours / 24)} ${t("days")}`;
}

watch(activeThreadId, (value) => void loadThread(value));
watch([activeTenantId, activeProjectId], () => {
  void loadTargets();
  void loadContext();
  void loadThread(activeThreadId.value);
});
watch(newChatSignal, () => void newConversation(newChatMode.value));

onMounted(async () => {
  await loadTargets();
  await loadContext();
  if (activeThreadId.value) await loadThread(activeThreadId.value);
});
</script>

<template>
  <div class="chat-workspace">
    <header class="chat-top">
      <div class="chat-title">
        <span class="chat-title-text">{{ title }}</span>
        <el-tag size="small" effect="plain" :type="target === 'local' ? 'info' : 'success'">
          {{ targetIcon(target) }} {{ targetLabel }}
        </el-tag>
        <el-tag v-if="planFirst" size="small" effect="plain" type="warning">{{ t("Plan first") }}</el-tag>
        <el-tag v-if="goal" size="small" effect="plain">{{ t("Goal set") }}</el-tag>
      </div>
      <div class="chat-top-actions">
        <span v-if="activeModel" class="chat-model">{{ activeModel.display_name }}</span>
        <el-button size="small" text @click="detailOpen = true">{{ t("Task details") }}</el-button>
        <el-button size="small" plain @click="newConversation('chat')">＋ {{ t("New conversation") }}</el-button>
      </div>
    </header>

    <el-alert v-if="error" :title="error" type="error" show-icon :closable="true" @close="error = ''" />
    <el-alert v-if="notice" :title="notice" type="success" :closable="true" @close="notice = ''" />

    <section ref="transcript" class="chat-transcript">
      <div v-if="!messages.length" class="chat-empty">
        <p class="eyebrow">CONTROL AGENT</p>
        <h2>{{ t("What should this workspace do?") }}</h2>
        <p class="chat-empty-hint">
          {{ t("Cloud Control plans the work, EPH bootstraps the cluster, Target takes over, and every image comes from the registry.") }}
        </p>
        <div class="chat-suggestions">
          <button
            v-for="item in [
              t('Inspect the pending enrollments'),
              t('Plan a bare-metal cluster'),
              t('Check which images are ready'),
              t('Summarise the last scheduled run'),
            ]"
            :key="item"
            type="button"
            @click="draft = item"
          >
            {{ item }}
          </button>
        </div>
      </div>

      <article
        v-for="message in messages"
        :key="message.id"
        class="chat-message"
        :class="message.role"
      >
        <div class="chat-avatar" :class="message.role">
          {{ message.role === "user" ? (message.author ?? "U").slice(0, 1).toUpperCase() : "A" }}
        </div>
        <div class="chat-body">
          <div v-if="message.role === 'assistant'" class="chat-body-head">
            <strong>{{ t("Control Agent") }}</strong>
            <span>{{ relativeTime(message.created_at) }}</span>
          </div>
          <div
            v-if="message.role === 'assistant' && !message.error_code"
            class="chat-markdown"
            v-html="rendered(message)"
          />
          <div v-else class="chat-plain" :class="{ failure: message.error_code }">{{ rendered(message) }}</div>

          <div v-if="message.role === 'user' && message.context?.attachments?.length" class="chat-attachments">
            <el-tag v-for="name in message.context.attachments" :key="name" size="small" effect="plain">
              📎 {{ name }}
            </el-tag>
          </div>
          <ul v-if="message.role === 'assistant' && message.tool_calls?.length" class="chat-tools">
            <li v-for="(call, index) in message.tool_calls" :key="index" :class="{ failed: !call.ok }">
              <span class="chat-tool-tag">{{ toolTag(call.kind) }}</span>
              <strong>{{ call.identifier }}</strong>
              <span v-if="call.code" class="chat-tool-code">{{ call.code }}</span>
              <span class="chat-tool-meta">{{ call.duration_ms }}ms</span>
            </li>
          </ul>
          <p
            v-if="message.role === 'assistant' && message.usage?.tools_note"
            class="chat-tool-note"
          >
            ⚠ {{ t("This model does not support tool calls; the scope above was passed as context only.") }}
          </p>
          <div v-if="isExternalTurn(message)" class="chat-delegation">
            <span class="chat-delegation-head">⇄ {{ t("External delegation") }}</span>
            <span v-if="usageText(message, 'external_agent')" class="chat-delegation-agent">
              {{ usageText(message, "external_agent") }}
            </span>
            <el-tag size="small" :type="delegationType(message)" effect="plain">
              {{ usageText(message, "external_status") || (message.error_code ? "failed" : "succeeded") }}
            </el-tag>
            <code v-if="usageText(message, 'external_task_id')" class="chat-delegation-id">
              {{ shortTask(usageText(message, "external_task_id")) }}
            </code>
            <span v-if="usageText(message, 'latency_ms')" class="chat-delegation-meta">
              {{ usageText(message, "latency_ms") }}ms
            </span>
            <span v-if="message.error_code" class="chat-delegation-error">{{ message.error_code }}</span>
          </div>
          <div
            v-if="message.role === 'assistant' && (message.context?.skills?.length || message.context?.plugins?.length)"
            class="chat-scope"
          >
            <el-tag v-for="skill in message.context.skills ?? []" :key="skill" size="small" type="success" effect="plain">
              {{ skill }}
            </el-tag>
          </div>
          <p v-if="message.role === 'assistant' && !message.error_code" class="chat-status">
            {{ footerStatus(message) }}
          </p>
        </div>
      </article>

      <article v-if="sending" class="chat-message assistant">
        <div class="chat-avatar assistant">A</div>
        <div class="chat-body">
          <div class="chat-body-head">
            <strong>{{ t("Control Agent") }}</strong>
            <span>{{ targetIcon(target) }} {{ targetLabel }}</span>
          </div>
          <div class="chat-running">
            <span class="chat-dots"><i /><i /><i /></span>
            {{ t("Working") }} · {{ effort === "low" ? t("Reasoning low") : t("Reasoning auto") }} · {{ elapsed }}s
          </div>
        </div>
      </article>
    </section>

    <div class="chat-composer">
      <div v-if="attachments.length || goal || planFirst || selectedDocuments.length" class="chat-pending">
        <el-tag
          v-for="item in attachments"
          :key="item.id"
          size="small"
          effect="plain"
          :type="selectedAttachments.includes(item.id) ? 'success' : 'info'"
          closable
          @close="removeAttachment(item.id)"
          @click="selectedAttachments = toggleIn(selectedAttachments, item.id)"
        >
          📎 {{ item.filename }}
        </el-tag>
        <el-tag
          v-for="id in selectedDocuments"
          :key="id"
          size="small"
          type="warning"
          effect="plain"
          closable
          @close="selectedDocuments = selectedDocuments.filter((entry) => entry !== id)"
        >
          📚 {{ knowledgeDocuments.find((doc) => doc.id === id)?.title ?? id }}
        </el-tag>
        <el-tag v-if="goal" size="small" effect="plain" closable @close="patchThread({ goal: '' })">
          ◎ {{ goal }}
        </el-tag>
        <el-tag v-if="planFirst" size="small" type="warning" effect="plain" closable @close="togglePlan()">
          ☰ {{ t("Plan first") }}
        </el-tag>
      </div>

      <div class="chat-input-shell">
        <textarea
          ref="composer"
          v-model="draft"
          class="chat-input"
          rows="1"
          :placeholder="t('Describe the task, or attach a file and ask about it')"
          @keydown="onKeydown"
        />
        <div class="chat-controls">
          <el-popover v-model:visible="addOpen" placement="top-start" :width="240" trigger="click">
            <template #reference>
              <button class="chat-chip" type="button">＋</button>
            </template>
            <div class="chat-menu">
              <button type="button" @click="fileInput?.click()">{{ t("Upload a file or an image") }}</button>
              <button type="button" @click="openKnowledge">{{ t("Pick a knowledge file") }}</button>
              <button type="button" :class="{ on: skillOpen }" @click="addOpen = false; skillOpen = true">
                {{ t("Skills") }}
              </button>
              <button type="button" @click="addOpen = false; pluginOpen = true">{{ t("Plugins") }}</button>
              <button type="button" @click="addOpen = false; goalOpen = true">{{ t("Goal") }}</button>
              <button type="button" @click="togglePlan()">
                {{ planFirst ? t("Plan mode on") : t("Plan mode") }}
              </button>
              <button type="button" @click="detailOpen = true">{{ t("Creative material") }}</button>
              <button type="button" @click="openEnvironments()">
                {{ t("Execution environment") }}
              </button>
            </div>
          </el-popover>
          <input
            ref="fileInput"
            type="file"
            multiple
            class="chat-file"
            @change="uploadFiles(($event.target as HTMLInputElement).files)"
          />

          <el-popover v-model:visible="envOpen" placement="top-start" :width="380" trigger="click">
            <template #reference>
              <button class="chat-chip" type="button">
                {{ targetIcon(target) }} {{ targetLabel }}
              </button>
            </template>
            <div class="chat-env-panel">
              <div class="chat-env-panel-head">
                <div>
                  <strong>{{ t("Execution environment") }}</strong>
                  <p>{{ t("Each environment has its own executor and tool surface. Switching starts a new conversation.") }}</p>
                </div>
                <span class="chat-env-count">{{ visibleEnvTargets.length }}</span>
              </div>
              <div v-if="visibleEnvTargets.length" class="chat-env-grid" role="radiogroup">
                <button
                  v-for="item in visibleEnvTargets"
                  :key="item.key"
                  type="button"
                  role="radio"
                  class="chat-env-card"
                  :class="{ selected: target === item.key, unavailable: !item.available }"
                  :aria-checked="target === item.key"
                  :aria-disabled="!item.available"
                  :disabled="!item.available"
                  @click="setTarget(item.key)"
                >
                  <span class="chat-env-card-top">
                    <span class="chat-env-card-icon">{{ targetIcon(item.key) }}</span>
                    <strong>{{ t(targetTitle(item.key)) }}</strong>
                    <span
                      class="chat-env-dot"
                      :class="{ live: item.available, down: !item.available }"
                      :title="item.available ? t('Connected') : t('Not connected')"
                    />
                  </span>
                  <small class="chat-env-card-copy">{{ t(targetDescription(item.key)) }}</small>
                  <small v-if="!item.available" class="chat-env-card-error">{{ item.detail || item.reason }}</small>
                  <span class="chat-env-card-foot">
                    <span v-if="!item.available" class="down">{{ t("Unavailable") }}</span>
                    <span v-else-if="target === item.key" class="selected">{{ t("Selected") }}</span>
                    <span v-else class="live">{{ t("Connected") }}</span>
                  </span>
                </button>
              </div>
              <p v-else class="chat-env-title">{{ t("Loading environments") }}</p>

              <div v-if="target === 'external_ai'" class="chat-env-agents">
                <p class="chat-env-subtitle">{{ t("Registered external agents") }}</p>
                <button
                  v-for="agent in externalAgents"
                  :key="agent.id"
                  type="button"
                  class="chat-agent-card"
                  :class="{ selected: agent.id === selectedExternalAgent?.id, off: !agent.enabled }"
                  :disabled="!agent.enabled || agent.last_status !== 'online'"
                  @click="chooseExternalAgent(agent)"
                >
                  <span class="chat-agent-copy">
                    <strong>{{ agent.name }}</strong>
                    <small>{{ agent.base_url }}</small>
                  </span>
                  <span class="chat-agent-state">
                    {{ agent.enabled ? (agent.last_status || t("Untested")) : t("Disabled") }}
                  </span>
                </button>
                <p v-if="!externalAgents.length" class="chat-env-note">
                  {{ t("No external agent is registered in this project yet. Add one in External AI first.") }}
                </p>
              </div>
              <p class="chat-env-note">
                {{ t("EPH only runs bootstrap work, Target only runs cluster takeover and operations, and External AI delegates to the agent you pick.") }}
              </p>
            </div>
          </el-popover>

          <el-popover v-model:visible="projectOpen" placement="top-start" :width="340" trigger="click">
            <template #reference>
              <button class="chat-chip" type="button">
                ▤ {{ projectName || t("Project") }}
              </button>
            </template>
            <div class="chat-project-picker">
              <div class="chat-project-picker-heading">
                <div>
                  <strong>{{ t("Project context") }}</strong>
                  <p>{{ t("Choose the project whose data, knowledge, and permissions apply to this conversation.") }}</p>
                </div>
                <span>{{ projects.length }}</span>
              </div>
              <input
                v-model="projectSearch"
                class="chat-menu-input chat-project-search"
                type="search"
                :placeholder="t('Search projects')"
                aria-label="Search projects"
              />
              <div v-if="visibleProjects.length" class="chat-project-list">
                <button
                  v-for="project in visibleProjects"
                  :key="project.id"
                  type="button"
                  class="chat-project-option"
                  :class="{ on: project.id === conversationProjectId }"
                  @click="pickProject(project.id)"
                >
                  <span class="chat-project-option-icon">▤</span>
                  <span class="chat-project-option-copy">
                    <strong>{{ project.name }}</strong>
                    <small>{{ projectDescription(project) }}</small>
                  </span>
                  <span v-if="project.id === conversationProjectId" class="chat-project-check">✓</span>
                </button>
              </div>
              <p v-else-if="projects.length" class="chat-menu-empty">{{ t("No projects match your search.") }}</p>
              <p v-else class="chat-menu-empty">{{ t("No projects are available in this workspace yet.") }}</p>
              <p class="chat-menu-label">{{ t("Project templates") }}</p>
              <div class="chat-project-templates">
                <button
                  v-for="template in projectTemplates"
                  :key="template.id"
                  type="button"
                  class="chat-project-template"
                  :disabled="creatingProject"
                  @click="useProjectTemplate(template)"
                >
                  <strong>{{ template.name }}</strong>
                  <small>{{ template.description }}</small>
                  <span>{{ projects.some((project) => project.template === template.id) ? t("Select project") : t("Create and select") }} →</span>
                </button>
              </div>
              <div class="chat-project-create">
                <p class="chat-menu-label">{{ t("Create a custom project") }}</p>
                <div class="chat-project-create-row">
                  <input v-model="newProjectName" class="chat-menu-input" type="text" :placeholder="t('Project name')" maxlength="120" @keydown.enter.prevent="submitProject" />
                  <button type="button" :disabled="!newProjectName.trim() || creatingProject" @click="submitProject">
                    {{ creatingProject ? t("Creating") : t("Create") }}
                  </button>
                </div>
                <p v-if="projectError" class="chat-menu-empty">{{ projectError }}</p>
              </div>
            </div>
          </el-popover>

          <el-popover v-model:visible="skillOpen" placement="top-start" :width="280" trigger="click">
            <template #reference>
              <button class="chat-chip" type="button">
                ✦ {{ t("Skills") }}<span v-if="selectedSkills.length"> · {{ selectedSkills.length }}</span>
              </button>
            </template>
            <div class="chat-menu chat-menu-scroll">
              <p class="chat-menu-label">{{ t("Skill menu") }}</p>
              <button
                v-for="skill in context?.skills ?? []"
                :key="skill.id"
                type="button"
                :class="{ on: selectedSkills.includes(skill.id) }"
                @click="selectedSkills = toggleIn(selectedSkills, skill.id)"
              >
                {{ skill.name }}
              </button>
              <p v-if="!(context?.skills ?? []).length" class="chat-menu-empty">{{ t("No skill granted in this project") }}</p>
              <p class="chat-menu-label">{{ t("Manage") }}</p>
              <button type="button" @click="skillOpen = false; router.push('/integrations')">{{ t("Skill management") }}</button>
              <button type="button" @click="detailOpen = true">{{ t("Usage") }} · {{ usageTotals.input + usageTotals.output }} {{ t("tokens") }}</button>
              <button type="button" @click="goalDraft = goal; goalOpen = true; skillOpen = false">{{ t("Goal") }}</button>
              <button type="button" @click="togglePlan()">{{ planFirst ? t("Plan mode on") : t("Plan mode") }}</button>
              <button type="button" @click="skillOpen = false; router.push('/workflows')">{{ t("Open the canvas") }}</button>
              <a class="chat-menu-link" href="https://github.com/Jasonzhu12397/AI-Agent-Stack/issues" target="_blank" rel="noreferrer">
                {{ t("Feedback") }}
              </a>
            </div>
          </el-popover>

          <el-popover v-model:visible="pluginOpen" placement="top-start" :width="280" trigger="click">
            <template #reference>
              <button class="chat-chip" type="button">
                ⧉ {{ t("Plugins") }}<span v-if="selectedPlugins.length"> · {{ selectedPlugins.length }}</span>
              </button>
            </template>
            <div class="chat-menu chat-menu-scroll">
              <p class="chat-menu-label">{{ t("Plugin menu") }}</p>
              <button
                v-for="plugin in context?.plugins ?? []"
                :key="plugin.id"
                type="button"
                :class="{ on: selectedPlugins.includes(plugin.id), warn: plugin.auth_required && !plugin.credential_configured }"
                @click="selectedPlugins = toggleIn(selectedPlugins, plugin.id)"
              >
                {{ plugin.name }}
                <span v-if="plugin.auth_required && !plugin.credential_configured"> · {{ t("authorize") }}</span>
              </button>
              <p v-if="!(context?.plugins ?? []).length" class="chat-menu-empty">{{ t("No plugin installed in this project") }}</p>
              <template v-if="(context?.catalog ?? []).length">
                <p class="chat-menu-label">{{ t("Available connectors") }}</p>
                <template v-for="entry in context?.catalog ?? []" :key="entry.key">
                  <button
                    v-if="entry.enabled"
                    type="button"
                    :disabled="installingPlugin === entry.key"
                    @click="installCatalogPlugin(entry)"
                  >
                    {{ entry.name }} · {{ t("install") }}
                  </button>
                  <p v-else class="chat-menu-hint">
                    <strong>{{ entry.name }}</strong> · {{ entry.description }}
                  </p>
                </template>
              </template>
              <button type="button" @click="pluginOpen = false; router.push('/integrations')">{{ t("Add a plugin") }}</button>
              <button type="button" @click="pluginOpen = false; router.push('/integrations')">{{ t("Manage plugins") }}</button>
            </div>
          </el-popover>

          <el-popover v-model:visible="effortOpen" placement="top-start" :width="240" trigger="click">
            <template #reference>
              <button class="chat-chip" type="button">
                ⚡ {{ effort === "low" ? t("Low") : t("Auto") }}
              </button>
            </template>
            <div class="chat-menu">
              <button type="button" :class="{ on: effort === 'auto' }" @click="setEffort('auto')">
                {{ t("Auto") }} — {{ t("the model decides the depth") }}
              </button>
              <button type="button" :class="{ on: effort === 'low' }" @click="setEffort('low')">
                {{ t("Low") }} — {{ t("short answer, smaller token cap") }}
              </button>
              <p class="chat-menu-label">{{ t("Model") }}</p>
              <button
                v-for="model in models"
                :key="model.id"
                type="button"
                :class="{ on: model.id === selectedModelId }"
                @click="selectedModelId = model.id; effortOpen = false"
              >
                {{ model.display_name }} · {{ model.provider_name }}
                <span v-if="model.auth_mode === 'platform_pool'" class="model-default-tag">
                  {{ t("Platform default") }}
                </span>
              </button>
            </div>
          </el-popover>

          <span class="chat-controls-spacer" />
          <button v-if="sending" class="chat-send stop" type="button" @click="stop">
            ■ {{ t("Stop") }}
          </button>
          <button v-else class="chat-send" type="button" :disabled="!canSend" @click="send">
            ↑ {{ t("Send") }}
          </button>
        </div>
      </div>
      <p class="chat-hint">{{ t("Enter sends, Shift + Enter starts a new line") }}</p>
    </div>

    <el-drawer v-model="detailOpen" :title="t('Task details')" size="420px">
      <div class="chat-detail">
        <section>
          <h4>{{ t("Scope") }}</h4>
          <p>{{ t("Project") }}: {{ projectName || t("none") }}</p>
          <p>{{ t("Environment") }}: {{ targetLabel }}</p>
          <p v-if="targetInfo">{{ targetInfo.detail }}</p>
          <p>{{ t("Reasoning") }}: {{ effort }}</p>
          <p>{{ t("Plan first") }}: {{ planFirst ? t("on") : t("off") }}</p>
          <p>{{ t("Goal") }}: {{ goal || t("not set") }}</p>
        </section>
        <section>
          <h4>{{ t("Files in this conversation") }}</h4>
          <p v-if="!attachments.length" class="chat-detail-empty">{{ t("No file attached") }}</p>
          <div v-for="item in attachments" :key="item.id" class="chat-detail-file">
            <a :href="chatAttachmentUrl(item.id)" target="_blank" rel="noreferrer">{{ item.filename }}</a>
            <span>{{ Math.round(item.size_bytes / 1024) }} KB</span>
          </div>
        </section>
        <section>
          <h4>{{ t("Usage") }}</h4>
          <p>{{ t("Input tokens") }}: {{ usageTotals.input }}</p>
          <p>{{ t("Output tokens") }}: {{ usageTotals.output }}</p>
          <p>{{ t("Turns") }}: {{ messages.length }}</p>
        </section>
        <section>
          <h4>{{ t("Skills and plugins in scope") }}</h4>
          <p>{{ selectedSkills.join(", ") || t("none") }}</p>
          <p>{{ (context?.plugins ?? []).filter((plugin) => selectedPlugins.includes(plugin.id)).map((plugin) => plugin.name).join(", ") || t("none") }}</p>
        </section>
      </div>
    </el-drawer>

    <el-dialog v-model="knowledgeOpen" :title="t('Pick a knowledge file')" width="520px">
      <p v-if="!knowledgeDocuments.length" class="chat-detail-empty">{{ t("No document in this project") }}</p>
      <div class="chat-menu chat-menu-scroll">
        <button
          v-for="doc in knowledgeDocuments"
          :key="doc.id"
          type="button"
          :class="{ on: selectedDocuments.includes(doc.id) }"
          @click="selectedDocuments = toggleIn(selectedDocuments, doc.id)"
        >
          {{ doc.title }} <span class="chat-menu-muted">· {{ doc.base }}</span>
        </button>
      </div>
      <template #footer>
        <el-button @click="knowledgeOpen = false">{{ t("Done") }}</el-button>
      </template>
    </el-dialog>

    <el-dialog v-model="goalOpen" :title="t('Goal of this task')" width="560px">
      <el-input
        v-model="goalDraft"
        type="textarea"
        :rows="3"
        :placeholder="t('What should be true when this work is done?')"
      />
      <template #footer>
        <el-button @click="goalOpen = false">{{ t("Cancel") }}</el-button>
        <el-button type="primary" @click="saveGoal(goalDraft)">{{ t("Save") }}</el-button>
      </template>
    </el-dialog>
  </div>
</template>

<style scoped>
.chat-workspace { display: flex; flex-direction: column; height: 100%; min-height: 0; }
.chat-top { display: flex; align-items: center; justify-content: space-between; gap: 12px; padding: 10px 18px; border-bottom: 1px solid var(--hairline); background: var(--surface); }
.chat-title { display: flex; align-items: center; gap: 8px; min-width: 0; }
.chat-title-text { font-size: 14px; font-weight: 600; color: var(--text-strong); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; max-width: 46vw; }
.chat-top-actions { display: flex; align-items: center; gap: 8px; flex: 0 0 auto; }
.chat-model { color: var(--text-muted); font-size: 11px; }
.model-default-tag {
  margin-left: 6px;
  padding: 1px 5px;
  border-radius: 4px;
  background: rgba(18, 161, 80, 0.1);
  color: #12a150;
  font-size: 10px;
}
.chat-transcript { flex: 1; min-height: 0; overflow-y: auto; padding: 20px 18px 8px; display: flex; flex-direction: column; gap: 18px; }
.chat-empty { max-width: 620px; margin: auto; text-align: center; display: grid; gap: 10px; align-content: center; }
.chat-empty h2 { margin: 0; font-size: 22px; color: var(--text-strong); }
.chat-empty-hint { margin: 0 auto; max-width: 520px; color: var(--text-muted); font-size: 12px; line-height: 1.6; }
.chat-suggestions { display: flex; flex-wrap: wrap; gap: 8px; justify-content: center; margin-top: 6px; }
.chat-suggestions button { padding: 7px 12px; border: 1px solid var(--hairline-strong); border-radius: 999px; background: var(--surface); color: var(--text-strong); font: inherit; font-size: 11.5px; cursor: pointer; }
.chat-suggestions button:hover { border-color: #0a7f58; color: #0a7f58; }
.chat-message { display: flex; gap: 10px; max-width: 860px; width: 100%; margin: 0 auto; }
.chat-message.user { flex-direction: row-reverse; }
.chat-avatar { display: grid; place-items: center; width: 26px; height: 26px; flex: 0 0 26px; border-radius: 50%; font-size: 11px; font-weight: 600; }
.chat-avatar.assistant { background: var(--accent-wash); color: #0a7f58; }
.chat-avatar.user { background: #1e5c9e; color: #fff; }
.chat-body { min-width: 0; flex: 1; }
.chat-message.user .chat-body { display: flex; flex-direction: column; align-items: flex-end; }
.chat-body-head { display: flex; align-items: baseline; gap: 8px; margin-bottom: 4px; }
.chat-body-head strong { font-size: 12px; color: var(--text-strong); }
.chat-body-head span { color: var(--text-muted); font-size: 10px; }
.chat-plain { padding: 9px 13px; border-radius: 12px; background: var(--bubble); color: var(--text-strong); font-size: 13px; line-height: 1.7; white-space: pre-wrap; }
.chat-message.assistant .chat-plain { background: #f6f9fb; }
.chat-plain.failure { background: #fdeeee; color: #a3231f; }
.chat-markdown { padding: 2px 0; color: var(--text-strong); font-size: 13px; line-height: 1.75; overflow-wrap: anywhere; }
.chat-markdown :deep(pre) { padding: 12px; overflow-x: auto; background: #0f1a23; border-radius: 10px; }
.chat-markdown :deep(pre code) { color: #e6f1f8; font: 11.5px/1.65 "DM Mono", monospace; }
.chat-markdown :deep(code) { padding: 1px 5px; border-radius: 5px; background: #eef3f7; font: 11.5px "DM Mono", monospace; }
.chat-markdown :deep(table) { border-collapse: collapse; margin: 8px 0; font-size: 11.5px; }
.chat-markdown :deep(th), .chat-markdown :deep(td) { padding: 5px 9px; border: 1px solid #dde7ef; }
.chat-attachments, .chat-scope { display: flex; flex-wrap: wrap; gap: 4px; margin-top: 6px; justify-content: flex-end; }
.chat-scope { justify-content: flex-start; }
.chat-status { margin: 6px 0 0; color: var(--text-muted); font-size: 10px; }
.chat-tools { list-style: none; margin: 8px 0 0; padding: 0; display: grid; gap: 3px; }
.chat-tools li { display: flex; align-items: center; gap: 7px; padding: 4px 8px; border: 1px solid #dbe7ef; border-radius: 7px; background: var(--surface-soft); font-size: 10.5px; }
.chat-tools li.failed { border-color: #f3cfcf; background: #fdeeee; }
.chat-tool-tag { padding: 1px 5px; border-radius: 4px; background: var(--accent-wash); color: #0a7f58; font-size: 9px; letter-spacing: 0.05em; }
.chat-tools li.failed .chat-tool-tag { background: #f7dcdc; color: #a3231f; }
.chat-tools strong { color: var(--text-strong); font-weight: 600; }
.chat-tool-code { color: #a3231f; font: 9.5px "DM Mono", monospace; }
.chat-tool-meta { margin-left: auto; color: var(--text-muted); }
.chat-delegation { display: flex; flex-wrap: wrap; align-items: center; gap: 6px; margin-top: 8px; padding: 7px 10px; border: 1px dashed var(--hairline); border-radius: 9px; background: var(--surface-soft); font-size: 10.5px; color: var(--text-muted); }
.chat-delegation-head { color: #0a7f58; font-weight: 600; }
.chat-delegation-agent { color: var(--text-strong); }
.chat-delegation-id { font-size: 10px; opacity: 0.75; }
.chat-delegation-meta { font-size: 10px; }
.chat-delegation-error { color: #b54b3f; font-size: 10px; }
.chat-tool-note { margin: 6px 0 0; color: #a9640a; font-size: 10.5px; }
.chat-running { display: flex; align-items: center; gap: 8px; color: #0a7f58; font-size: 11.5px; }
.chat-dots { display: inline-flex; gap: 3px; }
.chat-dots i { width: 5px; height: 5px; border-radius: 50%; background: #0a7f58; opacity: 0.35; animation: chat-pulse 1.1s infinite; }
.chat-dots i:nth-child(2) { animation-delay: 0.18s; }
.chat-dots i:nth-child(3) { animation-delay: 0.36s; }
@keyframes chat-pulse { 0%, 100% { opacity: 0.3; transform: translateY(0); } 50% { opacity: 1; transform: translateY(-2px); } }
.chat-composer { padding: 0 18px 12px; }
.chat-pending { display: flex; flex-wrap: wrap; gap: 5px; max-width: 860px; margin: 0 auto 7px; }
.chat-input-shell { max-width: 860px; margin: 0 auto; padding: 10px 12px 8px; border: 1px solid var(--hairline-strong); border-radius: 16px; background: var(--surface); box-shadow: 0 8px 28px #0d1a2414; }
.chat-input { width: 100%; min-height: 24px; max-height: 160px; padding: 2px 2px 8px; border: none; outline: none; resize: none; background: transparent; color: var(--text-strong); font: inherit; font-size: 13px; line-height: 1.6; field-sizing: content; }
.chat-file { display: none; }
.chat-controls { display: flex; align-items: center; gap: 6px; flex-wrap: wrap; }
.chat-chip { padding: 5px 9px; border: 1px solid var(--hairline); border-radius: 9px; background: #f8fbfd; color: #33454f; font: inherit; font-size: 11px; cursor: pointer; }
.chat-chip:hover { border-color: #0a7f58; color: #0a7f58; }
.chat-controls-spacer { flex: 1; }
.chat-send { padding: 7px 14px; border: none; border-radius: 10px; background: #0a7f58; color: #fff; font: inherit; font-size: 12px; cursor: pointer; }
.chat-send:disabled { background: #b9cbd4; cursor: not-allowed; }
.chat-send.stop { background: #a3231f; }
.chat-hint { max-width: 860px; margin: 6px auto 0; color: var(--text-muted); font-size: 10px; text-align: center; }
.chat-project-picker { display: grid; gap: 10px; max-height: min(68vh, 560px); overflow-y: auto; }
.chat-project-picker-heading { display: flex; align-items: flex-start; justify-content: space-between; gap: 10px; padding: 2px 2px 8px; border-bottom: 1px solid var(--hairline); }
.chat-project-picker-heading strong { color: var(--text-strong); font-size: 12px; }
.chat-project-picker-heading p { margin: 4px 0 0; color: var(--text-muted); font-size: 10.5px; line-height: 1.5; }
.chat-project-picker-heading > span { min-width: 22px; padding: 3px 6px; border-radius: 999px; background: var(--surface-soft); color: var(--text-muted); font-size: 10px; text-align: center; }
.chat-project-list, .chat-project-templates { display: grid; gap: 6px; }
.chat-project-picker .chat-project-option, .chat-project-picker .chat-project-template { display: grid; width: 100%; min-width: 0; grid-template-columns: auto minmax(0, 1fr) auto; align-items: center; gap: 9px; padding: 9px; border: 1px solid var(--hairline); border-radius: 9px; background: var(--surface); color: var(--text-strong); text-align: left; cursor: pointer; }
.chat-project-picker .chat-project-option:hover, .chat-project-picker .chat-project-template:hover { border-color: #0a7f58; background: var(--surface-soft); }
.chat-project-picker .chat-project-option.on { border-color: #0a7f58; background: var(--accent-wash); }
.chat-project-option-icon { display: grid; place-items: center; width: 28px; height: 28px; border-radius: 7px; background: var(--surface-soft); color: #0a7f58; }
.chat-project-option-copy { display: grid; min-width: 0; gap: 3px; }
.chat-project-option-copy strong, .chat-project-template strong { color: var(--text-strong); font-size: 11px; font-weight: 600; }
.chat-project-option-copy small, .chat-project-template small { color: var(--text-muted); font-size: 9.5px; line-height: 1.45; }
.chat-project-check { color: #0a7f58; font-size: 13px; font-weight: 700; }
.chat-project-picker .chat-project-template { grid-template-columns: minmax(0, 1fr); gap: 4px; }
.chat-project-picker .chat-project-template > span { color: #0a7f58; font-size: 9.5px; font-weight: 600; }
.chat-project-search { margin: 0; }
.chat-project-create { padding-top: 8px; border-top: 1px solid var(--hairline); }
.chat-project-create-row { display: flex; align-items: center; gap: 6px; }
.chat-project-create-row .chat-menu-input { min-width: 0; flex: 1; }
.chat-project-create-row button { padding: 7px 10px; border: 0; border-radius: 7px; background: #0a7f58; color: #fff; font: inherit; font-size: 10.5px; cursor: pointer; }
.chat-project-create-row button:disabled { opacity: .5; cursor: not-allowed; }
.chat-menu { display: grid; gap: 2px; }
.chat-menu-scroll { max-height: 300px; overflow-y: auto; }
.chat-menu-label { margin: 6px 0 2px; color: var(--text-muted); font-size: 10px; text-transform: uppercase; letter-spacing: 0.06em; }
.chat-menu button, .chat-menu-link { padding: 7px 9px; border: none; border-radius: 7px; background: transparent; color: var(--text-strong); font: inherit; font-size: 11.5px; text-align: left; cursor: pointer; }
.chat-menu button:hover, .chat-menu-link:hover { background: #eef5f9; }
.chat-menu button.on { background: var(--accent-wash); color: #0a7f58; font-weight: 600; }
.chat-menu button.warn { color: #a9640a; }
.chat-menu-hint { margin: 4px 0 0; color: var(--text-muted); font-size: 10.5px; line-height: 1.5; }
.chat-menu-empty { margin: 0; padding: 6px 9px; color: var(--text-muted); font-size: 11px; }
.chat-menu-muted { color: var(--text-muted); }
.chat-menu-input { width: 100%; box-sizing: border-box; margin: 2px 0; padding: 7px 9px; border: 1px solid var(--hairline); border-radius: 7px; background: var(--surface); color: var(--text-strong); font: inherit; font-size: 11.5px; }
.chat-menu-input:focus { outline: none; border-color: #0a7f58; }
.chat-menu button:disabled { color: #a9b6c0; cursor: not-allowed; background: transparent; }
.chat-env-menu { width: 100%; display: grid; gap: 6px; }
.chat-env-title { margin: 2px 2px 5px; color: var(--text-muted); font-size: 10px; text-transform: uppercase; letter-spacing: 0.06em; }
.chat-env-menu .chat-env-item { display: grid; grid-template-columns: 20px minmax(0, 1fr) auto; align-items: start; gap: 9px; min-height: 66px; padding: 10px; border: 1px solid var(--hairline); border-radius: 10px; text-align: left; white-space: normal; }
.chat-env-menu .chat-env-item:hover:not(:disabled) { border-color: var(--accent); }
.chat-env-menu .chat-env-item.on { border-color: #0a7fba; background: color-mix(in srgb, var(--accent-wash) 72%, transparent); }
.chat-env-menu .chat-env-item.off { opacity: 0.68; }
.chat-env-icon { padding-top: 1px; font-size: 15px; color: var(--accent); }
.chat-env-copy { display: grid; gap: 4px; min-width: 0; }
.chat-env-copy strong { font-size: 11.5px; font-weight: 650; color: var(--text-strong); line-height: 1.35; }
.chat-env-copy small { font-size: 10px; color: var(--text-muted); line-height: 1.45; white-space: normal; overflow-wrap: anywhere; }
.chat-env-copy .chat-env-error { color: #b7791f; }
.chat-env-state { padding-top: 1px; font-size: 9.5px; color: #0a9b72; white-space: nowrap; }
.chat-env-menu .chat-env-item.off .chat-env-state { color: #c58a22; }
.chat-env-selected { font-size: 14px; font-weight: 700; }
/* Card selector: each boundary shows its own connection dot and the reason
   the server gave when it is unreachable. */
.chat-env-panel { display: grid; gap: 10px; }
.chat-env-panel-head { display: flex; align-items: flex-start; justify-content: space-between; gap: 8px; }
.chat-env-panel-head strong { font-size: 12.5px; color: var(--text-strong); }
.chat-env-panel-head p { margin: 2px 0 0; color: var(--text-muted); font-size: 10.5px; line-height: 1.45; }
.chat-env-count { color: var(--text-muted); font-size: 10px; }
.chat-env-grid { display: grid; grid-template-columns: 1fr 1fr; gap: 7px; }
.chat-env-card { display: grid; gap: 5px; padding: 10px; border: 1px solid var(--hairline); border-radius: 10px; background: var(--surface); text-align: left; font: inherit; cursor: pointer; }
.chat-env-card:hover:not(:disabled) { border-color: var(--accent); }
.chat-env-card.selected { border-color: #0a7fba; background: color-mix(in srgb, var(--accent-wash) 72%, transparent); }
.chat-env-card.unavailable { opacity: 0.68; cursor: not-allowed; }
.chat-env-card-top { display: flex; align-items: center; gap: 6px; }
.chat-env-card-icon { color: var(--accent); font-size: 13px; }
.chat-env-card-top strong { font-size: 11.5px; font-weight: 650; color: var(--text-strong); line-height: 1.35; }
.chat-env-dot { width: 6px; height: 6px; margin-left: auto; flex: 0 0 auto; border-radius: 50%; }
.chat-env-dot.live { background: #0a9b72; }
.chat-env-dot.down { background: #c58a22; }
.chat-env-card-copy { color: var(--text-muted); font-size: 10px; line-height: 1.45; }
.chat-env-card-error { color: #b7791f; font-size: 10px; line-height: 1.45; overflow-wrap: anywhere; }
.chat-env-card-foot { font-size: 9.5px; letter-spacing: 0.05em; text-transform: uppercase; }
.chat-env-card-foot .down { color: #c58a22; }
.chat-env-card-foot .selected { color: var(--accent); font-weight: 700; }
.chat-env-card-foot .live { color: #0a9b72; }
.chat-env-agents { display: grid; gap: 5px; padding-top: 8px; border-top: 1px solid var(--hairline); }
.chat-env-subtitle { margin: 0; color: var(--text-muted); font-size: 10px; text-transform: uppercase; letter-spacing: 0.07em; }
.chat-agent-card { display: flex; align-items: center; justify-content: space-between; gap: 8px; padding: 8px 9px; border: 1px solid var(--hairline); border-radius: 9px; background: var(--surface); font: inherit; text-align: left; cursor: pointer; }
.chat-agent-card:hover:not(:disabled) { border-color: var(--accent); }
.chat-agent-card.selected { border-color: #0a7fba; background: var(--accent-wash); }
.chat-agent-card.off { opacity: 0.55; cursor: not-allowed; }
.chat-agent-copy strong { display: block; font-size: 11.5px; font-weight: 600; color: var(--text-strong); }
.chat-agent-copy small { color: var(--text-muted); font-size: 9.5px; overflow-wrap: anywhere; }
.chat-agent-state { color: var(--text-muted); font-size: 9.5px; white-space: nowrap; }
.chat-env-note { margin: 2px; color: var(--text-muted); font-size: 10px; line-height: 1.5; }
.chat-detail { display: grid; gap: 18px; }
.chat-detail h4 { margin: 0 0 6px; font-size: 12px; color: var(--text-strong); }
.chat-detail p { margin: 2px 0; color: var(--text-regular); font-size: 12px; }
.chat-detail-empty { color: var(--text-muted); font-size: 12px; }
.chat-detail-file { display: flex; justify-content: space-between; gap: 10px; font-size: 12px; padding: 4px 0; border-bottom: 1px dashed #e6edf3; }
.chat-detail-file a { color: #0a7f58; }
.chat-detail-file span { color: var(--text-muted); font-size: 11px; }
@media (max-width: 760px) {
  .chat-top { padding: 8px 12px; flex-wrap: nowrap; }
  .chat-model, .chat-title .el-tag { display: none; }
  .chat-title { flex: 1 1 auto; min-width: 0; }
  .chat-title-text { max-width: none; }
  .chat-top-actions { margin-left: auto; flex: 0 0 auto; }
  /* "New conversation" already lives in the phone rail strip. */
  .chat-top-actions > .el-button:last-child { display: none; }
  .chat-transcript { padding: 14px 12px 6px; }
  .chat-composer { padding: 0 10px 10px; }
  .chat-title-text { max-width: 42vw; }
}
</style>
