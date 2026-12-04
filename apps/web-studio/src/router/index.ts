import { createRouter, createWebHistory, type RouteRecordRaw } from "vue-router";
import { ref, type Ref } from "vue";
import { ApiError, request } from "../services/http";
import { resolveNavigation } from "./guard";
import { settingsRoutes } from "../settings/routes";
import LoginView from "../components/LoginView.vue";
import RegisterView from "../components/RegisterView.vue";
import WorkspaceView from "../components/WorkspaceView.vue";
import ChatWorkspaceView from "../components/ChatWorkspaceView.vue";
import ScheduledJobsView from "../components/ScheduledJobsView.vue";
import Metal3FleetView from "../components/Metal3FleetView.vue";
import KubernetesClustersView from "../components/KubernetesClustersView.vue";
import CloudVmsView from "../components/CloudVmsView.vue";
import ExternalAiView from "../components/ExternalAiView.vue";
import PaymentsView from "../components/PaymentsView.vue";
import BackendConsoleView from "../components/BackendConsoleView.vue";
import NotFoundView from "../components/NotFoundView.vue";
import type { CurrentUser } from "../services/api";

type AuthStatus = "unknown" | "authenticated" | "unauthenticated" | "forbidden";

export const authStatus: Ref<AuthStatus> = ref("unknown");
export const currentUser: Ref<CurrentUser | null> = ref(null);

type WorkspaceSection =
  | "overview"
  | "chat"
  | "models"
  | "agents"
  | "teams"
  | "workflows"
  | "external-ai"
  | "integrations"
  | "marketplace"
  | "knowledge"
  | "registry"
  | "governance"
  | "audit"
  | "organization"
  | "docs"
  | "scheduled";

const WORKSPACE_SECTIONS: { path: string; section: WorkspaceSection }[] = [
  { path: "/", section: "overview" },
  { path: "/models", section: "models" },
  { path: "/agents", section: "agents" },
  { path: "/teams", section: "teams" },
  { path: "/workflows", section: "workflows" },
  { path: "/integrations", section: "integrations" },
  { path: "/marketplace", section: "marketplace" },
  { path: "/knowledge", section: "knowledge" },
  { path: "/registry", section: "registry" },
  { path: "/governance", section: "governance" },
  { path: "/audit", section: "audit" },
  { path: "/organization", section: "organization" },
  { path: "/docs", section: "docs" },
];

/** Stale links to the integration surface, kept as redirects rather than 404s. */
const INTEGRATION_ALIASES = ["/plugins", "/skills", "/partners", "/connectors"];

/** The scheduler has been called both "scheduled" and "schedules" in links. */
const SCHEDULER_ALIASES = ["/schedules", "/scheduler"];

const legacyRoutes: RouteRecordRaw[] = [
  { path: "/login", name: "login", component: LoginView, meta: {} },
  { path: "/register", name: "register", component: RegisterView, meta: {} },
  // The chat console and the scheduler are full-surface workbenches, so they
  // mount their own views instead of the generic section workspace.
  {
    path: "/chat",
    name: "chat-workspace",
    component: ChatWorkspaceView,
    meta: { section: "chat", requiresAuth: true },
  },
  {
    path: "/scheduled",
    name: "scheduled-jobs",
    component: ScheduledJobsView,
    meta: { section: "scheduled", requiresAuth: true },
  },
  ...WORKSPACE_SECTIONS.map(({ path, section }) => ({
    path,
    name: `workspace-${section}`,
    component: WorkspaceView,
    props: { activeSection: section },
    // Every workbench page reads project data, so an anonymous visitor
    // belongs on the sign-in screen, not in an empty shell.
    meta: { section, requiresAuth: true },
  })),
  {
    path: "/infrastructure",
    name: "infrastructure",
    component: Metal3FleetView,
    meta: { section: "overview", requiresAuth: true },
  },
  {
    path: "/bmc",
    name: "bmc-management",
    component: Metal3FleetView,
    meta: { section: "overview", requiresAuth: true },
  },
  {
    path: "/kubernetes",
    name: "kubernetes-clusters",
    component: KubernetesClustersView,
    meta: { section: "overview", requiresAuth: true },
  },
  {
    path: "/backend",
    name: "backend-console",
    component: BackendConsoleView,
    meta: { section: "governance", requiresAuth: true },
  },
  {
    path: "/payments",
    name: "payments",
    component: PaymentsView,
    meta: { section: "governance", requiresAuth: true },
  },
  {
    path: "/external-ai",
    name: "external-ai",
    component: ExternalAiView,
    meta: { section: "external-ai", requiresAuth: true },
  },
  {
    path: "/cloud-vms",
    name: "cloud-vms",
    component: CloudVmsView,
    meta: { section: "overview", requiresAuth: true },
  },
  // The sidebar names one surface "Plugins · Skills · Partners", so people
  // bookmark any of those words, and the previous build answered those URLs
  // with nothing. They all resolve to Integration Hub instead of the 404 page.
  ...INTEGRATION_ALIASES.map((path) => ({
    path,
    name: `alias-${path.slice(1)}`,
    redirect: "/integrations",
    meta: { section: "integrations", requiresAuth: true },
  })),
  ...SCHEDULER_ALIASES.map((path) => ({
    path,
    name: `alias-${path.slice(1)}`,
    redirect: "/scheduled",
    meta: { section: "scheduled", requiresAuth: true },
  })),
  // Without a catch-all an unknown URL renders as the app shell with no
  // content at all, which reads like a broken build rather than a stale link.
  {
    path: "/:pathMatch(.*)*",
    name: "not-found",
    component: NotFoundView,
    meta: { requiresAuth: true },
  },
];

export const router = createRouter({
  history: createWebHistory(),
  routes: [...legacyRoutes, ...settingsRoutes],
});

let probePromise: Promise<void> | null = null;

/** Probes `/api/v1/auth/me/` once and caches the result; 401 is anonymous, 403 is forbidden. */
async function probeAuth(): Promise<void> {
  if (probePromise) return probePromise;
  probePromise = (async () => {
    try {
      const user = await request<CurrentUser>("/api/v1/auth/me/");
      currentUser.value = user;
      authStatus.value = "authenticated";
    } catch (cause) {
      currentUser.value = null;
      if (cause instanceof ApiError && cause.status === 403) {
        authStatus.value = "forbidden";
      } else {
        authStatus.value = "unauthenticated";
      }
    }
  })();
  return probePromise;
}

router.beforeEach(async (to) => {
  await probeAuth();
  const decision = resolveNavigation(to, {
    authenticated: authStatus.value === "authenticated",
    loading: authStatus.value === "unknown",
    forbidden: authStatus.value === "forbidden",
  });
  if (decision.kind === "redirect-login") return decision.next;
  if (decision.kind === "redirect-home") return "/";
  return true;
});

export function setAuthenticated(user: CurrentUser): void {
  currentUser.value = user;
  authStatus.value = "authenticated";
}

export function resetAuthCache(): void {
  probePromise = null;
  currentUser.value = null;
  authStatus.value = "unknown";
}
