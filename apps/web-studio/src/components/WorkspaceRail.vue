<script setup lang="ts">
import { computed, onMounted, ref } from "vue";
import { useRoute, useRouter } from "vue-router";
import { t } from "../i18n";
import {
  activeProjectId,
  activeTenantId,
  activeThreadId,
  loadWorkspace,
  projects,
  refreshThreads,
  selectProject,
  selectTenant,
  setActiveThread,
  tenants,
  threads,
} from "../state/workspace";

const props = defineProps<{ user?: string }>();
const emit = defineEmits<{ (event: "new-chat"): void; (event: "new-task"): void }>();
const route = useRoute();
const router = useRouter();

const projectsOpen = ref(true);
const RAIL_GROUPS_KEY = "agent-stack:rail-collapsed-groups";
const RAIL_MORE_KEY = "agent-stack:rail-expanded-more";
const collapsedGroups = ref<string[]>(
  (() => {
    try {
      const raw = localStorage.getItem(RAIL_GROUPS_KEY);
      const parsed = raw ? JSON.parse(raw) : [];
      return Array.isArray(parsed) ? parsed.filter((item) => typeof item === "string") : [];
    } catch {
      return [];
    }
  })(),
);

const expandedMoreGroups = ref<string[]>(
  (() => {
    try {
      const raw = localStorage.getItem(RAIL_MORE_KEY);
      const parsed = raw ? JSON.parse(raw) : [];
      return Array.isArray(parsed) ? parsed.filter((item) => typeof item === "string") : [];
    } catch {
      return [];
    }
  })(),
);

function moreOpen(group: { key: string; primaryCount: number; items: { to: string }[] }): boolean {
  if (expandedMoreGroups.value.includes(group.key)) return true;
  return group.items.slice(group.primaryCount).some((item) => isActive(item.to));
}

function toggleMore(key: string): void {
  const next = expandedMoreGroups.value.includes(key)
    ? expandedMoreGroups.value.filter((item) => item !== key)
    : [...expandedMoreGroups.value, key];
  expandedMoreGroups.value = next;
  try {
    localStorage.setItem(RAIL_MORE_KEY, JSON.stringify(next));
  } catch {
    // A blocked storage write must not break navigation.
  }
}

function groupOpen(key: string): boolean {
  if (collapsedGroups.value.includes(key)) return false;
  return true;
}

function toggleGroup(key: string): void {
  const next = collapsedGroups.value.includes(key)
    ? collapsedGroups.value.filter((item) => item !== key)
    : [...collapsedGroups.value, key];
  collapsedGroups.value = next;
  try {
    localStorage.setItem(RAIL_GROUPS_KEY, JSON.stringify(next));
  } catch {
    // A blocked storage write must not break navigation.
  }
}

// The group that owns the current route always stays expanded, so a collapsed
// section can never hide the page the user is already reading.
const openGroups = computed(() => {
  const open = new Set(navGroups.value.filter((group) => groupOpen(group.key)).map((group) => group.key));
  for (const group of navGroups.value) {
    if (group.items.some((item) => isActive(item.to))) open.add(group.key);
  }
  return open;
});

// Each group exposes its two primary destinations inline. Secondary surfaces
// expand in place under "More"; they stay in the rail and never live in a
// detached popover. The group that owns the current route expands automatically.
const quickActions = computed(() => [
  { key: "newTask", label: t("New task"), icon: "✎", action: "new-task" as const },
  { key: "newChat", label: t("New conversation"), icon: "＋", action: "new-chat" as const },
]);

const navGroups = computed(() => [
  {
    key: "create",
    label: t("Create"),
    primaryCount: 2,
    items: [
      { to: "/", label: t("Workbench"), icon: "▦" },
      { to: "/chat", label: t("Control Agent"), icon: "✧" },
      { to: "/scheduled", label: t("Scheduled tasks"), icon: "◷" },
    ],
  },
  {
    key: "build",
    label: t("Build"),
    primaryCount: 0,
    items: [
      { to: "/agents", label: t("Agent Studio"), icon: "◈" },
      { to: "/teams", label: t("Agent teams"), icon: "◉" },
      { to: "/workflows", label: t("Workflow canvas"), icon: "⌗" },
      { to: "/models", label: t("Model Manager"), icon: "◎" },
      { to: "/marketplace", label: t("Agent marketplace"), icon: "◍" },
      { to: "/knowledge", label: t("Knowledge"), icon: "▤" },
    ],
  },
  {
    key: "connect",
    label: t("Connect"),
    primaryCount: 1,
    items: [
      { to: "/management?tab=plugins", label: t("Plugins · Skills · Partners"), icon: "⧉" },
    ],
  },
]);

function isActive(path: string): boolean {
  const target = path.split("?")[0];
  if (target === "/") return route.path === "/";
  return route.path === target || route.path.startsWith(`${target}/`);
}

