<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, watch } from "vue";
import { useRoute, useRouter } from "vue-router";
import zhCn from "element-plus/es/locale/lang/zh-cn";
import en from "element-plus/es/locale/lang/en";
import { locale, setLocale, t } from "./i18n";
import WorkspaceRail from "./components/WorkspaceRail.vue";
import { requestNewChat } from "./state/workspace";
import { startHealthPolling } from "./state/platformHealth";
import {
  getPlatformRoadmap,
  logout,
  type CurrentUser,
  type RoadmapItem,
} from "./services/api";
import { currentUser, setAuthenticated, resetAuthCache } from "./router";
import { safeNextPath } from "./router/guard";
import CommandPalette from "./components/CommandPalette.vue";
import NotificationBell from "./components/NotificationBell.vue";
import { cacheShortcuts, installShortcuts, readCachedShortcuts, type ShortcutHandlers } from "./settings/shortcuts/runtime";
import { syncShortcutCache } from "./settings/shortcuts/bootstrap";
import { fetchShortcutPreferences, fetchShortcutRegistry } from "./settings/shortcuts/api";

const route = useRoute();
const router = useRouter();
const elementLocale = computed(() => (locale.value === "zh" ? zhCn : en));
// Chat, workflow and infrastructure surfaces are working canvases, not reading
// pages: they take the whole viewport width the way ChatGPT and Doubao do.
const WIDE_SECTIONS = new Set(["chat", "scheduled", "workflows", "infrastructure", "agents", "marketplace"]);
const isWideSection = computed(() => WIDE_SECTIONS.has(route.meta.section as string));
// The chat console carries its own title bar and composer, so the shared top bar
// would only steal height from the transcript.
const isChatSection = computed(() => route.meta.section === "chat");
const appVersion = __APP_VERSION__;

// Polling lives in state/platformHealth so the delivery matrix can read the
// same snapshot without a second request.

const authError = ref("");
const paletteOpen = ref(false);
const railCollapsed = ref(false);
const railOpen = ref(false);
const isMobile = ref(false);
let mobileQuery: MediaQueryList | undefined;
function syncMobile(event: MediaQueryList | MediaQueryListEvent): void {
  isMobile.value = event.matches;
}
const shortcutBindings = ref<Record<string, string>>({});
let disposeShortcuts: (() => void) | undefined;

function shortcutStorage(): Storage | null {
  try {
    return window.localStorage;
  } catch {
    return null;
  }
}

function openSettings(): void {
  void router.push("/settings/account");
}

function toggleRail(): void {
  railCollapsed.value = !railCollapsed.value;
}

function closeMobileRail(): void {
  railOpen.value = false;
}

function newAgent(): void {
  void router.push("/agents");
  window.dispatchEvent(new CustomEvent("studio:new-agent"));
}

function runWorkflow(): void {
  void router.push("/workflows");
  window.dispatchEvent(new CustomEvent("studio:run-workflow"));
}

const shortcutHandlers: ShortcutHandlers = {
  "command.palette": () => {
    paletteOpen.value = true;
  },
  "settings.open": openSettings,
  "sidebar.toggle": toggleRail,
  "agent.new": newAgent,
  "workflow.run": runWorkflow,
};

function onPaletteAction(id: string): void {
  shortcutHandlers[id as keyof ShortcutHandlers]?.();
}

