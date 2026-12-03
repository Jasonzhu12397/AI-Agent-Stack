<script setup lang="ts">
import { onMounted, ref, watch } from "vue";
import { t } from "../i18n";
import {
  disconnectPluginOAuth,
  getPluginOAuthConnections,
  refreshPluginOAuth,
  type PluginOAuthConnection,
} from "../services/api";

const props = defineProps<{ tenantId: string; projectId: string }>();
const emit = defineEmits<{ authorize: [] }>();

const connections = ref<PluginOAuthConnection[]>([]);
const loading = ref(false);
const busyId = ref("");
const error = ref("");
const notice = ref("");

function statusType(status: PluginOAuthConnection["status"]) {
  return {
    CONNECTED: "success",
    NEEDS_AUTH: "warning",
    EXPIRED: "danger",
    UNCONFIGURED: "info",
  }[status] as "success" | "warning" | "danger" | "info";
}

async function load(): Promise<void> {
  if (!props.tenantId || !props.projectId) return;
  loading.value = true;
  error.value = "";
  try {
    connections.value = (await getPluginOAuthConnections(props.tenantId, props.projectId))
      .connections;
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : t("Unable to load OAuth connections.");
  } finally {
    loading.value = false;
  }
}

async function refresh(item: PluginOAuthConnection): Promise<void> {
  busyId.value = item.installation_id;
  error.value = "";
  notice.value = "";
  try {
    const result = await refreshPluginOAuth(
      props.tenantId,
      props.projectId,
      item.installation_id,
    );
    notice.value = t("The access token was refreshed.");
    await load();
    if (result.status !== "CONNECTED") error.value = result.status;
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : t("Token refresh failed.");
  } finally {
    busyId.value = "";
  }
}

async function disconnect(item: PluginOAuthConnection): Promise<void> {
  busyId.value = item.installation_id;
  error.value = "";
  notice.value = "";
  try {
    await disconnectPluginOAuth(props.tenantId, props.projectId, item.installation_id);
    notice.value = t("The local OAuth credential was removed.");
    await load();
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : t("Disconnect failed.");
  } finally {
    busyId.value = "";
  }
}

onMounted(load);
watch(() => [props.tenantId, props.projectId], load);
</script>

<template>
  <section class="hub-panel oauth-panel">
    <div class="hub-panel-head">
      <div>
        <p class="eyebrow">PLUGIN OAUTH</p>
        <h3>{{ t("OAuth connections") }}</h3>
        <p class="fleet-hint">
          {{ t("Status is read from the sealed OAuth contract attached to each installation.") }}
        </p>
      </div>
      <div class="oauth-actions">
        <el-button size="small" :loading="loading" @click="load">{{ t("Reload") }}</el-button>
        <el-button size="small" type="primary" @click="emit('authorize')">
          {{ t("Authorize plugin") }}
        </el-button>
      </div>
    </div>
    <el-alert v-if="error" :title="error" type="error" show-icon :closable="false" />
    <el-alert v-if="notice" :title="notice" type="success" show-icon :closable="false" />
    <el-table v-if="connections.length" :data="connections" size="small">
      <el-table-column prop="name" :label="t('Plugin')" min-width="180" />
      <el-table-column :label="t('Status')" width="130">
        <template #default="{ row }">
          <el-tag :type="statusType(row.status)" effect="light">{{ row.status }}</el-tag>
        </template>
      </el-table-column>
      <el-table-column :label="t('Scopes')" min-width="180">
        <template #default="{ row }">
          <span v-if="row.granted_scopes.length">{{ row.granted_scopes.join(" ") }}</span>
          <span v-else>—</span>
        </template>
      </el-table-column>
      <el-table-column :label="t('Expiry')" min-width="170">
        <template #default="{ row }">{{ row.expires_at ?? "—" }}</template>
      </el-table-column>
      <el-table-column :label="t('Actions')" width="210" fixed="right">
        <template #default="{ row }">
          <el-button
            v-if="row.status !== 'UNCONFIGURED'"
            size="small"
            text
            :disabled="Boolean(busyId)"
            @click="refresh(row)"
          >{{ t("Refresh") }}</el-button>
          <el-button
            v-if="row.status !== 'UNCONFIGURED'"
            size="small"
            type="danger"
            text
            :loading="busyId === row.installation_id"
            :disabled="Boolean(busyId) && busyId !== row.installation_id"
            @click="disconnect(row)"
          >{{ t("Disconnect") }}</el-button>
        </template>
      </el-table-column>
    </el-table>
    <el-empty v-else-if="!loading" :description="t('No installed plugins yet')" :image-size="64" />
  </section>
</template>

<style scoped>
.oauth-actions { display: flex; gap: 8px; }
</style>
