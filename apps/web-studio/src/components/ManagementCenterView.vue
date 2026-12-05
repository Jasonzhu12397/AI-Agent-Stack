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

function tabFromRoute(): ManagementTab {
  const requested = route.query.tab;
  return typeof requested === "string" && tabs.some((tab) => tab.id === requested)
    ? (requested as ManagementTab)
    : "plugins";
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
  router.replace({ path: "/management", query: { tab } });
}
</script>

<template>
  <section class="management-center">
    <header class="management-head">
      <span class="management-title">{{ t("Plugin management center") }}</span>
      <nav class="management-tabs" aria-label="Plugin management sections">
        <button
          v-for="tab in tabs"
          :key="tab.id"
          type="button"
          :class="{ active: activeTab === tab.id }"
          @click="selectTab(tab.id)"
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
  flex-wrap: wrap;
  gap: 4px;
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
