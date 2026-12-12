import { createRouter, createWebHistory, type RouteRecordRaw } from "vue-router";
import { ref, type Ref } from "vue";
import { ApiError, request } from "../services/http";
import { resolveNavigation } from "./guard";
import { settingsRoutes } from "../settings/routes";
import LoginView from "../components/LoginView.vue";
import RegisterView from "../components/RegisterView.vue";
import InvitationAcceptView from "../components/InvitationAcceptView.vue";
import WorkspaceView from "../components/WorkspaceView.vue";
import ChatWorkspaceView from "../components/ChatWorkspaceView.vue";
import ScheduledJobsView from "../components/ScheduledJobsView.vue";
import ManagementCenterView from "../components/ManagementCenterView.vue";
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
  | "coding"
  | "workflows"
  | "external-ai"
  | "integrations"
  | "marketplace"
  | "knowledge"
  | "organization"
  | "docs"
  | "scheduled";

const WORKSPACE_SECTIONS: { path: string; section: WorkspaceSection }[] = [
  { path: "/", section: "overview" },
  { path: "/models", section: "models" },
  { path: "/agents", section: "agents" },
  { path: "/teams", section: "teams" },
  { path: "/coding", section: "coding" },
  { path: "/workflows", section: "workflows" },
  { path: "/marketplace", section: "marketplace" },
  { path: "/knowledge", section: "knowledge" },
];

/** Stale links to the integration surface, kept as redirects rather than 404s. */
const INTEGRATION_ALIASES = ["/plugins", "/skills", "/partners", "/connectors"];

/** The scheduler has been called both "scheduled" and "schedules" in links. */
const SCHEDULER_ALIASES = ["/schedules", "/scheduler"];

const legacyRoutes: RouteRecordRaw[] = [
  { path: "/login", name: "login", component: LoginView, meta: {} },
  { path: "/register", name: "register", component: RegisterView, meta: {} },
  {
    path: "/accept-invitation",
    name: "accept-invitation",
    component: InvitationAcceptView,
    meta: {},
  },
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
  // Infrastructure, governance, billing, backend and audit are modules of one
  // management center, not seven top-level consoles. Metal3 keeps its own
  // sub-tabs (BMC, Kubernetes, Image registry) inside the first module.
  {
    path: "/management",
    name: "management-center",
    component: ManagementCenterView,
    meta: { section: "overview", requiresAuth: true },
  },
  { path: "/infrastructure", redirect: { path: "/management", query: { tab: "metal3" } } },
  {
    path: "/bmc",
    redirect: { path: "/management", query: { tab: "metal3", fleet: "bmc" } },
  },
  {
    path: "/kubernetes",
    redirect: { path: "/management", query: { tab: "metal3", fleet: "kubernetes" } },
  },
  {
    path: "/registry",
    redirect: { path: "/management", query: { tab: "metal3", fleet: "registry" } },
  },
  { path: "/governance", redirect: { path: "/management", query: { tab: "governance" } } },
  { path: "/payments", redirect: { path: "/management", query: { tab: "payments" } } },
  { path: "/backend", redirect: { path: "/management", query: { tab: "backend" } } },
  { path: "/audit", redirect: { path: "/management", query: { tab: "audit" } } },
  { path: "/external-ai", redirect: { path: "/management", query: { tab: "external-ai" } } },
  { path: "/integrations", redirect: { path: "/management", query: { tab: "plugins" } } },
  { path: "/organization", redirect: { path: "/management", query: { tab: "organization" } } },
  { path: "/docs", redirect: { path: "/management", query: { tab: "docs" } } },
  // The sidebar names one surface "Plugins · Skills · Partners", so people
  // bookmark any of those words, and the previous build answered those URLs
  // with nothing. They all resolve to Integration Hub instead of the 404 page.
  ...INTEGRATION_ALIASES.map((path) => ({
    path,
    name: `alias-${path.slice(1)}`,
    redirect: { path: "/management", query: { tab: "plugins" } },
    meta: { section: "overview", requiresAuth: true },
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