async function loadShortcutBindings(): Promise<void> {
  const storage = shortcutStorage();
  // Registry defaults first so the dispatcher works before Settings is ever opened.
  shortcutBindings.value = await syncShortcutCache(storage, fetchShortcutRegistry);
  try {
    const preferences = await fetchShortcutPreferences();
    // The server only echoes saved overrides; an untouched account returns an
    // empty map, so the registry defaults gathered above must survive the merge.
    const effective = preferences?.effective ?? {};
    if (Object.keys(effective).length > 0) {
      shortcutBindings.value = { ...shortcutBindings.value, ...effective };
      cacheShortcuts(shortcutBindings.value, storage);
    }
  } catch {
    /* signed out or offline: keep the cached/default bindings */
  }
}
// Milestone states come from the API, which derives them from rows the
// platform actually produced, so this page cannot drift from reality.
const roadmap = ref<RoadmapItem[]>([]);
const ROADMAP_FALLBACK: RoadmapItem[] = [
  {
    code: "M0",
    title: "Platform foundation",
    detail: "Rust API, Vue Studio, PostgreSQL, Redis and Compose",
    status: "verified",
    evidence: {},
  },
  {
    code: "M1",
    title: "Agent runtime",
    detail: "Published Agent versions and asynchronous LLM runs",
    status: "in_progress",
    evidence: {},
  },
  {
    code: "M2",
    title: "Workflow engine",
    detail: "Versioned DAG, LLM/Condition nodes and persisted steps",
    status: "in_progress",
    evidence: {},
  },
  {
    code: "M3",
    title: "Multi-agent control",
    detail:
      "Cloud Control, Target and EPH agents: enrollment, command leases and approval gate",
    status: "in_progress",
    evidence: {},
  },
];

async function loadRoadmap(): Promise<void> {
  try {
    roadmap.value = (await getPlatformRoadmap()).items;
  } catch {
    roadmap.value = ROADMAP_FALLBACK;
  }
}

let timer: number | undefined;

const isAuthPage = computed(
  () =>
    route.path === "/login" ||
    route.path === "/register" ||
    route.path === "/accept-invitation",
);
// The shell owns the viewport so a workbench page can size itself; the login
// screen keeps normal document scrolling.
watch(
  () => route.path,
  () => {
    railOpen.value = false;
  },
);
watch(
  isAuthPage,
  (value) => document.body.classList.toggle("app-shell", !value),
  { immediate: true },
);
const roadmapSummary = computed(() => {
  const items = roadmap.value.length ? roadmap.value : ROADMAP_FALLBACK;
  if (!items.length) return "delivery roadmap unavailable";
  const verified = items.filter((item) => item.status === "verified").map((item) => item.code);
  const open = items.filter((item) => item.status !== "verified").map((item) => item.code);
  if (!open.length) return `${verified.join(", ")} verified`;
  if (!verified.length) return `${open.join(", ")} in progress`;
  return `${verified.join(", ")} verified, ${open.join(", ")} not yet`;
});


// The Control Agent spends the whole viewport on the conversation, so the
// marketing hero stays out of its way.
const isChat = computed(() => route.path === "/chat");


// "New conversation" and "New task" are rail actions: the request lands on the
// shared selection store, and the chat view either creates the thread or flips
// the next one into plan-first mode.
function startConversation(mode: "chat" | "task"): void {
  void router.push("/chat");
  requestNewChat(mode);
}

async function signOut(): Promise<void> {
  authError.value = "";
  try {
    await logout();
  } catch (cause) {
    authError.value = cause instanceof Error ? cause.message : "Logout failed.";
  } finally {
    resetAuthCache();
    await router.push("/login");
  }
}

function onAuthenticated(user: CurrentUser): void {
  setAuthenticated(user);
  authError.value = "";
  const next = safeNextPath(route.query.next);
  // A console that mounted on the sign-in route already fetched tenants and
  // projects and got 401 for each of them; those empty stores survived the
  // sign-in and made the workbench look unconnected. Reload the same route so
  // every store starts from authenticated data.
  window.location.assign(next);
}

function onSessionExpired(): void {
  resetAuthCache();
  authError.value = t("Your session expired. Sign in again to continue.");
  if (route.path !== "/login")
    void router.push({ path: "/login", query: { next: safeNextPath(route.fullPath) } });
}

