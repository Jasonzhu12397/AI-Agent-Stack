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
const busy = ref(false);
const error = ref("");
const nodeId = ref("");
const registry = ref("");
const imageTag = ref(
  new Date().toISOString().replace(/[-:TZ.]/g, "").slice(0, 14),
);
const outputDir = ref("");
const pushToRegistry = ref(true);
let timer: number | undefined;

const onlineNodes = computed(() => nodes.value.filter((node) => node.status === "online"));
const buildCommands = computed(() =>
  commands.value.filter((command) => command.command_type.includes(".pod_image.build")),
);

function nodeName(id: string): string {
  return nodes.value.find((node) => node.id === id)?.name ?? id;
}

function commandError(command: AgentCommand): string {
  if (!command.error) return "";
  return String(command.error.code ?? command.error.detail ?? command.error);
}

function imageReferences(command: AgentCommand): Array<{ name: string; reference: string }> {
  const result = command.result ?? {};
  const images = result.images;
  if (!images || typeof images !== "object") return [];
  return Object.entries(images as Record<string, unknown>)
    .map(([name, value]) => {
      const item = value && typeof value === "object" ? (value as Record<string, unknown>) : {};
      return { name, reference: String(item.reference ?? "") };
    })
    .filter((item) => item.reference);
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
    if (!onlineNodes.value.some((node) => node.id === nodeId.value)) {
      nodeId.value = onlineNodes.value[0]?.id ?? "";
    }
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Unable to load pod image builders.";
  } finally {
    loading.value = false;
  }
}

