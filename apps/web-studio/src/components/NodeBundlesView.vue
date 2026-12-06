<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, watch } from "vue";
import { ElMessage, ElMessageBox } from "element-plus";
import { t } from "../i18n";
import { currentUser } from "../router";
import {
  approveAgentCommand,
  cancelAgentCommand,
  createAgentCommand,
  createNodeBundleTicket,
  deleteNodeBundle,
  getAgentNodes,
  getNodeBundleLock,
  getProjectAgentCommands,
  listNodeBundles,
  uploadNodeBundle,
  type AgentCommand,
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
const dispatchAutoRepair = ref(false);
const dispatchRollback = ref(false);
const recentCommands = ref<AgentCommand[]>([]);
const commandBusy = ref("");
const downloadBusy = ref("");
const copyBusy = ref("");
const lockBusy = ref(false);
let commandTimer: number | undefined;

const onlineNodes = computed(() => nodes.value.filter((node) => node.status === "online"));
const bundleCommands = computed(() =>
  recentCommands.value.filter((command) => command.command_type.includes(".node_files.")),
);
const selectedNode = computed(() => nodes.value.find((node) => node.id === dispatchNodeId.value) ?? null);
const selectedNodeHasBundle = computed(() => {
  const node = selectedNode.value;
  const bundle = dispatchBundle.value;
  if (!node || !bundle || !node.bundle_digests?.length) return null;
  return node.bundle_digests.includes(bundle.sha256);
});
const dispatchBlocked = computed(() => selectedNodeHasBundle.value === false);
function imageNodeCount(bundle: NodeBundle): number {
  return onlineNodes.value.filter((node) => node.bundle_digests?.includes(bundle.sha256)).length;
}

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
    await loadCommands();
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Unable to load node bundles.";
  } finally {
    loading.value = false;
  }
}

async function loadCommands(): Promise<void> {
  if (!props.tenantId || !props.projectId) return;
  try {
    const response = await getProjectAgentCommands(props.tenantId, props.projectId, { limit: 100 });
    recentCommands.value = response.results;
  } catch {
    // Node bundle execution history is secondary to the catalog; the main error is handled by load().
  }
}

watch(() => [props.tenantId, props.projectId], () => void load());
onMounted(() => {
  void load();
  commandTimer = window.setInterval(() => void loadCommands(), 10000);
});
onUnmounted(() => {
  if (commandTimer) window.clearInterval(commandTimer);
});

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

async function download(bundle: NodeBundle): Promise<void> {
  downloadBusy.value = bundle.id;
  try {
    const ticket = await createNodeBundleTicket(props.tenantId, props.projectId, bundle.id);
    const link = document.createElement("a");
    link.href = ticket.download_url;
    link.download = `${bundle.name}-${bundle.version}.tar.gz`;
    link.click();
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Unable to issue a download ticket.";
  } finally {
    downloadBusy.value = "";
  }
}

async function downloadBuildLock(): Promise<void> {
  lockBusy.value = true;
  try {
    const lock = await getNodeBundleLock(props.tenantId, props.projectId);
    const blob = new Blob([JSON.stringify(lock, null, 2)], { type: "application/json" });
    const url = URL.createObjectURL(blob);
    const link = document.createElement("a");
    link.href = url;
    link.download = `node-files-lock-${props.projectId}.json`;
    link.click();
    URL.revokeObjectURL(url);
    ElMessage.success(t("Build lock downloaded. Feed it to tools/node_image_bundles.py."));
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Unable to export the build lock.";
  } finally {
    lockBusy.value = false;
  }
}

