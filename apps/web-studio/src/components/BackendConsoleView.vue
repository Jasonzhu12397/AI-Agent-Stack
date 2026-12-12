<script setup lang="ts">
import { onMounted, ref } from "vue";
import { t } from "../i18n";
import { getBackendOverview, type BackendOverview } from "../services/api";

const overview = ref<BackendOverview | null>(null);
const loading = ref(false);
const error = ref("");

async function load(): Promise<void> {
  loading.value = true;
  error.value = "";
  try {
    overview.value = await getBackendOverview();
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : t("Unable to read the backend overview.");
  } finally {
    loading.value = false;
  }
}

onMounted(load);
</script>

<template>
  <section class="agent-studio">
    <div class="task-panel-heading">
      <div>
        <p class="eyebrow">BACKEND RUNTIME</p>
        <h3>{{ t("Backend architecture and API") }}</h3>
      </div>
      <el-button size="small" :loading="loading" @click="load">{{ t("Refresh") }}</el-button>
    </div>
    <el-alert v-if="error" :title="error" type="error" show-icon :closable="false" />
    <div v-if="overview" class="backend-grid">
      <div class="backend-card">
        <span>{{ t("Service") }}</span>
        <strong>{{ overview.service }} · v{{ overview.version }}</strong>
      </div>
      <div class="backend-card">
        <span>{{ t("Database") }}</span>
        <strong>{{ overview.database }} ({{ overview.database_dialect }})</strong>
      </div>
      <div class="backend-card">
        <span>{{ t("Migrations") }}</span>
        <strong>{{ overview.migration_count }}</strong>
        <el-tag v-if="overview.pending_migrations" size="small" type="warning">
          {{ overview.pending_migrations }} {{ t("pending") }}
        </el-tag>
      </div>
      <div class="backend-card">
        <span>{{ t("MCP protocol") }}</span>
        <strong>{{ overview.mcp_protocol }}</strong>
      </div>
      <div v-if="overview.mcp_session_pool" class="backend-card">
        <span>{{ t("MCP session pool") }}</span>
        <strong>
          {{ overview.mcp_session_pool.entries }} / {{ overview.mcp_session_pool.capacity }}
        </strong>
        <el-tag :type="overview.mcp_session_pool.enabled ? 'success' : 'info'" size="small">
          {{ overview.mcp_session_pool.enabled
            ? `${overview.mcp_session_pool.ttl_seconds}s TTL`
            : t("disabled") }}
        </el-tag>
      </div>
      <div class="backend-card">
        <span>{{ t("Key custody") }}</span>
        <strong>{{ overview.key_custody?.source ?? "unknown" }}</strong>
        <el-tag v-if="overview.key_custody?.configured" size="small" type="success">
          {{ t("configured") }}
        </el-tag>
      </div>
      <div class="backend-card">
        <span>{{ t("KMS rotation") }}</span>
        <strong>{{ overview.key_custody?.kms_rotation ?? "unknown" }}</strong>
      </div>
      <div v-if="overview.key_custody?.kms" class="backend-card">
        <span>{{ t("KMS status") }}</span>
        <strong>{{ overview.key_custody.kms.reachable ? t("reachable") : t("unreachable") }}</strong>
        <small v-if="overview.key_custody.kms.reachable" class="kms-fingerprint">
          {{ t("KEK fingerprint") }} {{ overview.key_custody.kms.kek_fingerprint }}
        </small>
      </div>
      <div class="backend-card">
        <span>{{ t("Streaming") }}</span>
        <strong>
          {{ overview.websocket ? "WebSocket" : "—" }} ·
          {{ overview.server_sent_events ? "SSE" : "—" }}
        </strong>
      </div>
    </div>
    <h4>{{ t("Applied schema migrations") }}</h4>
    <el-table v-if="overview?.migrations.length" :data="overview.migrations" size="small">
      <el-table-column prop="version" :label="t('Version')" min-width="260" />
      <el-table-column prop="status" :label="t('Status')" width="120" />
      <el-table-column prop="applied_at" :label="t('Applied at')" min-width="200" />
    </el-table>
    <el-empty v-else-if="!loading" :description="t('No migration ledger available')" :image-size="64" />
  </section>
</template>

<style scoped>
.backend-grid { display: grid; grid-template-columns: repeat(auto-fit, minmax(190px, 1fr)); gap: 12px; margin: 14px 0 22px; }
.kms-fingerprint { color: #54635e; font-family: monospace; font-size: 10px; overflow-wrap: anywhere; }
.backend-card { display: flex; flex-direction: column; gap: 6px; padding: 14px; border: 1px solid var(--border); border-radius: 10px; background: var(--surface); }
.backend-card span { font-size: 11px; text-transform: uppercase; letter-spacing: .04em; color: var(--text-muted); }
.backend-card strong { font-size: 13px; color: var(--text-strong); font-family: monospace; }
</style>
