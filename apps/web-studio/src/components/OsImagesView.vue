<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, watch } from "vue";
import { ElMessage } from "element-plus";
import { t, tf } from "../i18n";
import {
  createAgentCommand,
  getAgentNodes,
  getProjectAgentCommands,
  type AgentCommand,
  type AgentNode,
} from "../services/api";

const props = defineProps<{ tenantId: string; projectId: string }>();

const nodes = ref<AgentNode[]>([]);
const commands = ref<AgentCommand[]>([]);
const loading = ref(false);
const busy = ref("");
const error = ref("");
const ephNodeId = ref("");
const targetNodeId = ref("");
const targetProfile = ref("target-node");
const targetImageUrl = ref("");
const publishDir = ref("");
const publicBaseUrl = ref("");
const nodeFilesDir = ref("");
const registryBundle = ref("");
const signingKey = ref("");
let timer: number | undefined;

const ephNodes = computed(() => nodes.value.filter((node) => node.node_type === "eph_node" && node.status === "online"));
const targetNodes = computed(() =>
  nodes.value.filter((node) => node.node_type === "target_cluster" && node.status === "online"),
);
const buildCommands = computed(() =>
  commands.value.filter((command) => command.command_type.includes(".os_image.build")),
);

function nodeName(id: string): string {
  return nodes.value.find((node) => node.id === id)?.name ?? id;
}

function resultValue(command: AgentCommand, key: string): string {
  const result = command.result ?? {};
  const value = result[key];
  return typeof value === "string" ? value : "";
}

function publishedUrl(command: AgentCommand): string {
  const result = command.result ?? {};
  const published = result.image_url;
  if (typeof published === "string" && published) return published;
  const payload = command.payload ?? {};
  const requested = payload.image_url;
  return typeof requested === "string" ? requested : "";
}

function artifactDigest(command: AgentCommand): string {
  const artifact = (command.result ?? {}).artifact;
  if (!artifact || typeof artifact !== "object") return "";
  const digest = (artifact as Record<string, unknown>).sha256;
  return typeof digest === "string" ? digest : "";
}

function commandError(command: AgentCommand): string {
  if (!command.error) return "";
  return String(command.error.code ?? command.error.detail ?? command.error);
}

async function load(): Promise<void> {
  if (!props.tenantId || !props.projectId) return;
  loading.value = true;
  error.value = "";
  try {
    const [nodeList, commandList] = await Promise.all([
      getAgentNodes(props.tenantId, props.projectId),
      getProjectAgentCommands(props.tenantId, props.projectId, { limit: 100 }),
    ]);
    nodes.value = nodeList.results;
    commands.value = commandList.results;
    if (!ephNodes.value.some((node) => node.id === ephNodeId.value)) {
      ephNodeId.value = ephNodes.value[0]?.id ?? "";
    }
    if (!targetNodes.value.some((node) => node.id === targetNodeId.value)) {
      targetNodeId.value = targetNodes.value[0]?.id ?? "";
    }
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Unable to load OS image builders.";
  } finally {
    loading.value = false;
  }
}

async function refreshCommands(): Promise<void> {
  if (!props.tenantId || !props.projectId) return;
  try {
    const response = await getProjectAgentCommands(props.tenantId, props.projectId, { limit: 100 });
    commands.value = response.results;
  } catch {
    // The build form remains usable when history polling is temporarily unavailable.
  }
}

watch(() => [props.tenantId, props.projectId], () => void load());
onMounted(() => {
  void load();
  timer = window.setInterval(() => void refreshCommands(), 15000);
});
onUnmounted(() => {
  if (timer) window.clearInterval(timer);
});

