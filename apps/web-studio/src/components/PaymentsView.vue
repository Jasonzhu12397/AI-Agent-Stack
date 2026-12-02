<script setup lang="ts">
import { computed, onMounted, ref, watch } from "vue";
import {
  ApiError,
  getPaymentCredentials,
  getPaymentReconciliation,
  putPaymentCredentials,
  verifyPaymentCredentials,
  type PaymentCredentialReport,
  type PaymentReconciliation,
} from "../services/api";
import { activeTenantId, loadWorkspace } from "../state/workspace";
import { t, tf } from "../i18n";

const CHANNELS = [
  { key: "alipay", label: "Alipay" },
  { key: "wechat", label: "WeChat Pay" },
];

const channel = ref("alipay");
const report = ref<PaymentCredentialReport | null>(null);
const values = ref<Record<string, string>>({});
const busy = ref("");
const error = ref("");
const notice = ref("");
const reconciliation = ref<PaymentReconciliation | null>(null);
const start = ref(firstOfMonth());
const end = ref(today());

function firstOfMonth(): string {
  const now = new Date();
  return new Date(now.getFullYear(), now.getMonth(), 1).toISOString().slice(0, 10);
}

function today(): string {
  return new Date().toISOString().slice(0, 10);
}

const hasTenant = computed(() => Boolean(activeTenantId.value));
const missing = computed(() => report.value?.missing ?? []);

function explain(cause: unknown): string {
  if (cause instanceof ApiError) return cause.message;
  return cause instanceof Error ? cause.message : String(cause);
}

async function loadCredentials(): Promise<void> {
  if (!hasTenant.value) return;
  busy.value = "load";
  error.value = "";
  try {
    report.value = await getPaymentCredentials(activeTenantId.value, channel.value);
    values.value = Object.fromEntries(
      (report.value?.slots ?? []).map((slot) => [slot, ""]),
    );
  } catch (cause) {
    error.value = explain(cause);
  } finally {
    busy.value = "";
  }
}

async function saveCredentials(): Promise<void> {
  if (!hasTenant.value) return;
  const filled = Object.fromEntries(
    Object.entries(values.value).filter(([, value]) => value.trim() !== ""),
  );
  if (!Object.keys(filled).length) {
    error.value = t("Enter at least one credential value before saving.");
    return;
  }
  busy.value = "save";
  error.value = "";
  notice.value = "";
  try {
    report.value = await putPaymentCredentials(activeTenantId.value, channel.value, filled);
    values.value = Object.fromEntries(
      (report.value?.slots ?? []).map((slot) => [slot, ""]),
    );
    notice.value = t("Payment credentials saved.");
  } catch (cause) {
    error.value = explain(cause);
  } finally {
    busy.value = "";
  }
}

async function verify(probe: boolean): Promise<void> {
  if (!hasTenant.value) return;
  busy.value = probe ? "probe" : "verify";
  error.value = "";
  notice.value = "";
  try {
    const result = await verifyPaymentCredentials(activeTenantId.value, channel.value, probe);
    if (result.valid) {
      notice.value = probe
        ? t("The provider accepted the configured credentials.")
        : t("The configuration is complete.");
    } else {
      error.value = (result.issues ?? []).join("; ") || t("The configuration is incomplete.");
    }
    await loadCredentials();
  } catch (cause) {
    error.value = explain(cause);
  } finally {
    busy.value = "";
  }
}

async function loadReconciliation(): Promise<void> {
  if (!hasTenant.value) return;
  busy.value = "reconciliation";
  error.value = "";
  try {
    reconciliation.value = await getPaymentReconciliation(
      activeTenantId.value,
      start.value,
      end.value,
    );
  } catch (cause) {
    error.value = explain(cause);
  } finally {
    busy.value = "";
  }
}

watch(channel, () => void loadCredentials());

onMounted(async () => {
  await loadWorkspace();
  await loadCredentials();
});
</script>

