<script setup lang="ts">
import { computed, nextTick, ref, watch } from "vue";
import { useRouter } from "vue-router";
import { t } from "../i18n";

interface PaletteEntry {
  id: string;
  label: string;
  hint: string;
  run: () => void;
}

const props = defineProps<{ open: boolean; shortcuts: Record<string, string> }>();
const emit = defineEmits<{ (event: "close"): void; (event: "action", id: string): void }>();

const router = useRouter();
const query = ref("");
const active = ref(0);
const input = ref<HTMLInputElement | null>(null);

function go(path: string): Promise<unknown> {
  emit("close");
  return router.push(path);
}

const entries = computed<PaletteEntry[]>(() => [
  { id: "overview", label: t("Workbench"), hint: "/", run: () => void go("/") },
  { id: "chat", label: t("New conversation"), hint: "chat", run: () => void go("/chat") },
  { id: "agents", label: t("Agent Studio"), hint: "agents", run: () => void go("/agents") },
  { id: "agent.new", label: t("New agent"), hint: "agents", run: () => void emit("action", "agent.new") },
  { id: "workflows", label: t("Workflow canvas"), hint: "workflows", run: () => void go("/workflows") },
  { id: "workflow.run", label: t("Run current workflow"), hint: "workflows", run: () => void emit("action", "workflow.run") },
  { id: "knowledge", label: t("Knowledge"), hint: "knowledge", run: () => void go("/knowledge") },
  { id: "plugins", label: t("Plugins · Skills · Partners"), hint: "management", run: () => void go("/management?tab=plugins") },
  { id: "external-ai", label: t("External AI"), hint: "management", run: () => void go("/management?tab=external-ai") },
  { id: "metal3", label: t("Metal3 fleet"), hint: "management", run: () => void go("/management?tab=metal3") },
  { id: "governance", label: t("Governance"), hint: "management", run: () => void go("/management?tab=governance") },
  { id: "payments", label: t("Payments"), hint: "management", run: () => void go("/management?tab=payments") },
  { id: "backend", label: t("Backend & API"), hint: "management", run: () => void go("/management?tab=backend") },
  { id: "audit", label: t("Audit and activity"), hint: "management", run: () => void go("/management?tab=audit") },
  { id: "organization", label: t("Organization"), hint: "management", run: () => void go("/management?tab=organization") },
  { id: "docs", label: t("Docs and matrix"), hint: "management", run: () => void go("/management?tab=docs") },
  { id: "scheduled", label: t("Scheduled tasks"), hint: "scheduled", run: () => void go("/scheduled") },
  { id: "settings", label: t("Settings"), hint: "settings", run: () => void go("/settings/account") },
]);

const filtered = computed(() => {
  const needle = query.value.trim().toLowerCase();
  if (!needle) return entries.value;
  return entries.value.filter((entry) => `${entry.label} ${entry.hint}`.toLowerCase().includes(needle));
});

watch(
  () => props.open,
  async (open) => {
    if (!open) return;
    query.value = "";
    active.value = 0;
    await nextTick();
    input.value?.focus();
  },
);

function run(entry: PaletteEntry | undefined): void {
  if (!entry) return;
  emit("close");
  entry.run();
}

function onKeydown(event: KeyboardEvent): void {
  if (event.key === "Escape") {
    emit("close");
    return;
  }
  if (event.key === "ArrowDown") {
    event.preventDefault();
    active.value = Math.min(active.value + 1, filtered.value.length - 1);
    return;
  }
  if (event.key === "ArrowUp") {
    event.preventDefault();
    active.value = Math.max(active.value - 1, 0);
    return;
  }
  if (event.key === "Enter") {
    event.preventDefault();
    run(filtered.value[active.value]);
  }
}

const combo = computed(() => props.shortcuts["command.palette"] || "Mod+K");
</script>

<template>
  <Teleport to="body">
    <div v-if="open" class="palette-backdrop" @click.self="emit('close')">
      <div class="palette" role="dialog" aria-modal="true" :aria-label="t('Command palette')">
        <input
          ref="input"
          v-model="query"
          class="palette-input"
          type="text"
          :placeholder="t('Type a command or page')"
          @keydown="onKeydown"
        />
        <ul class="palette-list">
          <li
            v-for="(entry, index) in filtered"
            :key="entry.id"
            class="palette-item"
            :class="{ 'palette-item--active': index === active }"
            @mouseenter="active = index"
            @click="run(entry)"
          >
            <span>{{ entry.label }}</span>
            <span class="palette-hint">{{ entry.hint }}</span>
          </li>
          <li v-if="filtered.length === 0" class="palette-empty">{{ t("No matching command") }}</li>
        </ul>
        <div class="palette-foot">
          <span>{{ t("Esc to close") }}</span>
          <span class="palette-foot-combo">{{ combo }}</span>
        </div>
      </div>
    </div>
  </Teleport>
</template>

<style scoped>
.palette-backdrop {
  position: fixed;
  inset: 0;
  z-index: 2400;
  display: flex;
  justify-content: center;
  padding-top: 12vh;
  background: rgba(8, 13, 24, 0.42);
}
.palette {
  width: min(560px, 92vw);
  align-self: flex-start;
  overflow: hidden;
  border: 1px solid var(--hairline-strong, #d5dfe9);
  border-radius: 14px;
  background: var(--surface, #fff);
  box-shadow: 0 24px 60px rgba(9, 20, 32, 0.28);
}
.palette-input {
  width: 100%;
  padding: 16px 18px;
  border: 0;
  border-bottom: 1px solid var(--hairline, #e2eaf1);
  outline: none;
  background: transparent;
  color: var(--text-strong, #121f28);
  font-size: calc(15px * var(--app-font-scale, 1));
}
.palette-list {
  max-height: 46vh;
  overflow-y: auto;
  margin: 0;
  padding: 6px;
  list-style: none;
}
.palette-item {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  padding: 10px 12px;
  border-radius: 9px;
  color: var(--text-regular, #3d4f5c);
  cursor: pointer;
  font-size: calc(14px * var(--app-font-scale, 1));
}
.palette-item--active {
  background: var(--accent-wash, #e3f2ec);
  color: var(--text-strong, #121f28);
}
.palette-hint {
  color: var(--text-muted, #7b8c99);
  font-size: calc(12px * var(--app-font-scale, 1));
  letter-spacing: 0.04em;
  text-transform: uppercase;
}
.palette-empty, .palette-foot {
  padding: 12px 16px;
  color: var(--text-muted, #7b8c99);
  font-size: calc(12px * var(--app-font-scale, 1));
}
.palette-foot {
  display: flex;
  justify-content: space-between;
  border-top: 1px solid var(--hairline, #e2eaf1);
}
.palette-foot-combo {
  font-family: ui-monospace, SFMono-Regular, monospace;
}
</style>
