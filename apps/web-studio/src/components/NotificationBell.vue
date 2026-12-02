<script setup lang="ts">
import { onMounted, onUnmounted, ref } from "vue";
import { ElMessage } from "element-plus";
import { t } from "../i18n";
import { fetchInbox, markInboxItemRead, markInboxRead, type InboxItem } from "../services/inbox";

const items = ref<InboxItem[]>([]);
const unread = ref(0);
const open = ref(false);
const loading = ref(false);
let timer: ReturnType<typeof setInterval> | null = null;

async function refresh(): Promise<void> {
  loading.value = true;
  try {
    const snapshot = await fetchInbox();
    items.value = snapshot.results;
    unread.value = snapshot.unread;
  } catch {
    // A signed-out or offline console simply shows no badge.
  } finally {
    loading.value = false;
  }
}

async function readItem(item: InboxItem): Promise<void> {
  if (item.is_read) return;
  try {
    await markInboxItemRead(item.id);
    item.is_read = true;
    unread.value = Math.max(0, unread.value - 1);
  } catch {
    ElMessage.error(t("The notification could not be marked read."));
  }
}

async function readAll(): Promise<void> {
  try {
    await markInboxRead();
    for (const item of items.value) item.is_read = true;
    unread.value = 0;
  } catch {
    ElMessage.error(t("The notification could not be marked read."));
  }
}

onMounted(() => {
  void refresh();
  timer = setInterval(() => void refresh(), 60_000);
});

onUnmounted(() => {
  if (timer) clearInterval(timer);
});
</script>

<template>
  <el-popover placement="bottom-end" :width="360" trigger="click" @show="refresh">
    <template #reference>
      <el-badge :value="unread" :hidden="unread === 0" :max="99">
        <el-button text size="small" data-inbox-bell>{{ t("Notifications") }}</el-button>
      </el-badge>
    </template>
    <div class="inbox-panel" data-inbox-panel>
      <header class="inbox-head">
        <strong>{{ t("Notifications") }}</strong>
        <el-button link :disabled="unread === 0" size="small" @click="readAll">
          {{ t("Mark all read") }}
        </el-button>
      </header>
      <el-empty v-if="!items.length" :description="t('No notifications yet.')" :image-size="60" />
      <ul v-else class="inbox-list">
        <li
          v-for="item in items"
          :key="item.id"
          class="inbox-item"
          :class="{ 'inbox-item--unread': !item.is_read }"
          @click="readItem(item)"
        >
          <strong>{{ item.kind }}</strong>
          <p class="inbox-title">{{ item.title }}</p>
          <p v-if="item.body" class="inbox-body">{{ item.body }}</p>
          <span class="inbox-time">{{ item.created_at }}</span>
        </li>
      </ul>
      <p v-if="loading" class="muted">{{ t("Loading notifications") }}</p>
    </div>
  </el-popover>
</template>

<style scoped>
.inbox-panel {
  max-height: 420px;
  overflow-y: auto;
}
.inbox-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  margin-bottom: 8px;
}
.inbox-list {
  margin: 0;
  padding: 0;
  list-style: none;
}
.inbox-item {
  padding: 8px;
  border-radius: 8px;
  cursor: pointer;
  border: 1px solid transparent;
}
.inbox-item--unread {
  border-color: var(--el-color-primary-light-7);
  background: var(--el-color-primary-light-9);
}
.inbox-title {
  margin: 4px 0;
  font-size: 13px;
}
.inbox-body {
  margin: 0 0 4px;
  font-size: 12px;
  color: var(--el-text-color-secondary);
}
.inbox-time {
  font-size: 11px;
  color: var(--el-text-color-placeholder);
}
</style>