async function chooseThread(threadId: string): Promise<void> {
  setActiveThread(threadId);
  if (route.path !== "/chat") await router.push("/chat");
}

async function switchProject(projectId: string): Promise<void> {
  await selectProject(projectId);
  if (route.path !== "/chat") await router.push("/chat");
}

async function switchTenant(tenantId: string): Promise<void> {
  await selectTenant(tenantId);
  await router.push("/chat");
}

function runQuickAction(action: "new-task" | "new-chat"): void {
  if (action === "new-chat") emit("new-chat");
  else emit("new-task");
}

function relative(time: string): string {
  const delta = Date.now() - new Date(time).getTime();
  const minutes = Math.round(delta / 60000);
  if (minutes < 1) return t("just now");
  if (minutes < 60) return `${minutes}m`;
  const hours = Math.round(minutes / 60);
  if (hours < 24) return `${hours}h`;
  return `${Math.round(hours / 24)}d`;
}

onMounted(() => {
  void loadWorkspace();
});
</script>

<template>
  <aside class="workspace-rail">
    <div class="rail-scroll">
      <nav class="rail-primary">
        <button
          v-for="item in quickActions"
          :key="item.key"
          class="rail-item rail-quick"
          type="button"
          @click="runQuickAction(item.action)"
        >
          <span class="rail-icon" aria-hidden="true">{{ item.icon }}</span>
          <span>{{ item.label }}</span>
        </button>
      </nav>

      <nav class="rail-groups">
        <div v-for="group in navGroups" :key="group.key" class="rail-group">
          <button
            class="rail-group-label"
            type="button"
            :aria-expanded="openGroups.has(group.key)"
            @click="toggleGroup(group.key)"
          >
            <span>{{ group.label }}</span>
            <span class="rail-group-chevron" :class="{ open: openGroups.has(group.key) }">▸</span>
          </button>
          <template v-if="openGroups.has(group.key)">
            <router-link
              v-for="item in group.items.slice(0, group.primaryCount)"
              :key="item.to"
              :to="item.to"
              class="rail-item"
              :class="{ active: isActive(item.to) }"
            >
              <span class="rail-icon" aria-hidden="true">{{ item.icon }}</span>
              <span>{{ item.label }}</span>
            </router-link>
            <router-link
              v-for="item in moreOpen(group) ? group.items.slice(group.primaryCount) : []"
              :key="item.to"
              :to="item.to"
              class="rail-item"
              :class="{ active: isActive(item.to) }"
            >
              <span class="rail-icon" aria-hidden="true">{{ item.icon }}</span>
              <span>{{ item.label }}</span>
            </router-link>
            <button
              v-if="group.items.length > group.primaryCount"
              class="rail-item rail-more"
              type="button"
              :aria-expanded="moreOpen(group)"
              :aria-controls="'rail-more-' + group.key"
              @click="toggleMore(group.key)"
            >
              <span class="rail-icon" aria-hidden="true">{{ moreOpen(group) ? "−" : "＋" }}</span>
              <span>{{ moreOpen(group) ? t("Less") : t("More") }}</span>
            </button>
          </template>
        </div>
      </nav>

      <section class="rail-scope">
        <div class="rail-scope-head">
          <span>{{ t("Projects and recent chats") }}</span>
          <button class="rail-mini" type="button" @click="projectsOpen = !projectsOpen">
            {{ projectsOpen ? t("Hide") : t("Show") }}
          </button>
        </div>
        <el-select
          v-if="tenants.length > 1"
          :model-value="activeTenantId"
          size="small"
          class="rail-select"
          @change="(value: string) => switchTenant(value)"
        >
          <el-option v-for="tenant in tenants" :key="tenant.id" :label="tenant.name" :value="tenant.id" />
        </el-select>
        <el-select
          :model-value="activeProjectId"
          size="small"
          class="rail-select"
          :placeholder="t('Choose a project')"
          @change="(value: string) => switchProject(value)"
        >
          <el-option v-for="project in projects" :key="project.id" :label="project.name" :value="project.id" />
        </el-select>

        <ul v-if="projectsOpen" class="rail-threads">
          <li v-if="!threads.length" class="rail-empty">{{ t("No conversation yet") }}</li>
          <li v-for="thread in threads" :key="thread.id">
            <button
              type="button"
              class="rail-thread"
              :class="{ active: thread.id === activeThreadId }"
              @click="chooseThread(thread.id)"
            >
              <span class="rail-thread-title">{{ thread.title }}</span>
              <span class="rail-thread-meta">
                <span v-if="thread.last_message">{{ relative(thread.last_message.created_at) }}</span>
                <span v-if="thread.execution_target !== 'cloud'" class="rail-env">
                  {{ { external_ai: "◈", eph: "⚙", target: "◎", local: "⌂" }[thread.execution_target] ?? "" }}
                </span>
              </span>
            </button>
          </li>
        </ul>
        <button v-if="threads.length" class="rail-mini" type="button" @click="refreshThreads">
          {{ t("Refresh") }}
        </button>
      </section>
    </div>

    <div class="rail-account">
      <router-link class="rail-user" to="/settings/account">
        <span class="rail-avatar">{{ (props.user || "U").slice(0, 1).toUpperCase() }}</span>
        <span>
          <strong>{{ props.user }}</strong>
          <small>{{ t("Account and settings") }}</small>
        </span>
      </router-link>
    </div>
  </aside>