async function refreshCommands(): Promise<void> {
  if (!props.tenantId || !props.projectId) return;
  try {
    const page = await getProjectAgentCommands(props.tenantId, props.projectId, { limit: 100 });
    commands.value = page.results;
  } catch {
    // Polling failure must not hide the last known build result.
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

async function build(): Promise<void> {
  if (!nodeId.value) {
    ElMessage.warning(t("Choose an online Agent first."));
    return;
  }
  busy.value = true;
  error.value = "";
  try {
    const node = nodes.value.find((item) => item.id === nodeId.value);
    const action = node?.node_type === "eph_node" ? "eph.pod_image.build" : "target.pod_image.build";
    const payload: Record<string, unknown> = {
      image_tag: imageTag.value.trim(),
      push: pushToRegistry.value,
    };
    if (registry.value.trim()) payload.registry = registry.value.trim();
    if (outputDir.value.trim()) payload.output_dir = outputDir.value.trim();
    const created = await createAgentCommand(nodeId.value, action, payload);
    ElMessage.success(
      tf("Pod image build queued on {0}. The Agent builds all three images and records their digests.", nodeName(nodeId.value)),
    );
    commands.value = [created, ...commands.value.filter((item) => item.id !== created.id)];
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Pod image build dispatch failed.";
  } finally {
    busy.value = false;
  }
}
</script>

<template>
  <section class="pod-images">
    <header class="pod-head">
      <div>
        <p class="eyebrow">{{ t("POD IMAGE FACTORY") }}</p>
        <h2>{{ t("Automatic Pod image builds") }}</h2>
        <p class="pod-sub">
          {{ t("One click builds cloud-control-agent, eph-agent and target-agent from the repository, locks Kubernetes binary versions from the offline manifest and writes digest-pinned image archives plus a release manifest.") }}
        </p>
      </div>
      <el-button plain :loading="loading" @click="load">{{ t("Refresh") }}</el-button>
    </header>

    <el-alert v-if="error" :title="error" type="error" show-icon closable @close="error = ''" />

    <article class="pod-card">
      <div class="pod-card-title">
        <strong>{{ t("Three Agent Pod images") }}</strong>
        <el-tag size="small" effect="plain">linux/amd64</el-tag>
      </div>
      <p class="pod-note">
        {{ t("Includes cloud-control-agent, eph-agent, target-agent, kubectl and clusterctl. The Agent uses the locked Kubernetes versions, builds with docker buildx and returns immutable sha256 references.") }}
      </p>
      <el-select v-model="nodeId" :placeholder="t('Online EPH or Target Agent')" style="width: 100%">
        <el-option
          v-for="node in onlineNodes"
          :key="node.id"
          :label="`${node.name} · ${node.node_type} · ${node.status}`"
          :value="node.id"
        />
      </el-select>
      <el-input v-model="registry" :placeholder="t('Registry prefix, e.g. 10.0.0.10:5000')" clearable />
      <el-input v-model="imageTag" :placeholder="t('Immutable image tag, e.g. 2026.12.08-rc1')" clearable />
      <el-input v-model="outputDir" :placeholder="t('Optional writable output directory on the builder')" clearable />
      <el-checkbox v-model="pushToRegistry">
        {{ t("Push the three images to the registry after the build") }}
      </el-checkbox>
      <p class="pod-note">
        {{ t("Publishing requires registry credentials on the builder. Without it, the command still returns local archives and a manifest.") }}
      </p>
      <el-button type="primary" :loading="busy" :disabled="!onlineNodes.length" @click="build">
        {{ t("Build Pod images") }}
      </el-button>
      <small v-if="!onlineNodes.length">{{ t("No online Agent is available in this project.") }}</small>
    </article>

    <section class="pod-history">
      <div class="pod-history-head">
        <div>
          <h3>{{ t("Pod image build history") }}</h3>
          <p>{{ t("Each build records the three image references, archive paths and manifest path.") }}</p>
        </div>
        <el-tag effect="plain">{{ buildCommands.length }}</el-tag>
      </div>
      <el-empty v-if="!buildCommands.length" :description="t('No Pod image build has been submitted for this project.')" />
      <div v-for="command in buildCommands" v-else :key="command.id" class="pod-run">
        <div class="pod-run-head">
          <strong>{{ nodeName(command.node_id) }}</strong>
          <el-tag :type="command.status === 'succeeded' ? 'success' : command.status === 'failed' ? 'danger' : 'warning'">
            {{ command.status }}
          </el-tag>
          <el-tag v-if="command.result?.pushed" type="success" effect="plain">
            {{ t("Pushed") }}
          </el-tag>
          <span>{{ command.created_at }}</span>
        </div>
        <p v-if="commandError(command)" class="pod-error">{{ commandError(command) }}</p>
        <ul class="pod-refs">
          <li v-for="image in imageReferences(command)" :key="image.name">
            <span>{{ image.name }}</span>
            <code>{{ image.reference }}</code>
          </li>
        </ul>
      </div>
    </section>
  </section>
</template>

<style scoped>
.pod-images { display: grid; gap: 18px; }
.pod-head { display: flex; align-items: flex-start; justify-content: space-between; gap: 16px; }
.eyebrow { margin: 0 0 4px; font-size: 11px; letter-spacing: 0.12em; color: #64748b; }
.pod-head h2 { margin: 0 0 8px; font-size: 22px; color: #0f172a; }
.pod-sub { margin: 0; max-width: 760px; color: #475569; line-height: 1.55; }
.pod-card { display: grid; gap: 12px; max-width: 620px; padding: 18px; border: 1px solid #dbe4ef; border-radius: 14px; background: #fff; box-shadow: 0 10px 24px rgba(15, 23, 42, 0.06); }
.pod-card-title { display: flex; align-items: center; justify-content: space-between; gap: 12px; }
.pod-card-title strong { color: #0f172a; font-size: 16px; }
.pod-note { margin: 0; color: #64748b; font-size: 13px; line-height: 1.55; }
.pod-card small { color: #b45309; }
.pod-history { padding: 18px; border: 1px solid #dbe4ef; border-radius: 14px; background: #fff; }
.pod-history-head { display: flex; align-items: flex-start; justify-content: space-between; gap: 16px; margin-bottom: 12px; }
.pod-history h3 { margin: 0 0 6px; color: #0f172a; }
.pod-history p { margin: 0; color: #64748b; font-size: 13px; }
.pod-run { padding: 12px 0; border-top: 1px solid #eef2f7; }
.pod-run:first-child { border-top: 0; }
.pod-run-head { display: flex; align-items: center; gap: 10px; flex-wrap: wrap; }
.pod-run-head span { color: #64748b; font-size: 12px; }
.pod-error { color: #b42318; margin: 8px 0 0; }
.pod-refs { display: grid; gap: 6px; margin: 10px 0 0; padding: 0; list-style: none; }
.pod-refs li { display: flex; gap: 10px; align-items: baseline; }
.pod-refs span { width: 150px; color: #475569; font-size: 12px; }
.pod-refs code { font-size: 12px; color: #0f172a; word-break: break-all; }
@media (max-width: 760px) { .pod-head { flex-direction: column; } .pod-refs li { flex-direction: column; } }
</style>
