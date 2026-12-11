<script setup lang="ts">
import { onMounted, onUnmounted, ref, watch } from "vue";
import {
  createKnowledgeBase,
  createKnowledgeDocument,
  deleteKnowledgeDocument,
  getKnowledgeBases,
  getKnowledgeDocuments,
  getKnowledgeVault,
  searchKnowledge,
  uploadKnowledgeDocument,
  getModelConfigs,
  getModelProviders,
  retryKnowledgeDocument,
  type KnowledgeBase,
  type KnowledgeDocument,
  type KnowledgeSearchHit,
  type KnowledgeVault,
  type ModelConfig,
} from "../services/api";
import { t } from "../i18n";
import { getKnowledgeDocumentError, getKnowledgeDocumentStatus } from "../domain/knowledgeDocument";

const props = defineProps<{ tenantId: string; projectId: string }>();
const bases = ref<KnowledgeBase[]>([]);
const vault = ref<KnowledgeVault | null>(null);
const docs = ref<KnowledgeDocument[]>([]);
const models = ref<ModelConfig[]>([]);
const baseId = ref("");
const modelId = ref("");
const name = ref("Operations knowledge");
const slug = ref("operations");
const title = ref("");
const content = ref("");
const error = ref("");
const busy = ref(false);
const deletingDocumentId = ref("");
const fileInput = ref<HTMLInputElement | null>(null);
const uploadFile = ref<File | null>(null);
const uploadTitle = ref("");
const uploading = ref(false);
const MAX_UPLOAD_BYTES = 8 * 1024 * 1024;
let timer: number | undefined;
const retrievalQuery = ref("");
const retrievalHits = ref<KnowledgeSearchHit[]>([]);
const retrievalBusy = ref(false);
const retrievalError = ref("");

async function runRetrieval(): Promise<void> {
  if (!baseId.value || !retrievalQuery.value.trim()) return;
  retrievalBusy.value = true;
  retrievalError.value = "";
  try {
    const result = await searchKnowledge(
      props.tenantId,
      props.projectId,
      baseId.value,
      retrievalQuery.value.trim(),
    );
    retrievalHits.value = result.results;
  } catch (cause) {
    retrievalError.value = cause instanceof Error ? cause.message : "Retrieval failed.";
    retrievalHits.value = [];
  } finally {
    retrievalBusy.value = false;
  }
}

async function loadDocs(): Promise<void> {
  if (!baseId.value) {
    docs.value = [];
    return;
  }
  try {
    docs.value = (await getKnowledgeDocuments(baseId.value)).results;
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Unable to load documents.";
  }
}

async function load(): Promise<void> {
  if (!props.tenantId || !props.projectId) return;
  try {
    const [basePage, providers, vaultPage] = await Promise.all([
      getKnowledgeBases(props.tenantId, props.projectId),
      getModelProviders(props.tenantId),
      getKnowledgeVault(props.tenantId, props.projectId),
    ]);
    bases.value = basePage.results;
    vault.value = vaultPage;
    baseId.value = bases.value[0]?.id ?? "";
    const pages = await Promise.all(
      providers.map((provider) => getModelConfigs(props.tenantId, provider.id)),
    );
    models.value = pages.flat().filter((model) => model.capabilities.includes("embeddings"));
    modelId.value = models.value[0]?.id ?? "";
    await loadDocs();
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Unable to load knowledge data.";
  }
}

async function addBase(): Promise<void> {
  if (!modelId.value) return;
  busy.value = true;
  error.value = "";
  try {
    const item = await createKnowledgeBase(props.tenantId, props.projectId, {
      name: name.value.trim(),
      slug: slug.value.trim(),
      description: "",
      embedding_model_id: modelId.value,
      chunk_size: 1200,
      chunk_overlap: 160,
    });
    bases.value = [...bases.value, item];
    baseId.value = item.id;
    await loadDocs();
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Unable to create knowledge base.";
  } finally {
    busy.value = false;
  }
}

async function addDocument(): Promise<void> {
  if (!baseId.value || !title.value.trim() || !content.value.trim()) return;
  busy.value = true;
  error.value = "";
  try {
    await createKnowledgeDocument(baseId.value, title.value.trim(), content.value);
    title.value = "";
    content.value = "";
    await loadDocs();
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Unable to queue ingestion.";
  } finally {
    busy.value = false;
  }
}



function chooseUploadFile(): void {
  fileInput.value?.click();
}