async function build(role: "eph" | "target"): Promise<void> {
  const nodeId = role === "eph" ? ephNodeId.value : targetNodeId.value;
  if (!nodeId) {
    ElMessage.warning(role === "eph" ? t("Choose an online EPH node first.") : t("Choose an online Target node first."));
    return;
  }
  busy.value = role;
  error.value = "";
  try {
    if (role === "target" && targetImageUrl.value.trim()) {
      const parsed = new URL(targetImageUrl.value.trim());
      if (!["http:", "https:"].includes(parsed.protocol) || !parsed.hostname) {
        throw new Error(t("Publish URL must be an http or https URL with a host."));
      }
    }
    const payload: Record<string, unknown> = {
      profile: role === "eph" ? "eph-live" : targetProfile.value,
    };
    if (nodeFilesDir.value.trim()) payload.node_files_dir = nodeFilesDir.value.trim();
    if (role === "eph" && registryBundle.value.trim()) payload.registry_bundle = registryBundle.value.trim();
    if (role === "target" && targetImageUrl.value.trim()) payload.image_url = targetImageUrl.value.trim();
    if (publishDir.value.trim()) payload.publish_dir = publishDir.value.trim();
    if (publicBaseUrl.value.trim()) payload.public_base_url = publicBaseUrl.value.trim();
    if (signingKey.value.trim()) payload.signing_key = signingKey.value.trim();
    const commandType = role === "eph" ? "eph.os_image.build" : "target.os_image.build";
    const created = await createAgentCommand(nodeId, commandType, payload);
    ElMessage.success(
      tf("OS image build queued on {0}. The Agent fetches locked assets, builds and verifies the artifact.", nodeName(nodeId)),
    );
    commands.value = [created, ...commands.value.filter((item) => item.id !== created.id)];
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "OS image build dispatch failed.";
  } finally {
    busy.value = "";
  }
}
</script>

<template>
  <section class="os-images">
    <header class="os-head">
      <div>
        <p class="eyebrow">{{ t("OS IMAGE FACTORY") }}</p>
        <h2>{{ t("Automatic OS image builds") }}</h2>
        <p class="os-sub">
          {{ t("Builds run on the selected Agent: it fetches SHA256-locked Ubuntu assets, bakes Kubernetes/runtime binaries and node-files, verifies the image and writes the release manifest. No manual shell step is required.") }}
        </p>
      </div>
      <el-button plain :loading="loading" @click="load">{{ t("Refresh") }}</el-button>
    </header>

    <el-alert v-if="error" :title="error" type="error" show-icon closable @close="error = ''" />

    <div class="os-grid">
      <article class="os-card">
        <div class="os-card-title">
          <strong>{{ t("EPH Live ISO") }}</strong>
          <el-tag size="small" type="success" effect="plain">{{ t("Ubuntu 24.04 LTS") }}</el-tag>
        </div>
        <p class="os-note">
          {{ t("Boots into RAM, initialises the temporary single-node control plane and runs the EPH Agent. Identity and TLS arrive only from the NoCloud seed.") }}
        </p>
        <el-select v-model="ephNodeId" :placeholder="t('Online EPH node')" style="width: 100%">
          <el-option
            v-for="node in ephNodes"
            :key="node.id"
            :label="`${node.name} · ${node.status}`"
            :value="node.id"
          />
        </el-select>
        <el-input v-model="registryBundle" :placeholder="t('Optional local registry bundle directory')" clearable />
        <el-button type="primary" :loading="busy === 'eph'" :disabled="!ephNodes.length" @click="build('eph')">
          {{ t("Build EPH image") }}
        </el-button>
        <small v-if="!ephNodes.length">{{ t("No online EPH Agent is available in this project.") }}</small>
      </article>

      <article class="os-card">
        <div class="os-card-title">
          <strong>{{ t("Target node image") }}</strong>
          <el-tag size="small" type="success" effect="plain">{{ t("Ubuntu 24.04 LTS") }}</el-tag>
        </div>
        <p class="os-note">
          {{ t("Bakes kubeadm, kubelet, kubectl, containerd, runc, crictl, CNI, node-files and the Target runtime. Node identity is injected at boot by CAPI or cloud-init.") }}
        </p>
        <el-select v-model="targetProfile" style="width: 100%">
          <el-option label="Bare-metal Target node" value="target-node" />
          <el-option label="KubeVirt Target node" value="kubevirt-node" />
          <el-option label="KubeVirt VNF guest" value="kubevirt-guest" />
        </el-select>
        <el-select v-model="targetNodeId" :placeholder="t('Online Target node')" style="width: 100%">
          <el-option
            v-for="node in targetNodes"
            :key="node.id"
            :label="`${node.name} · ${node.status}`"
            :value="node.id"
          />
        </el-select>
        <el-input v-model="nodeFilesDir" :placeholder="t('Optional reviewed node-files directory')" clearable />
        <el-input
          v-model="targetImageUrl"
          :placeholder="t('Published boot image URL (http/https) used by cluster deployment')"
          clearable
        />
        <el-input v-model="publishDir" :placeholder="t('Optional absolute publish directory served by the EPH image HTTP server')" clearable />
        <el-input v-model="publicBaseUrl" :placeholder="t('Optional public base URL for the published image')" clearable />
        <el-button type="primary" :loading="busy === 'target'" :disabled="!targetNodes.length" @click="build('target')">
          {{ t("Build Target image") }}
        </el-button>
        <small v-if="!targetNodes.length">{{ t("No online Target Agent is available in this project.") }}</small>
      </article>
    </div>

    <el-input v-model="signingKey" class="os-signing" :placeholder="t('Optional private key path for image signing')" clearable />

    <section class="os-history">
      <div class="os-history-head">
        <div>
          <h3>{{ t("Build history") }}</h3>
          <p>{{ t("Every build is a persisted Agent command with its artifact digest and manifest path.") }}</p>
        </div>
        <el-tag effect="plain">{{ buildCommands.length }}</el-tag>
      </div>
      <el-empty v-if="!buildCommands.length" :description="t('No OS image build has been submitted for this project.')" />
      <el-table v-else :data="buildCommands" empty-text="—">
        <el-table-column :label="t('Profile')" width="150">
          <template #default="{ row }">{{ (row.payload as Record<string, unknown>).profile }}</template>
        </el-table-column>
        <el-table-column :label="t('Node')" min-width="150">
          <template #default="{ row }">{{ nodeName(row.node_id) }}</template>
        </el-table-column>
        <el-table-column :label="t('Status')" width="130">
          <template #default="{ row }">
            <el-tag :type="row.status === 'succeeded' ? 'success' : row.status === 'failed' ? 'danger' : 'warning'">
              {{ row.status }}
            </el-tag>
          </template>
        </el-table-column>
        <el-table-column :label="t('Artifact SHA-256')" min-width="280" show-overflow-tooltip>
          <template #default="{ row }">{{ artifactDigest(row) || '—' }}</template>
        </el-table-column>
        <el-table-column :label="t('Published URL')" min-width="240" show-overflow-tooltip>
          <template #default="{ row }">{{ publishedUrl(row) || '—' }}</template>
        </el-table-column>
        <el-table-column :label="t('Manifest')" min-width="220" show-overflow-tooltip>
          <template #default="{ row }">{{ resultValue(row, 'manifest_path') || '—' }}</template>
        </el-table-column>
        <el-table-column :label="t('Error')" min-width="180" show-overflow-tooltip>
          <template #default="{ row }">{{ commandError(row) || '—' }}</template>
        </el-table-column>
        <el-table-column :label="t('Created')" width="170">
          <template #default="{ row }">{{ row.created_at }}</template>
        </el-table-column>
      </el-table>
    </section>
  </section>
