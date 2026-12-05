<script setup lang="ts">
import { computed, onMounted, ref, watch } from "vue";
import { ElMessage, ElMessageBox } from "element-plus";
import { t } from "../i18n";
import {
  createAgentCommand,
  createNodeBundleTicket,
  deleteNodeBundle,
  getAgentNodes,
  listNodeBundles,
  uploadNodeBundle,
  type AgentNode,
  type NodeBundle,
  type NodeBundleTicket,
} from "../services/api";

const props = defineProps<{ tenantId: string; projectId: string }>();

const bundles = ref<NodeBundle[]>([]);
const nodes = ref<AgentNode[]>([]);
const loading = ref(false);
const busy = ref("");
const error = ref("");
const uploadOpen = ref(false);
const uploadName = ref("node-files");
const uploadVersion = ref("1.0.0");
const uploadFile = ref<File | null>(null);
const dispatchOpen = ref(false);
const dispatchBundle = ref<NodeBundle | null>(null);
const dispatchNodeId = ref("");
const dispatchAction = ref("execute");
const dispatchTicket = ref<NodeBundleTicket | null>(null);

const onlineNodes = computed(() => nodes.value.filter((node) => node.status === "online"));
const selectedNode = computed(() => nodes.value.find((node) => node.id === dispatchNodeId.value) ?? null);

function formatSize(value: number): string {
  if (value >= 1024 * 1024) return (value / (1024 * 1024)).toFixed(1) + " MiB";
  if (value >= 1024) return (value / 1024).toFixed(1) + " KiB";
  return value + " B";
}

async function load(): Promise<void> {
  if (!props.tenantId || !props.projectId) return;
  loading.value = true;
  error.value = "";
  try {
    const [catalog, nodeList] = await Promise.all([
      listNodeBundles(props.tenantId, props.projectId),
      getAgentNodes(props.tenantId, props.projectId),
    ]);
    bundles.value = catalog.results;
    nodes.value = nodeList.results;
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Unable to load node bundles.";
  } finally {
    loading.value = false;
  }
}

watch(() => [props.tenantId, props.projectId], () => void load());
onMounted(() => void load());

function chooseFile(event: Event): void {
  const input = event.target as HTMLInputElement;
  uploadFile.value = input.files?.[0] ?? null;
}

function bytesToBase64(bytes: Uint8Array): string {
  let binary = "";
  const chunk = 0x8000;
  for (let index = 0; index < bytes.length; index += chunk) {
    binary += String.fromCharCode(...bytes.subarray(index, index + chunk));
  }
  return btoa(binary);
}

async function upload(): Promise<void> {
  if (!uploadFile.value) {
    ElMessage.warning(t("Choose a .tar.gz bundle first."));
    return;
  }
  if (uploadFile.value.size > 16 * 1024 * 1024) {
    ElMessage.error(t("Node bundles are limited to 16 MiB."));
    return;
  }
  busy.value = "upload";
  error.value = "";
  try {
    const buffer = new Uint8Array(await uploadFile.value.arrayBuffer());
    const digest = new Uint8Array(await crypto.subtle.digest("SHA-256", buffer));
    const sha256 = Array.from(digest, (byte) => byte.toString(16).padStart(2, "0")).join("");
    await uploadNodeBundle(props.tenantId, props.projectId, {
      name: uploadName.value.trim(),
      version: uploadVersion.value.trim(),
      sha256,
      archive_base64: bytesToBase64(buffer),
    });
    ElMessage.success(t("Node bundle uploaded and pinned by digest."));
    uploadOpen.value = false;
    uploadFile.value = null;
    await load();
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Upload failed.";
  } finally {
    busy.value = "";
  }
}

async function remove(bundle: NodeBundle): Promise<void> {
  try {
    await ElMessageBox.confirm(
      t("Delete {name} {version}? Agents that already cached it keep their copy until the next sync."),
      t("Delete node bundle"),
      { type: "warning" },
    );
  } catch {
    return;
  }
  busy.value = "delete-" + bundle.id;
  try {
    await deleteNodeBundle(props.tenantId, props.projectId, bundle.id);
    await load();
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Delete failed.";
  } finally {
    busy.value = "";
  }
}

async function openDispatch(bundle: NodeBundle): Promise<void> {
  dispatchBundle.value = bundle;
  dispatchAction.value = "execute";
  dispatchNodeId.value = onlineNodes.value[0]?.id ?? "";
  dispatchTicket.value = null;
  dispatchOpen.value = true;
}

async function dispatch(): Promise<void> {
  const bundle = dispatchBundle.value;
  const node = selectedNode.value;
  if (!bundle || !node) {
    ElMessage.warning(t("Choose an online node first."));
    return;
  }
  busy.value = "dispatch";
  try {
    const ticket = await createNodeBundleTicket(props.tenantId, props.projectId, bundle.id);
    dispatchTicket.value = ticket;
    const prefix = node.node_type === "eph_node" ? "eph" : "target";
    const commandType = `${prefix}.node_files.${dispatchAction.value}`;
    await createAgentCommand(node.id, commandType, {
      bundle_url: ticket.download_url,
      bundle_sha256: ticket.sha256,
      manifest_name: "manifest.yaml",
    });
    ElMessage.success(t("Node bundle dispatched. The Agent will verify the digest again before running."));
    dispatchOpen.value = false;
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Dispatch failed.";
  } finally {
    busy.value = "";
  }
}
</script>