function onUploadFilePicked(event: Event): void {
  const input = event.target as HTMLInputElement;
  const picked = input.files?.[0] ?? null;
  error.value = "";
  if (picked && picked.size > MAX_UPLOAD_BYTES) {
    error.value = "Files must be 8 MB or smaller.";
    uploadFile.value = null;
    uploadTitle.value = "";
    input.value = "";
    return;
  }
  uploadFile.value = picked;
  uploadTitle.value = picked ? picked.name.replace(/\.[^.]+$/, "") : "";
}

async function uploadDocument(): Promise<void> {
  if (!baseId.value || !uploadFile.value) return;
  uploading.value = true;
  error.value = "";
  try {
    await uploadKnowledgeDocument(baseId.value, uploadFile.value, uploadTitle.value);
    uploadFile.value = null;
    uploadTitle.value = "";
    if (fileInput.value) fileInput.value.value = "";
    await loadDocs();
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Unable to upload the document.";
  } finally {
    uploading.value = false;
  }
}

async function retryDocument(document: KnowledgeDocument): Promise<void> {
  if (busy.value || deletingDocumentId.value || document.status !== "failed") return;
  busy.value = true;
  error.value = "";
  try {
    await retryKnowledgeDocument(document.id);
    await loadDocs();
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Unable to retry document ingestion.";
    await loadDocs();
  } finally {
    busy.value = false;
  }
}

async function deleteDocument(document: KnowledgeDocument): Promise<void> {
  if (deletingDocumentId.value || busy.value) return;
  if (!window.confirm(`Delete "${document.title}" and its indexed vectors?`)) return;
  deletingDocumentId.value = document.id;
  error.value = "";
  try {
    await deleteKnowledgeDocument(document.id);
    docs.value = docs.value.filter((item) => item.id !== document.id);
    const base = bases.value.find((item) => item.id === baseId.value);
    if (base && base.document_count > 0) base.document_count -= 1;
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Unable to delete document.";
    await loadDocs();
  } finally {
    deletingDocumentId.value = "";
  }
}

watch(baseId, () => void loadDocs());
watch(() => [props.tenantId, props.projectId], () => void load());
onMounted(() => {
  void load();
  timer = window.setInterval(() => void loadDocs(), 5000);
});
onUnmounted(() => {
  if (timer !== undefined) window.clearInterval(timer);
});
</script>