</template>

<style scoped>
.os-images { display: grid; gap: 18px; }
.os-head { display: flex; align-items: flex-start; justify-content: space-between; gap: 16px; }
.eyebrow { margin: 0 0 4px; font-size: 11px; letter-spacing: 0.12em; color: #64748b; }
.os-head h2 { margin: 0 0 8px; font-size: 22px; color: #0f172a; }
.os-sub { margin: 0; max-width: 760px; color: #475569; line-height: 1.55; }
.os-grid { display: grid; grid-template-columns: repeat(auto-fit, minmax(320px, 1fr)); gap: 16px; }
.os-card { display: grid; gap: 12px; padding: 18px; border: 1px solid #dbe4ef; border-radius: 14px; background: #fff; box-shadow: 0 10px 24px rgba(15, 23, 42, 0.06); }
.os-card-title { display: flex; align-items: center; justify-content: space-between; gap: 12px; }
.os-card-title strong { font-size: 16px; color: #0f172a; }
.os-note { margin: 0; color: #64748b; font-size: 13px; line-height: 1.55; }
.os-card small { color: #b45309; }
.os-signing { max-width: 520px; }
.os-history { padding: 18px; border: 1px solid #dbe4ef; border-radius: 14px; background: #fff; }
.os-history-head { display: flex; align-items: flex-start; justify-content: space-between; gap: 16px; margin-bottom: 12px; }
.os-history h3 { margin: 0 0 6px; color: #0f172a; }
.os-history p { margin: 0; color: #64748b; font-size: 13px; }
@media (max-width: 760px) { .os-head { flex-direction: column; } }
</style>