<template>
  <section class="bundle-view">
    <header class="bundle-head">
      <div>
        <p class="eyebrow">{{ t("NODE SUPPLY CHAIN") }}</p>
        <h2>{{ t("Node bundles") }}</h2>
        <p class="bundle-sub">
          {{ t("Reviewed node-files archives, pinned by digest and handed to EPH or Target Agents through short-lived tickets.") }}
        </p>
      </div>
      <div class="bundle-actions">
        <el-button plain :loading="loading" @click="load">{{ t("Refresh") }}</el-button>
        <el-button type="primary" plain @click="uploadOpen = true">
          + {{ t("Upload bundle") }}
        </el-button>
      </div>
    </header>

    <el-alert v-if="error" :title="error" type="error" show-icon closable @close="error = ''" />

    <el-empty
      v-if="!loading && !bundles.length"
      :description="t('No node bundle has been uploaded for this project yet')"
    />

    <div v-else class="bundle-grid">
      <article v-for="bundle in bundles" :key="bundle.id" class="bundle-card">
        <div class="bundle-title">
          <strong>{{ bundle.name }}</strong>
          <el-tag size="small" effect="plain">{{ bundle.version }}</el-tag>
        </div>
        <code class="digest">{{ bundle.sha256 }}</code>
        <div class="bundle-meta">
          <span>{{ formatSize(bundle.size_bytes) }}</span>
          <span>{{ bundle.created_at }}</span>
        </div>
        <div class="bundle-card-actions">
          <el-button size="small" type="primary" plain @click="openDispatch(bundle)">
            {{ t("Dispatch") }}
          </el-button>
          <el-button size="small" text type="danger" :loading="busy === 'delete-' + bundle.id" @click="remove(bundle)">
            {{ t("Delete") }}
          </el-button>
        </div>
      </article>
    </div>

    <el-dialog v-model="uploadOpen" :title="t('Upload node bundle')" width="560px">
      <el-form label-position="top">
        <el-form-item :label="t('Bundle name')">
          <el-input v-model="uploadName" maxlength="120" />
        </el-form-item>
        <el-form-item :label="t('Version')">
          <el-input v-model="uploadVersion" maxlength="40" />
        </el-form-item>
        <el-form-item :label="t('Archive (.tar.gz, up to 16 MiB)')">
          <input type="file" accept=".tar.gz,application/gzip" @change="chooseFile" />
        </el-form-item>
      </el-form>
      <template #footer>
        <el-button @click="uploadOpen = false">{{ t("Cancel") }}</el-button>
        <el-button type="primary" :loading="busy === 'upload'" @click="upload">
          {{ t("Upload and pin digest") }}
        </el-button>
      </template>
    </el-dialog>

    <el-dialog v-model="dispatchOpen" :title="t('Dispatch node bundle')" width="580px">
      <p v-if="dispatchBundle" class="dispatch-copy">
        {{ dispatchBundle.name }} · {{ dispatchBundle.version }}
      </p>
      <el-form label-position="top">
        <el-form-item :label="t('Online node')">
          <el-select v-model="dispatchNodeId" style="width: 100%">
            <el-option
              v-for="node in onlineNodes"
              :key="node.id"
              :label="`${node.name} · ${node.node_type}`"
              :value="node.id"
            />
          </el-select>
        </el-form-item>
        <el-form-item :label="t('Agent action')">
          <el-select v-model="dispatchAction" style="width: 100%">
            <el-option :label="t('Preflight only')" value="preflight" />
            <el-option :label="t('Inspect scripts')" value="inspect" />
            <el-option :label="t('Execute bundle')" value="execute" />
          </el-select>
        </el-form-item>
        <el-alert
          v-if="dispatchTicket"
          :title="t('Ticket issued. The Agent will verify this digest before running.')"
          type="success"
          :closable="false"
        />
      </el-form>
      <template #footer>
        <el-button @click="dispatchOpen = false">{{ t("Cancel") }}</el-button>
        <el-button type="primary" :loading="busy === 'dispatch'" @click="dispatch">
          {{ t("Issue ticket and enqueue") }}
        </el-button>
      </template>
    </el-dialog>
  </section>
</template>

<style scoped>
.bundle-view { padding: 24px 28px; }
.bundle-head { display: flex; align-items: flex-end; justify-content: space-between; gap: 24px; margin-bottom: 18px; }
.eyebrow { margin: 0 0 4px; color: #6b7a76; font-size: 11px; font-weight: 700; letter-spacing: 0.12em; }
h2 { margin: 0; font-size: 26px; }
.bundle-sub { margin: 6px 0 0; color: #5d6b67; max-width: 760px; }
.bundle-actions { display: flex; gap: 8px; }
.bundle-grid { display: grid; grid-template-columns: repeat(auto-fill, minmax(360px, 1fr)); gap: 14px; }
.bundle-card { border: 1px solid #dfe7e4; border-radius: 10px; background: #fff; padding: 16px; }
.bundle-title { display: flex; align-items: center; gap: 8px; }
.digest { display: block; margin: 10px 0; color: #3d5c54; font-size: 11px; word-break: break-all; }
.bundle-meta { display: flex; gap: 16px; color: #7a8884; font-size: 12px; }
.bundle-card-actions { display: flex; justify-content: flex-end; margin-top: 12px; }
.dispatch-copy { margin: 0 0 12px; color: #4c5b57; }
</style>