<template>
  <section class="agent-studio">
    <div class="task-panel-heading">
      <div><p class="eyebrow">RAG KNOWLEDGE</p><h3>Knowledge bases</h3></div>
      <el-tag type="info" effect="plain">{{ bases.length }} bases</el-tag>
    </div>
    <section v-if="vault" class="vault-hero">
      <div class="vault-copy">
        <p class="eyebrow">SHARED PROJECT VAULT</p>
        <h3>{{ t("One vault, every agent") }}</h3>
        <p>{{ t("Agents read the same notes, canvases and database records; writes go through one audited document contract.") }}</p>
      </div>
      <div class="vault-stats">
        <span><b>{{ vault.document_count }}</b> {{ t("records") }}</span>
        <span><b>{{ vault.knowledge_base_count }}</b> {{ t("shards") }}</span>
        <span><b>{{ vault.agents.length }}</b> {{ t("agents") }}</span>
      </div>
      <div class="vault-agents">
        <span class="vault-label">{{ t("Agent connectors") }}</span>
        <router-link
          v-for="agent in vault.agents"
          :key="agent.id"
          to="/external-ai"
          class="vault-agent"
          :class="{ 'is-offline': !agent.enabled || agent.last_status !== 'online' }"
        >{{ agent.name }} · {{ agent.last_status || t("unverified") }}</router-link>
        <span v-if="!vault.agents.length" class="vault-empty">{{ t("No external agent is connected yet") }}</span>
        <router-link to="/external-ai" class="vault-connect">{{ t("Connect an agent") }} ↗</router-link>
      </div>
      <div class="vault-tools">
        <span v-for="tool in vault.mcp_tools" :key="tool">{{ tool }}</span>
      </div>
      <div v-if="vault.recent_documents.length" class="vault-recent">
        <div class="vault-recent-head">
          <span class="vault-label">{{ t("Recent vault records") }}</span>
          <span>{{ t("Newest across every shard, written by agents or people.") }}</span>
        </div>
        <ul>
          <li v-for="record in vault.recent_documents" :key="record.id">
            <span class="vault-kind" :data-kind="record.kind">{{ t(record.kind) }}</span>
            <div>
              <strong>{{ record.title }}</strong>
              <p>{{ record.preview }}</p>
            </div>
            <small>{{ t(record.status) }} · {{ record.source }}</small>
          </li>
        </ul>
      </div>
    </section>
    <el-alert v-if="error" :title="error" type="error" :closable="true" @close="error = ''" />
    <el-empty v-if="!projectId" description="Select a project first" :image-size="72" />
    <template v-else>
      <div class="agent-builder-grid">
        <div class="agent-builder-form">
          <h4>Create knowledge base</h4>
          <el-input v-model="name" placeholder="Name" />
          <el-input v-model="slug" placeholder="Slug" />
          <el-select v-model="modelId" placeholder="Embedding model" class="full-width">
            <el-option
              v-for="model in models"
              :key="model.id"
              :label="model.display_name"
              :value="model.id"
            />
          </el-select>
          <el-button type="primary" :disabled="!modelId" :loading="busy" @click="addBase">
            Create base
          </el-button>
        </div>
        <div class="agent-builder-form">
          <h4>Ingest text</h4>
          <el-select v-model="baseId" placeholder="Knowledge base" class="full-width">
            <el-option v-for="item in bases" :key="item.id" :label="item.name" :value="item.id" />
          </el-select>
          <el-input v-model="title" placeholder="Document title" />
          <el-input
            v-model="content"
            type="textarea"
            :rows="6"
            maxlength="1000000"
            show-word-limit
            placeholder="Paste a runbook or document (up to 1 MB)."
          />
          <el-button
            type="success"
            :disabled="!baseId || !title.trim() || !content.trim()"
            :loading="busy"
            @click="addDocument"
          >Queue ingestion</el-button>
        </div>
        <div class="agent-builder-form">
          <h4>Upload a file</h4>
          <el-select v-model="baseId" placeholder="Knowledge base" class="full-width">
            <el-option v-for="item in bases" :key="item.id" :label="item.name" :value="item.id" />
          </el-select>
          <input
            ref="fileInput"
            type="file"
            class="hidden-file-input"
            accept=".txt,.md,.markdown,.csv,.tsv,.json,.yaml,.yml,.log,.pdf,.docx,.xlsx,.xls,.ods"
            @change="onUploadFilePicked"
          />
          <el-button :disabled="!baseId || uploading" @click="chooseUploadFile">
            {{ uploadFile ? uploadFile.name : "Choose a file (8 MB max)" }}
          </el-button>
          <el-input v-model="uploadTitle" placeholder="Document title (defaults to the file name)" />
          <el-button
            type="success"
            :disabled="!baseId || !uploadFile"
            :loading="uploading"
            @click="uploadDocument"
          >Upload and ingest</el-button>
          <small class="upload-hint">Text, Markdown, CSV, JSON, YAML, PDF, DOCX, XLSX, XLS and ODS are extracted before ingestion.</small>
        </div>
      </div>
      <h4>Documents</h4>
      <el-table v-if="docs.length" :data="docs" size="small">
        <el-table-column prop="title" label="Document" min-width="180" />
        <el-table-column label="Status" width="120">
          <template #default="{ row }">
            <el-tag :type="getKnowledgeDocumentStatus(row.status).type" effect="light">
              {{ getKnowledgeDocumentStatus(row.status).label }}
            </el-tag>
          </template>
        </el-table-column>
        <el-table-column prop="chunk_count" label="Chunks" width="90" />
        <el-table-column label="Failure reason" min-width="220">
          <template #default="{ row }">
            <el-text v-if="getKnowledgeDocumentError(row.error)" type="danger" size="small">
              {{ getKnowledgeDocumentError(row.error) }}
            </el-text>
            <span v-else>—</span>
          </template>
        </el-table-column>
        <el-table-column label="Actions" width="190" fixed="right">
          <template #default="{ row }">
            <el-button
              v-if="row.status === 'failed'"
              type="warning"
              text
              :disabled="Boolean(deletingDocumentId) || busy"
              @click="retryDocument(row)"
            >
              Retry
            </el-button>
            <el-button
              type="danger"
              text
              :loading="deletingDocumentId === row.id"
              :disabled="Boolean(deletingDocumentId) || busy"
              @click="deleteDocument(row)"
            >
              Delete
            </el-button>
          </template>
        </el-table-column>
      </el-table>
      <el-empty v-else description="No documents yet" :image-size="72" />
      <h4>Retrieval test</h4>
      <div class="retrieval-bar">
        <el-select v-model="baseId" placeholder="Knowledge base" style="width: 220px">
          <el-option v-for="item in bases" :key="item.id" :label="item.name" :value="item.id" />
        </el-select>
        <el-input
          v-model="retrievalQuery"
          placeholder="Query the same hybrid retriever the chat path uses"
          @keyup.enter="runRetrieval"
        />
        <el-button
          type="primary"
          :disabled="!baseId || !retrievalQuery.trim()"
          :loading="retrievalBusy"
          @click="runRetrieval"
        >Search</el-button>
      </div>
      <el-alert v-if="retrievalError" :title="retrievalError" type="error" :closable="false" />
      <el-table v-if="retrievalHits.length" :data="retrievalHits" size="small">
        <el-table-column label="Score" width="90">
          <template #default="{ row }">{{ row.score?.toFixed(4) ?? "—" }}</template>
        </el-table-column>
        <el-table-column label="Chunk" min-width="420">
          <template #default="{ row }">{{ row.text ?? row.content ?? "—" }}</template>
        </el-table-column>
        <el-table-column prop="document_id" label="Document" width="180" show-overflow-tooltip />
      </el-table>
      <el-empty v-else-if="retrievalQuery && !retrievalBusy && !retrievalError" description="No chunks matched" :image-size="60" />
      <p class="task-note">Worker ingestion stores chunks in Qdrant. Retrieval results are read from that index, never mocked.</p>
    </template>
  </section>
