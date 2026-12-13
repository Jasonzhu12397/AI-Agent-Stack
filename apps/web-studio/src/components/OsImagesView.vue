<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, watch } from "vue";
import { ElMessage } from "element-plus";
import { t, tf } from "../i18n";
import NodeBundlesView from "./NodeBundlesView.vue";
import PodImagesView from "./PodImagesView.vue";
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
const builderNodeId = ref("");
const targetNodeId = ref("");
const targetProfile = ref("target-node");
const targetImageUrl = ref("");
const publishDir = ref("");
const publicBaseUrl = ref("");
const nodeFilesDir = ref("");
const registryBundle = ref("");
const signingKey = ref("");
const advancedOpen = ref(false);
const userDataForm = ref({
  hostname: "target-01",
  host_role: "worker",
  admin_user: "aiagent",
  ip_family: "ipv4",
  ntp_sources: "",
  expected_links: "",
  ssh_keys: "",
});
const renderedUserData = ref<{ content: string; sha256: string } | null>(null);
const renderingUserData = ref(false);
let timer: number | undefined;

const builderNodes = computed(() =>
  nodes.value.filter((node) => node.node_type === "local_runner" && node.status === "online"),
);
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
    if (!builderNodes.value.some((node) => node.id === builderNodeId.value)) {
      builderNodeId.value = builderNodes.value[0]?.id ?? "";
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
  const nodeId = builderNodeId.value;
  if (!nodeId) {
    ElMessage.warning(t("Choose an online image builder first. EPH and Target nodes are not required for a build."));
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
      role,
      profile: role === "eph" ? "eph-live" : targetProfile.value,
    };
    if (nodeFilesDir.value.trim()) payload.node_files_dir = nodeFilesDir.value.trim();
    if (role === "eph" && registryBundle.value.trim()) payload.registry_bundle = registryBundle.value.trim();
    if (role === "target" && targetImageUrl.value.trim()) payload.image_url = targetImageUrl.value.trim();
    if (publishDir.value.trim()) payload.publish_dir = publishDir.value.trim();
    if (publicBaseUrl.value.trim()) payload.public_base_url = publicBaseUrl.value.trim();
    if (signingKey.value.trim()) payload.signing_key = signingKey.value.trim();
    const commandType = "local.os_image.build";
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

function userDataPayload(): Record<string, unknown> {
  const form = userDataForm.value;
  const keys = form.ssh_keys
    .split("\n")
    .map((item) => item.trim())
    .filter(Boolean);
  const payload: Record<string, unknown> = {
    hostname: form.hostname.trim(),
    host_role: form.host_role,
    admin_user: form.admin_user.trim() || "aiagent",
    ip_family: form.ip_family,
    ssh_authorized_keys: keys,
  };
  const ntp = form.ntp_sources
    .split(/[,\s]+/)
    .map((item) => item.trim())
    .filter(Boolean);
  if (ntp.length) payload.ntp_sources = ntp;
  const links = form.expected_links
    .split(/[,\s]+/)
    .map((item) => item.trim())
    .filter(Boolean);
  if (links.length) payload.expected_links = links;
  return payload;
}

async function renderUserData(): Promise<void> {
  if (!targetNodeId.value) {
    ElMessage.warning(t("Choose an online Target node first."));
    return;
  }
  if (!userDataForm.value.ssh_keys.trim()) {
    ElMessage.warning(t("Add at least one SSH public key for the node administrator."));
    return;
  }
  renderingUserData.value = true;
  error.value = "";
  renderedUserData.value = null;
  try {
    const created = await createAgentCommand(
      targetNodeId.value,
      "target.os.user_data.render",
      userDataPayload(),
    );
    commands.value = [created, ...commands.value.filter((item) => item.id !== created.id)];
    let finished: AgentCommand | undefined;
    for (let attempt = 0; attempt < 30; attempt += 1) {
      await new Promise((resolve) => window.setTimeout(resolve, 1000));
      const response = await getProjectAgentCommands(props.tenantId, props.projectId, {
        limit: 100,
        nodeId: targetNodeId.value,
      });
      commands.value = response.results;
      finished = response.results.find((item) => item.id === created.id);
      if (!finished || finished.status === "queued" || finished.status === "running") continue;
      break;
    }
    if (!finished) throw new Error(t("The Target Agent did not answer the render request in time."));
    if (finished.status !== "succeeded") {
      throw new Error(commandError(finished) || t("The Target Agent rejected the user-data request."));
    }
    const content = resultValue(finished, "content");
    const sha256 = resultValue(finished, "sha256");
    if (!content || !sha256) throw new Error(t("The render result did not include a user-data document."));
    renderedUserData.value = { content, sha256 };
    ElMessage.success(t("User-data rendered. Review it before attaching it to the node."));
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "User-data rendering failed.";
  } finally {
    renderingUserData.value = false;
  }
}

async function copyUserData(): Promise<void> {
  if (!renderedUserData.value) return;
  try {
    await navigator.clipboard.writeText(renderedUserData.value.content);
    ElMessage.success(t("User-data copied to the clipboard."));
  } catch {
    ElMessage.warning(t("Clipboard access failed. Select the preview text and copy it manually."));
  }
}

function downloadUserData(): void {
  if (!renderedUserData.value) return;
  const blob = new Blob([renderedUserData.value.content], { type: "text/yaml;charset=utf-8" });
  const link = document.createElement("a");
  link.href = URL.createObjectURL(blob);
  link.download = `${userDataForm.value.hostname.trim() || "node"}-user-data.yaml`;
  link.click();
  URL.revokeObjectURL(link.href);
}
</script>

<template>
  <section class="os-images">
    <header class="os-head">
      <div>
        <p class="eyebrow">{{ t("OS IMAGE FACTORY") }}</p>
        <h2>{{ t("Automatic OS image builds") }}</h2>
        <p class="os-sub">
          {{ t("Builds run on the selected control-plane image builder before any EPH or Target Agent exists: it fetches SHA256-locked Ubuntu assets, bakes Kubernetes/runtime binaries and node-files, verifies the image and writes the release manifest. No manual shell step is required.") }}
        </p>
      </div>
      <div class="os-head-actions">
        <el-select v-model="builderNodeId" :placeholder="t('Online image builder (control plane)')" style="width: 260px">
          <el-option
            v-for="node in builderNodes"
            :key="node.id"
            :label="`${node.name} · ${node.status}`"
            :value="node.id"
          />
        </el-select>
        <el-button plain :loading="loading" @click="load">{{ t("Refresh") }}</el-button>
      </div>
    </header>

    <el-alert v-if="!builderNodes.length" :title="t('No online image builder. Builds run before EPH or Target Agents exist; enroll a local runner on the control plane.')" type="warning" show-icon :closable="false" />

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
        <el-button type="primary" :loading="busy === 'eph'" :disabled="!builderNodes.length" @click="build('eph')">
          {{ t("Build EPH image") }}
        </el-button>
        <small v-if="!builderNodes.length">{{ t("No online image builder is available in this project.") }}</small>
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
        <el-button type="primary" :loading="busy === 'target'" :disabled="!builderNodes.length" @click="build('target')">
          {{ t("Build Target image") }}
        </el-button>
        <small v-if="!builderNodes.length">{{ t("No online image builder is available in this project.") }}</small>
      </article>
    </div>

    <p class="os-auto-note">
      {{ t("The default build needs no paths or URLs: the builder uses its locked assets and the node-files already packaged in the image. Expand advanced options only to override them.") }}
    </p>

    <el-collapse v-model="advancedOpen" class="os-advanced">
      <el-collapse-item :title="t('Advanced build options')" name="advanced">
        <div class="os-advanced-grid">
          <el-input v-model="registryBundle" :placeholder="t('Optional local registry bundle directory')" clearable />
          <el-input v-model="nodeFilesDir" :placeholder="t('Optional reviewed node-files directory')" clearable />
          <el-input
            v-model="targetImageUrl"
            :placeholder="t('Published boot image URL (http/https) used by cluster deployment')"
            clearable
          />
          <el-input v-model="publishDir" :placeholder="t('Optional absolute publish directory served by the EPH image HTTP server')" clearable />
          <el-input v-model="publicBaseUrl" :placeholder="t('Optional public base URL for the published image')" clearable />
          <el-input v-model="signingKey" :placeholder="t('Optional private key path for image signing')" clearable />
        </div>
      </el-collapse-item>
    </el-collapse>

    <section class="os-card os-user-data">
      <div class="os-card-title">
        <strong>{{ t("Node user-data") }}</strong>
        <el-tag size="small" type="success" effect="plain">{{ t("cloud-init") }}</el-tag>
      </div>
      <p class="os-note">
        {{ t("Render the single cloud-config document a Target node boots with. It creates the admin account from SSH keys, records the expected links, writes approved time sources and asserts the contract on first boot. The OS image stays identity-free and the document is generated by the Target Agent, never copied from a vendor appliance.") }}
      </p>
      <div class="os-user-grid">
        <el-input v-model="userDataForm.hostname" :placeholder="t('Node hostname')" clearable />
        <el-select v-model="userDataForm.host_role" style="width: 100%">
          <el-option :label="t('Control plane')" value="control_plane" />
          <el-option :label="t('Worker')" value="worker" />
          <el-option :label="t('Storage')" value="storage" />
        </el-select>
        <el-input v-model="userDataForm.admin_user" :placeholder="t('Admin user')" clearable />
        <el-select v-model="userDataForm.ip_family" style="width: 100%">
          <el-option label="IPv4" value="ipv4" />
          <el-option label="IPv6" value="ipv6" />
          <el-option :label="t('Dual stack')" value="dualstack" />
        </el-select>
      </div>
      <el-input
        v-model="userDataForm.ntp_sources"
        :placeholder="t('Approved NTP source IPs, comma separated')"
        clearable
      />
      <el-input
        v-model="userDataForm.expected_links"
        :placeholder="t('Expected interface or bond names, comma separated')"
        clearable
      />
      <el-input
        v-model="userDataForm.ssh_keys"
        type="textarea"
        :rows="4"
        :placeholder="t('One SSH public key per line')"
      />
      <el-button
        type="primary"
        :loading="renderingUserData"
        :disabled="!targetNodes.length"
        @click="renderUserData"
      >
        {{ t("Render user-data") }}
      </el-button>
      <small v-if="!targetNodes.length">{{ t("No online Target Agent is available in this project.") }}</small>
      <div v-if="renderedUserData" class="os-user-result">
        <div class="os-user-result-head">
          <span>SHA-256 {{ renderedUserData.sha256 }}</span>
          <div>
            <el-button size="small" plain @click="copyUserData">{{ t("Copy") }}</el-button>
            <el-button size="small" plain @click="downloadUserData">{{ t("Download") }}</el-button>
          </div>
        </div>
        <el-input
          :model-value="renderedUserData.content"
          type="textarea"
          :rows="18"
          readonly
        />
      </div>
    </section>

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

    <section class="os-node-bundles">
      <NodeBundlesView :tenant-id="props.tenantId" :project-id="props.projectId" />
    </section>

    <section class="os-pod-images">
      <PodImagesView :tenant-id="props.tenantId" :project-id="props.projectId" />
    </section>
  </section>
</template>

<style scoped>
.os-images { display: grid; gap: 18px; }
.os-pod-images { border-top: 1px solid var(--el-border-color-light); padding-top: 18px; }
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
.os-user-data { max-width: 100%; }
.os-user-grid { display: grid; grid-template-columns: repeat(auto-fit, minmax(180px, 1fr)); gap: 10px; }
.os-user-result { display: grid; gap: 8px; padding-top: 8px; border-top: 1px solid #e2e8f0; }
.os-user-result-head { display: flex; align-items: center; justify-content: space-between; gap: 12px; }
.os-user-result-head span { color: #475569; font-size: 12px; word-break: break-all; }
.os-history { padding: 18px; border: 1px solid #dbe4ef; border-radius: 14px; background: #fff; }
.os-history-head { display: flex; align-items: flex-start; justify-content: space-between; gap: 16px; margin-bottom: 12px; }
.os-history h3 { margin: 0 0 6px; color: #0f172a; }
.os-history p { margin: 0; color: #64748b; font-size: 13px; }
@media (max-width: 760px) { .os-head { flex-direction: column; } }

.os-head-actions { display: flex; align-items: center; gap: 8px; flex-wrap: wrap; justify-content: flex-end; }
.os-auto-note { margin: 4px 0 10px; color: var(--text-muted); font-size: 12px; line-height: 1.6; }
.os-advanced { margin-bottom: 18px; }
.os-advanced-grid { display: grid; gap: 10px; }
.os-node-bundles { margin-top: 28px; padding-top: 20px; border-top: 1px solid var(--border-subtle); }
</style>