async function copyDigest(bundle: NodeBundle): Promise<void> {
  copyBusy.value = bundle.id;
  try {
    await navigator.clipboard.writeText(bundle.sha256);
    ElMessage.success(t("Digest copied. Pin this value on the node."));
  } catch {
    error.value = "Clipboard access is not available in this browser.";
  } finally {
    copyBusy.value = "";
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
  dispatchAutoRepair.value = false;
  dispatchRollback.value = false;
  dispatchOpen.value = true;
}

async function dispatch(): Promise<void> {
  const bundle = dispatchBundle.value;
  const node = selectedNode.value;
  if (!bundle || !node) {
    ElMessage.warning(t("Choose an online node first."));
    return;
  }
  if (dispatchBlocked.value) {
    ElMessage.error(t("The selected node image does not contain this bundle digest."));
    return;
  }
  busy.value = "dispatch";
  try {
    const prefix = node.node_type === "eph_node" ? "eph" : "target";
    const commandType = `${prefix}.node_files.${dispatchAction.value}`;
    const payload: Record<string, unknown> = {
      bundle_id: bundle.id,
      bundle_sha256: bundle.sha256,
      manifest_name: "manifest.yaml",
    };
    if (dispatchAction.value === "execute") {
      payload.auto_repair = dispatchAutoRepair.value;
      payload.rollback_on_failure = dispatchRollback.value;
    }
    const created = await createAgentCommand(node.id, commandType, payload);
    if (created.status === "waiting_approval") {
      ElMessage.warning(t("Execution is waiting for plan-hash approval in the ledger below."));
    } else {
      ElMessage.success(t("Command enqueued. The host runs the bundle already installed in its image for this digest."));
    }
    dispatchOpen.value = false;
    await loadCommands();
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Dispatch failed.";
  } finally {
    busy.value = "";
  }
}
async function approve(command: AgentCommand): Promise<void> {
  commandBusy.value = "approve-" + command.id;
  try {
    await approveAgentCommand(command.id, command.plan_hash);
    await loadCommands();
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Approval failed.";
  } finally {
    commandBusy.value = "";
  }
}

async function cancel(command: AgentCommand): Promise<void> {
  commandBusy.value = "cancel-" + command.id;
  try {
    await cancelAgentCommand(command.id);
    await loadCommands();
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Cancel failed.";
  } finally {
    commandBusy.value = "";
  }
}

function needsSecondApprover(command: AgentCommand): boolean {
  return typeof command.requested_by_id === "number" && command.requested_by_id === currentUser.value?.id;
}

function resultSummary(command: AgentCommand): string {
  const result = command.result;
  if (!result) return "";
  const status = result.status;
  if (typeof status === "string") return status;
  return JSON.stringify(result).slice(0, 240);
}

</script>

<template>
  <section class="bundle-view">
    <header class="bundle-head">
      <div>
        <p class="eyebrow">{{ t("NODE SUPPLY CHAIN") }}</p>
        <h2>{{ t("Node bundles") }}</h2>
        <p class="bundle-sub">
          {{ t("Reviewed node-files bundles pinned by digest. Node images install them; hosts execute the installed copy without downloading at runtime.") }}
        </p>
      </div>
      <div class="bundle-actions">
        <el-button plain :loading="loading" @click="load">{{ t("Refresh") }}</el-button>
        <el-button plain :loading="lockBusy" @click="downloadBuildLock">
          {{ t("Download build lock") }}
        </el-button>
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
          <span v-if="imageNodeCount(bundle) > 0" class="image-count">
            {{ imageNodeCount(bundle) }} {{ t("node image(s)") }}
          </span>
        </div>
        <div class="bundle-card-actions">
          <el-button size="small" :loading="downloadBusy === bundle.id" @click="download(bundle)">
            {{ t("Download") }}
          </el-button>
          <el-button size="small" type="primary" plain @click="openDispatch(bundle)">
            {{ t("Dispatch") }}
          </el-button>
          <el-button size="small" text :loading="copyBusy === bundle.id" @click="copyDigest(bundle)">
            {{ t("Copy digest") }}
          </el-button>
          <el-button size="small" text type="danger" :loading="busy === 'delete-' + bundle.id" @click="remove(bundle)">
            {{ t("Delete") }}
          </el-button>
        </div>
      </article>
    </div>

    <section class="execution-panel">
      <div class="execution-head">
        <div>
          <h3>{{ t("Recent bundle executions") }}</h3>
          <p>{{ t("Every dispatch is a real Agent command. Approve the plan hash before the node can execute a mutating bundle action.") }}</p>
        </div>
        <span>{{ bundleCommands.length }} {{ t("recent") }}</span>
      </div>
      <article v-for="command in bundleCommands" :key="command.id" class="execution-row">
        <div>
          <strong>{{ command.command_type }}</strong>
          <small>{{ command.created_at }} · {{ command.attempts }} {{ t("attempts") }}</small>
        </div>
        <el-tag size="small" :type="command.status === 'succeeded' ? 'success' : command.status === 'failed' ? 'danger' : 'info'">
          {{ command.status }}
        </el-tag>
        <p v-if="command.error" class="digest">{{ String(command.error.code ?? "Execution failed") }}</p>
        <small v-else-if="resultSummary(command)" class="execution-result">{{ resultSummary(command) }}</small>
        <div v-if="command.status === 'waiting_approval'" class="execution-actions">
          <el-button v-if="!needsSecondApprover(command)" size="small" type="warning" :loading="commandBusy === 'approve-' + command.id" @click="approve(command)">
            {{ t("Approve plan hash") }}
          </el-button>
          <span v-else class="approval-note">{{ t("A second tenant admin must approve this request.") }}</span>
          <el-button size="small" text type="danger" :loading="commandBusy === 'cancel-' + command.id" @click="cancel(command)">
            {{ t("Cancel") }}
          </el-button>
        </div>
        <div v-else-if="command.status === 'queued'" class="execution-actions">
          <el-button size="small" text type="danger" :loading="commandBusy === 'cancel-' + command.id" @click="cancel(command)">
            {{ t("Cancel before claim") }}
          </el-button>
        </div>
      </article>
      <el-empty v-if="!bundleCommands.length" :description="t('No node bundle command has been dispatched yet')" :image-size="56" />
    </section>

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
        <template v-if="dispatchAction === 'execute'">
          <el-checkbox v-model="dispatchAutoRepair">
            {{ t("Allow learned auto-repair during this bundle run") }}
          </el-checkbox>
          <el-checkbox v-model="dispatchRollback">
            {{ t("Roll back declared inverse scripts on unrecovered failure") }}
          </el-checkbox>
        </template>
        <el-alert
          v-if="dispatchBlocked"
          :title="t('The selected node image does not contain this bundle digest. Rebuild or update the image before dispatching.')"
          type="error"
          :closable="false"
        />
        <el-alert
          v-else-if="selectedNodeHasBundle"
          :title="t('This node image contains the bundle digest. The host executes the installed copy without downloading.')"
          type="success"
          :closable="false"
        />
        <el-alert
          v-else
          :title="t('This node has not reported its installed bundles yet. The command will not download an archive at runtime.')"
          type="info"
          :closable="false"
        />
      </el-form>
      <template #footer>
        <el-button @click="dispatchOpen = false">{{ t("Cancel") }}</el-button>
        <el-button type="primary" :disabled="dispatchBlocked" :loading="busy === 'dispatch'" @click="dispatch">
          {{ t("Enqueue command") }}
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
.execution-panel { margin-top: 24px; border-top: 1px solid #e2e9e6; padding-top: 18px; }
.execution-head { display: flex; align-items: flex-start; justify-content: space-between; gap: 16px; margin-bottom: 12px; }
.execution-head h3 { margin: 0 0 4px; font-size: 18px; }
.execution-head p { margin: 0; max-width: 820px; color: #65736f; font-size: 13px; }
.execution-head > span { color: #7a8884; font-size: 12px; }
.execution-row { display: grid; grid-template-columns: minmax(0, 1fr) auto; gap: 6px 12px; align-items: center; border-bottom: 1px solid #edf2f0; padding: 10px 0; }
.execution-row strong { display: block; font-size: 13px; }
.execution-row small { display: block; color: #7a8884; font-size: 11px; }
.execution-result { grid-column: 1 / -1; color: #385a50 !important; }
.execution-actions { grid-column: 1 / -1; display: flex; gap: 6px; align-items: center; }
.approval-note { color: #7a5b2e; font-size: 12px; }
.dispatch-copy { margin: 0 0 12px; color: #4c5b57; }
</style>
