<script setup lang="ts">
import { ref, watch } from "vue";
import { useRoute, useRouter } from "vue-router";
import AuditView from "./AuditView.vue";
import BackendConsoleView from "./BackendConsoleView.vue";
import ExternalAiView from "./ExternalAiView.vue";
import IntegrationHubView from "./IntegrationHubView.vue";
import OrganizationView from "./OrganizationView.vue";
import DocsAndMatrixView from "./DocsAndMatrixView.vue";
import GovernanceView from "./GovernanceView.vue";
import Metal3FleetView from "./Metal3FleetView.vue";
import PaymentsView from "./PaymentsView.vue";
import { t } from "../i18n";
import { activeProjectId, activeTenantId } from "../state/workspace";

type ManagementTab =
  | "plugins"
  | "external-ai"
  | "metal3"
  | "governance"
  | "payments"
  | "backend"
  | "audit"
  | "organization"
  | "docs";

const tabs: { id: ManagementTab; label: string }[] = [
  { id: "plugins", label: "Plugins · Skills · Partners" },
  { id: "external-ai", label: "External AI" },
  { id: "metal3", label: "Metal3 fleet" },
  { id: "governance", label: "Governance" },
  { id: "payments", label: "Payments" },
  { id: "backend", label: "Backend & API" },
  { id: "audit", label: "Audit and activity" },
  { id: "organization", label: "Organization" },
  { id: "docs", label: "Docs and matrix" },
];

const route = useRoute();
const router = useRouter();
const storageKey = "ai-agent-stack:management-tab";

function validTab(value: unknown): value is ManagementTab {
  return typeof value === "string" && tabs.some((tab) => tab.id === value);
}

function tabFromRoute(): ManagementTab {
  const requested = route.query.tab;
  if (validTab(requested)) return requested;
  try {
    const saved = window.localStorage.getItem(storageKey);
    if (validTab(saved)) return saved;
  } catch {
    // Storage can be unavailable in private modes; the default tab still works.
  }
  return "plugins";
}

const activeTab = ref<ManagementTab>(tabFromRoute());
watch(
  () => route.query.tab,
  () => {
    activeTab.value = tabFromRoute();
  },
);

function selectTab(tab: ManagementTab): void {
  activeTab.value = tab;
  try {
    window.localStorage.setItem(storageKey, tab);
  } catch {
    // A failed write must not block navigation.
  }
  router.replace({ path: "/management", query: { tab } });
}

function moveTab(event: KeyboardEvent, index: number): void {
  if (!["ArrowLeft", "ArrowRight", "Home", "End"].includes(event.key)) return;
  event.preventDefault();
  const next =
    event.key === "Home"
      ? 0
      : event.key === "End"
        ? tabs.length - 1
        : (index + (event.key === "ArrowRight" ? 1 : -1) + tabs.length) % tabs.length;
  selectTab(tabs[next].id);
  const button = (event.currentTarget as HTMLElement).parentElement?.children[next] as HTMLElement;
  button?.focus();
}
</script>

<template>
  <section class="management-center">
    <header class="management-head">
      <span class="management-title">{{ t("Plugin management center") }}</span>
      <nav class="management-tabs" role="tablist" aria-label="Plugin management sections">
        <button
          v-for="(tab, index) in tabs"
          :key="tab.id"
          type="button"
          role="tab"
          :data-tab="tab.id"
          :aria-selected="activeTab === tab.id"
          :tabindex="activeTab === tab.id ? 0 : -1"
          :class="{ active: activeTab === tab.id }"
          @click="selectTab(tab.id)"
          @keydown="moveTab($event, index)"
        >
          {{ t(tab.label) }}
        </button>
      </nav>
    </header>

    <IntegrationHubView
      v-if="activeTab === 'plugins'"
      :tenant-id="activeTenantId"
      :project-id="activeProjectId"
    />
    <ExternalAiView v-else-if="activeTab === 'external-ai'" />
    <Metal3FleetView v-else-if="activeTab === 'metal3'" />
    <GovernanceView
      v-else-if="activeTab === 'governance'"
      :tenant-id="activeTenantId"
      :project-id="activeProjectId"
    />
    <PaymentsView v-else-if="activeTab === 'payments'" />
    <BackendConsoleView v-else-if="activeTab === 'backend'" />
    <AuditView
      v-else-if="activeTab === 'audit'"
      :tenant-id="activeTenantId"
      :project-id="activeProjectId"
    />
    <OrganizationView v-else-if="activeTab === 'organization'" :tenant-id="activeTenantId" />
    <DocsAndMatrixView v-else-if="activeTab === 'docs'" />
  </section>
</template>

<style scoped>
.management-center {
  display: flex;
  flex-direction: column;
  gap: 18px;
}
.management-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 24px;
  padding: 8px 24px 0;
  min-height: 42px;
}
.management-title {
  font-size: 15px;
  font-weight: 700;
  letter-spacing: 0.01em;
}
.management-tabs {
  display: flex;
  flex-wrap: nowrap;
  gap: 4px;
  max-width: 100%;
  overflow-x: auto;
  scrollbar-width: thin;
}
.management-tabs button {
  border: 0;
  border-bottom: 2px solid transparent;
  background: transparent;
  color: var(--muted, #52605c);
  cursor: pointer;
  padding: 9px 12px;
  font: inherit;
  font-size: 13px;
}
.management-tabs button.active {
  border-bottom-color: var(--accent, #1f8f6f);
  color: var(--accent, #1f8f6f);
  font-weight: 600;
}
</style>
