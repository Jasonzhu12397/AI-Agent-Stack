<script setup lang="ts">
import { computed, onMounted, ref, watch } from "vue";
import { t } from "../i18n";
import {
  callMcpTool,
  getMcpToolInventory,
  type McpToolCallResult,
  type McpToolDefinition,
  type McpToolInventory,
} from "../services/api";

const props = defineProps<{ tenantId: string; projectId: string }>();

const inventory = ref<McpToolInventory | null>(null);
const selected = ref("");
const argsText = ref("{}");
const loading = ref(false);
const invoking = ref(false);
const error = ref("");
const result = ref<McpToolCallResult | null>(null);

const tool = computed<McpToolDefinition | undefined>(() =>
  inventory.value?.tools.find((item) => item.name === selected.value),
);
const resultText = computed(() => {
  if (!result.value) return "";
  if (result.value.structuredContent !== undefined) {
    return JSON.stringify(result.value.structuredContent, null, 2);
  }
  return result.value.content?.map((item) => item.text ?? "").join("\n") ?? "";
});

async function load(): Promise<void> {
  if (!props.tenantId || !props.projectId) return;
  loading.value = true;
  error.value = "";
  try {
    inventory.value = await getMcpToolInventory(props.tenantId, props.projectId);
    if (!inventory.value.tools.some((item) => item.name === selected.value)) {
      selected.value = inventory.value.tools[0]?.name ?? "";
    }
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : t("Unable to load MCP tools.");
  } finally {
    loading.value = false;
  }
}

async function invoke(): Promise<void> {
  if (!selected.value) return;
  let args: Record<string, unknown>;
  try {
    const parsed: unknown = JSON.parse(argsText.value || "{}");
    if (!parsed || Array.isArray(parsed) || typeof parsed !== "object") {
      throw new Error(t("Arguments must be a JSON object."));
    }
    args = parsed as Record<string, unknown>;
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : String(cause);
    return;
  }
  invoking.value = true;
  error.value = "";
  result.value = null;
  try {
    result.value = await callMcpTool(
      props.tenantId,
      props.projectId,
      selected.value,
      args,
    );
    if (result.value.isError) {
      error.value =
        result.value.content?.map((item) => item.text ?? "").join("\n") ||
        t("The MCP tool reported an error.");
    }
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : String(cause);
  } finally {
    invoking.value = false;
  }
}

onMounted(load);
watch(() => [props.tenantId, props.projectId], load);
</script>

<template>
  <section class="hub-panel mcp-panel">
    <div class="hub-panel-head">
      <div>
        <p class="eyebrow">MCP GOVERNANCE</p>
        <h3>{{ t("MCP server and tools") }}</h3>
        <p class="fleet-hint">
          {{ t("Tools are listed from the project MCP server; invocations run against the same endpoint agents use.") }}
        </p>
      </div>
      <el-button size="small" :loading="loading" @click="load">{{ t("Reload tools") }}</el-button>
    </div>
    <el-alert v-if="error" :title="error" type="error" show-icon :closable="false" />
    <div v-if="inventory" class="mcp-meta">
      <span><strong>{{ inventory.tools.length }}</strong> {{ t("Tools") }}</span>
      <span>{{ inventory.protocol_version }}</span>
      <code>{{ inventory.endpoint }}</code>
    </div>
    <div v-if="inventory" class="mcp-grid">
      <div class="mcp-tools">
        <button
          v-for="item in inventory.tools"
          :key="item.name"
          type="button"
          class="mcp-tool"
          :class="{ selected: item.name === selected }"
          @click="selected = item.name"
        >
          <span class="mcp-tool-name">{{ item.name }}</span>
          <span class="mcp-tool-desc">{{ item.description }}</span>
          <span class="mcp-tool-tags">
            <el-tag v-if="item.annotations?.readOnlyHint" size="small" type="success" effect="plain">
              {{ t("Read only") }}
            </el-tag>
            <el-tag v-if="item.annotations?.destructiveHint" size="small" type="danger" effect="plain">
              {{ t("Destructive") }}
            </el-tag>
          </span>
        </button>
      </div>
      <div class="mcp-call">
        <h4>{{ selected || t("Select a tool") }}</h4>
        <pre v-if="tool?.inputSchema" class="mcp-schema">{{ JSON.stringify(tool.inputSchema) }}</pre>
        <el-input v-model="argsText" type="textarea" :rows="7" :placeholder="t('Arguments must be a JSON object.')" />
        <el-button
          type="primary"
          :disabled="!selected"
          :loading="invoking"
          @click="invoke"
        >{{ t("Invoke tool") }}</el-button>
        <pre v-if="resultText" class="mcp-result">{{ resultText }}</pre>
      </div>
    </div>
    <el-empty v-else-if="!loading" :description="t('No MCP tool inventory available')" :image-size="64" />
  </section>
</template>

<style scoped>
.mcp-meta { display: flex; flex-wrap: wrap; gap: 14px; align-items: center; margin: 10px 0 14px; font-size: 12px; color: var(--text-muted); }
.mcp-meta strong { color: var(--text-strong); }
.mcp-grid { display: grid; grid-template-columns: minmax(240px, 1fr) minmax(320px, 1.4fr); gap: 16px; }
.mcp-tools { display: flex; flex-direction: column; gap: 8px; }
.mcp-tool { text-align: left; padding: 10px 12px; border: 1px solid var(--border); border-radius: 8px; background: var(--surface); cursor: pointer; display: flex; flex-direction: column; gap: 4px; }
.mcp-tool.selected { border-color: var(--accent); background: var(--accent-soft); }
.mcp-tool-name { font-family: monospace; font-size: 12px; color: var(--text-strong); }
.mcp-tool-desc { font-size: 12px; color: var(--text-muted); }
.mcp-tool-tags { display: flex; gap: 6px; }
.mcp-call { display: flex; flex-direction: column; gap: 10px; }
.mcp-schema, .mcp-result { margin: 0; padding: 10px; border-radius: 8px; background: var(--surface-sunken); font-size: 11px; overflow: auto; max-height: 220px; white-space: pre-wrap; }
.mcp-result { max-height: 320px; }
@media (max-width: 900px) { .mcp-grid { grid-template-columns: 1fr; } }
</style>