</template>

<style scoped>
.workspace-rail {
  display: flex;
  flex-direction: column;
  width: 248px;
  flex: 0 0 248px;
  min-height: 0;
  height: 100%;
  border-right: 1px solid #e2eaf1;
  background: var(--surface-soft);
}
.rail-scroll { flex: 1; min-height: 0; overflow-y: auto; padding: 14px 10px 10px; }
.rail-primary { display: grid; gap: 2px; }
.rail-item {
  display: flex;
  align-items: center;
  gap: 9px;
  width: 100%;
  padding: 8px 10px;
  border: none;
  border-radius: 9px;
  background: transparent;
  color: var(--text-strong);
  font: inherit;
  font-size: 12.5px;
  text-align: left;
  cursor: pointer;
}
.rail-item:hover { background: var(--hover-wash); }
.rail-item.active { background: var(--accent-wash); color: #0a7f58; font-weight: 600; }
.rail-icon { width: 16px; color: var(--text-muted); font-size: 12px; text-align: center; }
.rail-item.active .rail-icon { color: #0a7f58; }
.rail-groups { display: grid; gap: 10px; margin-top: 8px; }
.rail-group { display: grid; gap: 1px; }
.rail-group-label {
  display: flex;
  align-items: center;
  justify-content: space-between;
  width: 100%;
  margin: 6px 0 2px;
  padding: 5px 10px;
  border: none;
  border-radius: 7px;
  background: transparent;
  color: var(--text-muted);
  font-size: 9.5px;
  font-weight: 600;
  letter-spacing: 0.09em;
  text-transform: uppercase;
  cursor: pointer;
}
.rail-group-label:hover { background: var(--surface-raised); }
.rail-group-chevron { font-size: 9px; transition: transform 0.18s ease; }
.rail-group-chevron.open { transform: rotate(90deg); }
.rail-item { text-decoration: none; }
.rail-more { color: #54635e; font-size: 12px; }
.rail-more:hover { color: #0a7f58; }
.rail-scope { margin-top: 14px; padding-top: 12px; border-top: 1px solid var(--hairline); display: grid; gap: 8px; }
.rail-scope-head { display: flex; align-items: center; justify-content: space-between; color: var(--text-muted); font-size: 10px; text-transform: uppercase; letter-spacing: 0.07em; }
.rail-mini { border: none; background: none; color: #0a7f58; font: inherit; font-size: 10px; cursor: pointer; padding: 0; }
.rail-select { width: 100%; }
.rail-threads { list-style: none; margin: 0; padding: 0; display: grid; gap: 1px; max-height: 42vh; overflow-y: auto; }
.rail-empty { padding: 8px 10px; color: var(--text-muted); font-size: 11px; }
.rail-thread {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  width: 100%;
  padding: 7px 10px;
  border: none;
  border-radius: 8px;
  background: transparent;
  color: var(--text-strong);
  font: inherit;
  font-size: 11.5px;
  text-align: left;
  cursor: pointer;
}
.rail-thread:hover { background: var(--hover-wash); }
.rail-thread.active { background: var(--accent-wash); color: #0a7f58; }
.rail-thread-title { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.rail-thread-meta { display: flex; gap: 4px; color: var(--text-muted); font-size: 10px; flex: 0 0 auto; }
.rail-env { color: #0a7f58; }
.rail-account { padding: 10px; border-top: 1px solid var(--hairline); }
.rail-user { display: flex; align-items: center; gap: 9px; padding: 6px; border-radius: 9px; color: var(--text-strong); }
.rail-user:hover { background: var(--hover-wash); }
.rail-avatar {
  display: grid;
  place-items: center;
  width: 26px;
  height: 26px;
  border-radius: 50%;
  background: #0a7f58;
  color: #fff;
  font-size: 11px;
  font-weight: 600;
}
.rail-user strong { display: block; font-size: 12px; }
.rail-user small { color: var(--text-muted); font-size: 10px; }
@media (max-width: 900px) {
  .workspace-rail { width: 100%; flex: 1 1 auto; border-right: none; }
}
</style>