<template>
  <section class="payments">
    <header class="page-head">
      <div>
        <p class="eyebrow">{{ t("Govern") }}</p>
        <h1>{{ t("Payments") }}</h1>
        <p class="subtitle">
          {{ t("Merchant credentials are sealed server-side. Only slot names and fill state reach this page, never secret values.") }}
        </p>
      </div>
    </header>

    <el-alert v-if="error" :title="error" type="error" show-icon :closable="false" />
    <el-alert v-if="notice" :title="notice" type="success" show-icon :closable="false" />
    <el-alert
      v-if="!hasTenant"
      :title="t('Sign in to a tenant before configuring a payment channel.')"
      type="warning"
      show-icon
      :closable="false"
    />

    <section class="card">
      <div class="card-head">
        <h2>{{ t("Merchant channel") }}</h2>
        <el-radio-group v-model="channel" size="small">
          <el-radio-button v-for="item in CHANNELS" :key="item.key" :value="item.key">
            {{ item.label }}
          </el-radio-button>
        </el-radio-group>
      </div>
      <div v-if="report" class="channel-state">
        <span>
          {{ t("Configured") }}:
          <el-tag size="small" :type="report.configured ? 'success' : 'warning'">
            {{ report.configured ? t("Complete") : t("Incomplete") }}
          </el-tag>
        </span>
        <span v-if="missing.length">{{ t("Missing") }}: {{ missing.join(", ") }}</span>
      </div>
      <el-table v-if="report" :data="report.slots.map((slot) => ({ slot }))" empty-text="—">
        <el-table-column prop="slot" :label="t('Slot')" width="200" />
        <el-table-column :label="t('State')" width="140">
          <template #default="{ row }">
            <el-tag size="small" :type="report.filled.includes(row.slot) ? 'success' : 'info'">
              {{ report.filled.includes(row.slot) ? t("Stored") : t("Empty") }}
            </el-tag>
          </template>
        </el-table-column>
        <el-table-column :label="t('New value')">
          <template #default="{ row }">
            <el-input
              v-model="values[row.slot]"
              type="password"
              show-password
              :placeholder="t('Leave blank to keep the stored value')"
            />
          </template>
        </el-table-column>
      </el-table>
      <div class="actions">
        <el-button type="primary" size="small" :loading="busy === 'save'" @click="saveCredentials">
          {{ t("Save credentials") }}
        </el-button>
        <el-button size="small" :loading="busy === 'verify'" @click="verify(false)">
          {{ t("Validate configuration") }}
        </el-button>
        <el-button size="small" :loading="busy === 'probe'" @click="verify(true)">
          {{ t("Probe provider") }}
        </el-button>
      </div>
    </section>

    <section class="card">
      <div class="card-head">
        <h2>{{ t("Reconciliation") }}</h2>
        <div class="range">
          <el-date-picker v-model="start" type="date" value-format="YYYY-MM-DD" size="small" />
          <el-date-picker v-model="end" type="date" value-format="YYYY-MM-DD" size="small" />
          <el-button size="small" :loading="busy === 'reconciliation'" @click="loadReconciliation">
            {{ t("Load ledger") }}
          </el-button>
        </div>
      </div>
      <div v-if="reconciliation">
        <div class="summary">
          <span><strong>{{ reconciliation.order_count }}</strong> {{ t("Orders") }}</span>
          <span><strong>{{ reconciliation.refund_slice_count }}</strong> {{ t("Refund slices") }}</span>
          <span v-if="reconciliation.unavailable_channels.length" class="warn">
            {{ t("Channels without credentials") }}:
            {{ reconciliation.unavailable_channels.join(", ") }}
          </span>
        </div>
        <el-table
          :data="Object.entries(reconciliation.channel_amounts).map(([key, value]) => ({ channel: key, ...value }))"
          empty-text="—"
        >
          <el-table-column prop="channel" :label="t('Channel')" width="140" />
          <el-table-column prop="order_count" :label="t('Orders')" width="100" />
          <el-table-column :label="t('Amount')" width="140">
            <template #default="{ row }">{{ (row.amount_cents / 100).toFixed(2) }}</template>
          </el-table-column>
          <el-table-column :label="t('Refunded')" width="140">
            <template #default="{ row }">{{ (row.refunded_cents / 100).toFixed(2) }}</template>
          </el-table-column>
        </el-table>
      </div>
      <p v-else class="hint">{{ t("Pick a date range and load the persisted order ledger.") }}</p>
    </section>
  </section>
</template>

<style scoped>
.payments { display: flex; flex-direction: column; gap: 16px; padding: 24px; }
.page-head p { margin: 4px 0 0; }
.eyebrow { font-size: 11px; letter-spacing: 0.08em; text-transform: uppercase; opacity: 0.6; }
.subtitle { max-width: 760px; opacity: 0.75; }
.card { border: 1px solid var(--el-border-color); border-radius: 12px; padding: 16px; background: var(--el-bg-color); }
.card-head { display: flex; align-items: center; justify-content: space-between; gap: 16px; margin-bottom: 12px; }
.channel-state { display: flex; gap: 16px; font-size: 12px; margin-bottom: 10px; color: var(--el-text-color-secondary); }
.range { display: flex; gap: 8px; align-items: center; }
.actions { margin-top: 12px; display: flex; gap: 8px; }
.summary { display: flex; gap: 18px; margin-bottom: 10px; font-size: 12px; color: var(--el-text-color-secondary); }
.summary strong { color: var(--el-text-color-primary); }
.warn { color: var(--el-color-warning); }
.hint { font-size: 12px; opacity: 0.7; }
</style>