onMounted(() => {
  mobileQuery = window.matchMedia("(max-width: 900px)");
  syncMobile(mobileQuery);
  mobileQuery.addEventListener("change", syncMobile);
  void loadRoadmap();
  startHealthPolling();
  window.addEventListener("agent-stack:session-expired", onSessionExpired);
  shortcutBindings.value = readCachedShortcuts(shortcutStorage());
  disposeShortcuts = installShortcuts({ handlers: shortcutHandlers, storage: shortcutStorage() });
  void loadShortcutBindings();
});
onUnmounted(() => {
  mobileQuery?.removeEventListener("change", syncMobile);
  window.removeEventListener("agent-stack:session-expired", onSessionExpired);
  disposeShortcuts?.();
  if (timer !== undefined) window.clearInterval(timer);
});
</script>

<template>
  <el-config-provider :locale="elementLocale">
    <router-view v-if="isAuthPage" @authenticated="onAuthenticated" />
    <div v-else class="layout-shell" :class="{ 'layout-shell--rail-collapsed': railCollapsed }">
      <button
        v-if="railCollapsed"
        class="rail-restore"
        type="button"
        :title="t('Show sidebar')"
        @click="railCollapsed = false"
      >
        ☰
      </button>
      <WorkspaceRail
        v-if="!isMobile"
        :user="currentUser?.username"
        @new-chat="startConversation('chat')"
        @new-task="startConversation('task')"
      />
      <header v-if="isMobile" class="mobile-shellbar">
        <button class="mobile-menu-button" type="button" :title="t('Show sidebar')" @click="railOpen = true">☰</button>
        <router-link class="mobile-brand" to="/">
          <span class="brand-mark">A</span>
          <span>Nova <strong>Agent Studio</strong></span>
        </router-link>
        <button class="mobile-new-chat" type="button" :title="t('New conversation')" @click="startConversation('chat')">＋</button>
      </header>
      <el-drawer
        v-if="isMobile"
        v-model="railOpen"
        direction="ltr"
        size="86%"
        :with-header="false"
        class="mobile-rail-drawer"
      >
        <WorkspaceRail
          :user="currentUser?.username"
          @new-chat="startConversation('chat'); closeMobileRail()"
          @new-task="startConversation('task'); closeMobileRail()"
        />
      </el-drawer>
      <div class="layout-main" :class="{ 'layout-main-fixed': isChatSection }">
    <main
      class="shell"
      :class="{ 'shell-wide': isWideSection }"
    >
      <header v-if="!isChatSection" class="topbar">
        <router-link class="brand" to="/">
          <span class="brand-mark">A</span>
          <span>Nova <strong>Agent Studio</strong></span>
        </router-link>
        <div class="account-actions">
          <el-tag class="version-chip" effect="plain" type="info" size="small">v{{ appVersion }}</el-tag>
          <NotificationBell v-if="currentUser" />
          <span v-if="currentUser" class="account-name">{{ currentUser.username }}</span>
          <el-button-group class="locale-switch" size="small">
            <el-button :type="locale === 'en' ? 'primary' : 'default'" @click="setLocale('en')">English</el-button>
            <el-button :type="locale === 'zh' ? 'primary' : 'default'" @click="setLocale('zh')">中文</el-button>
          </el-button-group>
          <el-button v-if="currentUser" text @click="signOut">Sign out</el-button>
        </div>
      </header>
      <el-alert
        v-if="authError"
        :title="authError"
        type="error"
        :closable="true"
        @close="authError = ''"
      />
      <router-view />
      <footer v-if="!isWideSection">
        <span>Nova Agent Studio <span class="muted">·</span> {{ roadmapSummary }}</span>
        <span>Policy first. Observable by design.</span>
      </footer>
    </main>
      </div>
    </div>
    <CommandPalette
      :open="paletteOpen"
      :shortcuts="shortcutBindings"
      @close="paletteOpen = false"
      @action="onPaletteAction"
    />
  </el-config-provider>
</template>
