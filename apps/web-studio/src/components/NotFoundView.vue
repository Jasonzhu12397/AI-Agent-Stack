<script setup lang="ts">
import { computed } from "vue";
import { useRoute } from "vue-router";
import { t } from "../i18n";

const route = useRoute();
const requested = computed(() => route.fullPath);

const shortcuts = [
  { path: "/", label: "Overview" },
  { path: "/agents", label: "Agent Studio" },
  { path: "/integrations", label: "Integration Hub" },
  { path: "/scheduled", label: "Scheduled tasks" },
];
</script>

<template>
  <div class="not-found">
    <p class="eyebrow">404</p>
    <h2>{{ t("This page does not exist") }}</h2>
    <p class="not-found-note">
      {{ t("Nothing is routed at this address. The link may be outdated, or the section moved.") }}
    </p>
    <code class="not-found-path">{{ requested }}</code>
    <div class="not-found-actions">
      <router-link v-for="item in shortcuts" :key="item.path" :to="item.path" class="not-found-link">
        {{ t(item.label) }}
      </router-link>
    </div>
  </div>
</template>

<style scoped>
.not-found {
  max-width: 640px;
  margin: 12vh auto 0;
  padding: 0 24px;
  color: var(--text-primary, #1f2937);
}
.eyebrow {
  margin: 0 0 8px;
  font-size: 12px;
  letter-spacing: 0.12em;
  color: var(--text-secondary, #6b7280);
}
h2 {
  margin: 0 0 12px;
  font-size: 26px;
  font-weight: 600;
}
.not-found-note {
  margin: 0 0 16px;
  line-height: 1.6;
  color: var(--text-secondary, #6b7280);
}
.not-found-path {
  display: inline-block;
  padding: 6px 10px;
  border-radius: 6px;
  background: var(--surface-muted, #f3f4f6);
  font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
  font-size: 13px;
  word-break: break-all;
}
.not-found-actions {
  display: flex;
  flex-wrap: wrap;
  gap: 10px;
  margin-top: 24px;
}
.not-found-link {
  padding: 8px 14px;
  border: 1px solid var(--border-subtle, #e5e7eb);
  border-radius: 8px;
  font-size: 14px;
  color: inherit;
  text-decoration: none;
}
.not-found-link:hover {
  border-color: var(--accent, #10b981);
  color: var(--accent, #10b981);
}
</style>