</template>

<style scoped>
.hidden-file-input { display: none; }
.upload-hint { color: #8d99b8; font-size: 12px; line-height: 1.5; }
.vault-hero {
  border: 1px solid rgba(124, 92, 255, 0.28);
  border-radius: 14px;
  padding: 18px;
  margin: 14px 0;
  background:
    radial-gradient(circle at 88% 10%, rgba(138, 92, 246, 0.18), transparent 42%),
    linear-gradient(135deg, rgba(22, 25, 45, 0.96), rgba(12, 16, 30, 0.96));
  color: #eef1ff;
  display: grid;
  gap: 12px;
}
.vault-copy { display: grid; gap: 6px; }
.vault-copy h3 { margin: 0; font-size: 20px; letter-spacing: -0.02em; }
.vault-copy p:not(.eyebrow) { margin: 0; max-width: 720px; color: #aab4d4; font-size: 13px; }
.vault-stats { display: flex; gap: 18px; color: #c9d0ea; font-size: 12px; }
.vault-stats b { color: #d7ff67; font-size: 18px; margin-right: 4px; }
.vault-agents { display: flex; flex-wrap: wrap; align-items: center; gap: 8px; }
.vault-label { color: #8d99b8; font-size: 11px; text-transform: uppercase; letter-spacing: 0.12em; }
.vault-recent { border-top: 1px solid rgba(124, 92, 255, 0.22); padding-top: 12px; display: grid; gap: 8px; }
.vault-recent-head { display: flex; flex-wrap: wrap; align-items: baseline; gap: 10px; }
.vault-recent-head span:not(.vault-label) { color: #8d99b8; font-size: 12px; }
.vault-recent ul { margin: 0; padding: 0; list-style: none; display: grid; gap: 6px; }
.vault-recent li { display: grid; grid-template-columns: 72px minmax(0, 1fr) auto; align-items: center; gap: 10px; padding: 8px 10px; border: 1px solid rgba(124, 92, 255, 0.18); border-radius: 10px; background: rgba(18, 16, 39, 0.55); }
.vault-kind { justify-self: start; border-radius: 6px; padding: 2px 7px; font-size: 10px; letter-spacing: 0.08em; text-transform: uppercase; color: #d7ff67; border: 1px solid rgba(215, 255, 103, 0.35); }
.vault-kind[data-kind="canvas"] { color: #b9a5ff; border-color: rgba(185, 165, 255, 0.45); }
.vault-kind[data-kind="database"] { color: #68d6ff; border-color: rgba(104, 214, 255, 0.45); }
.vault-recent strong { display: block; color: #eee9ff; font-size: 13px; }
.vault-recent p { margin: 2px 0 0; color: #8d99b8; font-size: 12px; overflow: hidden; display: -webkit-box; -webkit-line-clamp: 2; -webkit-box-orient: vertical; }
.vault-recent small { color: #8d99b8; font-size: 11px; white-space: nowrap; }
.vault-agent, .vault-connect {
  border: 1px solid rgba(124, 92, 255, 0.55);
  border-radius: 999px;
  padding: 5px 10px;
  color: #eee9ff;
  text-decoration: none;
  font-size: 12px;
}
.vault-agent.is-offline { opacity: 0.58; }
.vault-connect { color: #7f8cff; }
.vault-empty { color: #8d99b8; font-size: 12px; }
.vault-tools { display: flex; flex-wrap: wrap; gap: 6px; }
.vault-tools span {
  font-family: ui-monospace, monospace;
  font-size: 10px;
  color: #9fb0ff;
  border: 1px solid rgba(124, 92, 255, 0.25);
  border-radius: 6px;
  padding: 3px 6px;
}
</style>
