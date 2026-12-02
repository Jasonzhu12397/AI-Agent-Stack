<script setup lang="ts">
import { computed, ref, watch } from "vue";
import {
  createAccountProvider,
  createFakeProvider,
  createOpenAICompatibleProvider,
  createModelConfig,
  getModelConfigs,
  getModelProviders,
  getProviderCatalog,
  linkProviderAccount,
  testModel,
  unlinkProviderAccount,
  updateModelFallback,
  type ModelConfig,
  type ModelProvider,
  type ProviderCatalog,
  type ModelTestResult,
} from "../services/api";

const props = defineProps<{ tenantId: string }>();
const providers = ref<ModelProvider[]>([]);
const models = ref<ModelConfig[]>([]);
const routingCandidates = ref<ModelConfig[]>([]);
const selectedProviderId = ref("");
const providerName = ref("Local Fake Provider");
const fakeResponse = ref("Hello. I am the local test model.");
const modelName = ref("fake-chat");
const modelDisplayName = ref("Fake Chat");
const openAIProviderName = ref("Local Ollama");
const openAIBaseUrl = ref("http://ollama:11434/v1");
const openAICredentialRef = ref("");
const embeddingModelName = ref("nomic-embed-text");
const embeddingDisplayName = ref("Local Embeddings");
const testPrompt = ref("Explain what an AI Agent is in one sentence.");
const testResult = ref<ModelTestResult | null>(null);
const error = ref("");
const busy = ref(false);
const catalog = ref<ProviderCatalog | null>(null);
const presetKey = ref("openai");
const linkedAccountLabel = ref("");
const accountCredentialRef = ref("");
const selectedPreset = computed(
  () => catalog.value?.presets.find((preset) => preset.key === presetKey.value) ?? null,
);
const selectedProvider = computed(
  () => providers.value.find((provider) => provider.id === selectedProviderId.value) ?? null,
);

async function loadCatalog(): Promise<void> {
  if (!props.tenantId) {
    catalog.value = null;
    return;
  }
  try {
    catalog.value = await getProviderCatalog(props.tenantId);
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Unable to load the platform catalogue.";
  }
}

async function addAccountProvider(): Promise<void> {
  const preset = selectedPreset.value;
  if (!props.tenantId || !preset) return;
  busy.value = true;
  error.value = "";
  try {
    const provider = await createAccountProvider(
      props.tenantId,
      preset.key,
      `${preset.label} (my account)`,
    );
    providers.value = [...providers.value, provider].sort((left, right) =>
      left.name.localeCompare(right.name),
    );
    selectedProviderId.value = provider.id;
    const defaultModel = preset.models[0];
    if (defaultModel) {
      try {
        const model = await createModelConfig(
          props.tenantId,
          provider.id,
          defaultModel.model_name,
          defaultModel.display_name,
        );
        models.value = [model];
        routingCandidates.value = [model, ...routingCandidates.value];
        modelName.value = defaultModel.model_name;
        modelDisplayName.value = defaultModel.display_name;
      } catch (cause) {
        error.value = cause instanceof Error
          ? `Provider added, but its default model could not be created: ${cause.message}`
          : "Provider added, but its default model could not be created.";
      }
    }
    await loadRoutingCandidates();
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Unable to add the platform.";
  } finally {
    busy.value = false;
  }
}

async function linkAccount(): Promise<void> {
  if (!props.tenantId || !selectedProvider.value) return;
  busy.value = true;
  error.value = "";
  try {
    const account = await linkProviderAccount(
      props.tenantId,
      selectedProvider.value.id,
      accountCredentialRef.value.trim(),
      linkedAccountLabel.value.trim(),
    );
    applyAccount(selectedProvider.value.id, account);
    accountCredentialRef.value = "";
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Unable to link your account.";
  } finally {
    busy.value = false;
  }
}

async function unlinkAccount(): Promise<void> {
  if (!props.tenantId || !selectedProvider.value) return;
  busy.value = true;
  error.value = "";
  try {
    const account = await unlinkProviderAccount(props.tenantId, selectedProvider.value.id);
    applyAccount(selectedProvider.value.id, account);
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Unable to unlink your account.";
  } finally {
    busy.value = false;
  }
}

function quotaPercent(account: NonNullable<ModelProvider["account"]>): number {
  if (!account.free_daily_tokens) return 100;
  return Math.min(100, Math.round((account.used_today / account.free_daily_tokens) * 100));
}

function applyAccount(providerId: string, account: NonNullable<ModelProvider["account"]>): void {
  providers.value = providers.value.map((provider) =>
    provider.id === providerId
      ? {
          ...provider,
          account: {
            linked: account.linked,
            account_label: account.account_label ?? "",
            linked_at: account.linked_at ?? null,
            free_daily_tokens: account.free_daily_tokens,
            used_today: account.used_today,
            remaining_today: account.remaining_today,
            exhausted: account.exhausted,
          },
        }
      : provider,
  );
}

async function loadProviders(): Promise<void> {
  if (!props.tenantId) {
    providers.value = [];
    models.value = [];
    return;
  }
  try {
    providers.value = await getModelProviders(props.tenantId);
    if (!providers.value.some((provider) => provider.id === selectedProviderId.value)) {
      selectedProviderId.value = providers.value[0]?.id ?? "";
    }
    await loadRoutingCandidates();
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Unable to load model providers.";
  }
}

async function loadModels(): Promise<void> {
  if (!props.tenantId || !selectedProviderId.value) {
    models.value = [];
    return;
  }
  try {
    models.value = await getModelConfigs(props.tenantId, selectedProviderId.value);
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Unable to load models.";
  }
}

async function loadRoutingCandidates(): Promise<void> {
  if (!props.tenantId || !providers.value.length) {
    routingCandidates.value = [];
    return;
  }
  const lists = await Promise.all(
    providers.value.map((provider) =>
      getModelConfigs(props.tenantId, provider.id).catch(() => [] as ModelConfig[]),
    ),
  );
  routingCandidates.value = lists.flat();
}

function fallbackCandidatesFor(model: ModelConfig): ModelConfig[] {
  return routingCandidates.value.filter(
    (candidate) =>
      candidate.id !== model.id &&
      candidate.capabilities.includes("chat") &&
      (candidate.enabled ?? true),
  );
}

async function setFallback(model: ModelConfig, fallbackModelId: string): Promise<void> {
  busy.value = true;
  error.value = "";
  try {
    const updated = await updateModelFallback(
      props.tenantId,
      model.id,
      fallbackModelId || null,
    );
    models.value = models.value.map((item) => (item.id === updated.id ? updated : item));
    routingCandidates.value = routingCandidates.value.map((item) =>
      item.id === updated.id ? updated : item,
    );
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Unable to set the fallback model.";
  } finally {
    busy.value = false;
  }
}

async function addFakeProvider(): Promise<void> {
  busy.value = true;
  error.value = "";
  try {
    const provider = await createFakeProvider(
      props.tenantId,
      providerName.value.trim(),
      fakeResponse.value,
    );
    providers.value = [...providers.value, provider];
    selectedProviderId.value = provider.id;
    await loadRoutingCandidates();
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Unable to create provider.";
  } finally {
    busy.value = false;
  }
}

async function addOpenAIProvider(): Promise<void> {
  busy.value = true;
  error.value = "";
  try {
    const provider = await createOpenAICompatibleProvider(
      props.tenantId,
      openAIProviderName.value.trim(),
      openAIBaseUrl.value.trim(),
      openAICredentialRef.value.trim(),
    );
    providers.value = [...providers.value, provider];
    selectedProviderId.value = provider.id;
    await loadRoutingCandidates();
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Unable to create model provider.";
  } finally {
    busy.value = false;
  }
}

async function addEmbeddingModel(): Promise<void> {
  if (!selectedProvider.value || selectedProvider.value.provider_type === "fake") return;
  busy.value = true;
  error.value = "";
  try {
    const model = await createModelConfig(
      props.tenantId,
      selectedProviderId.value,
      embeddingModelName.value.trim(),
      embeddingDisplayName.value.trim(),
      ["embeddings"],
    );
    models.value = [model, ...models.value];
    routingCandidates.value = [model, ...routingCandidates.value];
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Unable to create embedding model.";
  } finally {
    busy.value = false;
  }
}

async function addModel(): Promise<void> {
  if (!selectedProviderId.value) return;
  busy.value = true;
  error.value = "";
  try {
    const model = await createModelConfig(
      props.tenantId,
      selectedProviderId.value,
      modelName.value.trim(),
      modelDisplayName.value.trim(),
    );
    models.value = [model, ...models.value];
    routingCandidates.value = [model, ...routingCandidates.value];
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Unable to create model.";
  } finally {
    busy.value = false;
  }
}

async function runModelTest(model: ModelConfig): Promise<void> {
  busy.value = true;
  error.value = "";
  testResult.value = null;
  try {
    testResult.value = await testModel(props.tenantId, model.id, testPrompt.value);
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Model test failed.";
  } finally {
    busy.value = false;
  }
}

watch(
  () => props.tenantId,
  () => {
    void loadProviders();
    void loadCatalog();
  },
  { immediate: true },
);
watch(selectedProviderId, () => void loadModels());
</script>

<template>
  <section class="model-manager">
    <div class="task-panel-heading">
      <div>
        <p class="eyebrow">MODEL GATEWAY</p>
        <h3>Model manager</h3>
        <p class="task-note">Connect a provider, add a model, and test it. Advanced settings stay out of the way.</p>
      </div>
      <el-tag type="info" effect="plain">{{ providers.length }} providers</el-tag>
    </div>

    <el-alert
      v-if="error"
      :title="error"
      type="error"
      :closable="true"
      show-icon
      @close="error = ''"
    />

    <div v-if="tenantId" class="model-manager-simple">
      <div class="model-manager-form">
        <h4>1. Choose a provider</h4>
        <el-select
          v-model="selectedProviderId"
          placeholder="Select a provider"
          class="full-width"
          clearable
        >
          <el-option
            v-for="provider in providers"
            :key="provider.id"
            :label="`${provider.name} · ${provider.provider_type}${provider.auth_mode === 'user_account' ? ' · personal' : ''}`"
            :value="provider.id"
          />
        </el-select>
        <el-empty
          v-if="!providers.length"
          description="No providers yet. Add one below to get started."
          :image-size="56"
        />
      </div>

      <div
        v-if="selectedProvider?.auth_mode === 'user_account'"
        class="model-manager-form"
      >
        <h4>Connect your API account</h4>
        <p class="task-note">
          Add the server-side environment variable reference configured by your operator.
          The API key itself is never sent to or stored by the browser.
        </p>
        <el-input
          v-model="accountCredentialRef"
          placeholder="Credential reference, e.g. env:PLATFORM_OPENAI_KEY"
        />
        <el-input v-model="linkedAccountLabel" placeholder="Account label (optional)" />
        <div class="byo-actions">
          <el-button
            type="success"
            :loading="busy"
            :disabled="!accountCredentialRef.trim()"
            @click="linkAccount"
          >{{ selectedProvider.account?.linked ? "Update account" : "Connect account" }}</el-button>
          <el-button
            v-if="selectedProvider.account?.linked"
            :loading="busy"
            @click="unlinkAccount"
          >Disconnect</el-button>
        </div>
        <div v-if="selectedProvider.account" class="byo-quota">
          <el-tag :type="selectedProvider.account.exhausted ? 'danger' : 'success'" effect="dark">
            {{ selectedProvider.account.linked ? "Connected" : "Not connected" }}
          </el-tag>
          <span>
            {{ selectedProvider.account.used_today }} /
            {{ selectedProvider.account.free_daily_tokens }} tokens used today
          </span>
          <el-progress
            :percentage="quotaPercent(selectedProvider.account)"
            :status="selectedProvider.account.exhausted ? 'exception' : 'success'"
            :stroke-width="10"
          />
        </div>
      </div>

      <div v-if="selectedProvider" class="model-manager-form">
        <h4>2. Add a chat model</h4>
        <div class="model-manager-model-inputs">
          <el-input v-model="modelName" placeholder="Model ID, e.g. gpt-4.1-mini" />
          <el-input v-model="modelDisplayName" placeholder="Display name" />
          <el-button
            type="primary"
            :disabled="!modelName.trim() || !modelDisplayName.trim()"
            :loading="busy"
            @click="addModel"
          >Add model</el-button>
        </div>
      </div>

      <div v-if="models.length" class="model-manager-form">
        <h4>3. Your models</h4>
        <div v-for="model in models" :key="model.id" class="model-row">
          <div>
            <strong>{{ model.display_name }}</strong>
            <p>{{ model.model_name }} · v{{ model.version }}</p>
          </div>
          <div class="model-row-actions">
            <el-select
              v-if="model.capabilities.includes('chat')"
              :model-value="model.fallback_model ?? ''"
              size="small"
              placeholder="No fallback"
              class="fallback-select"
              @change="(value: string) => setFallback(model, value)"
            >
              <el-option label="No fallback" value="" />
              <el-option
                v-for="candidate in fallbackCandidatesFor(model)"
                :key="candidate.id"
                :label="candidate.display_name"
                :value="candidate.id"
              />
            </el-select>
            <el-button
              v-if="model.capabilities.includes('chat')"
              size="small"
              :loading="busy"
              @click="runModelTest(model)"
            >Test</el-button>
          </div>
        </div>
      </div>

      <details class="model-manager-advanced" :open="!providers.length">
        <summary>Add or manage providers</summary>
        <div class="model-manager-advanced-content">
          <div class="model-manager-form">
            <h4>OpenAI-compatible provider</h4>
            <el-input v-model="openAIProviderName" placeholder="Provider name, e.g. Local Ollama" />
            <el-input v-model="openAIBaseUrl" placeholder="Base URL, e.g. http://ollama:11434/v1" />
            <el-input
              v-model="openAICredentialRef"
              placeholder="Credential reference, e.g. env:OLLAMA_KEY (optional locally)"
            />
            <el-button
              type="primary"
              plain
              :loading="busy"
              :disabled="!openAIProviderName.trim() || !openAIBaseUrl.trim()"
              @click="addOpenAIProvider"
            >Add provider</el-button>
            <p class="task-note">Use a server-side env: reference for credentials. Never paste API keys into this form.</p>
          </div>

          <details class="model-manager-nested">
            <summary>Local test provider</summary>
            <div class="model-manager-advanced-content">
              <el-input v-model="providerName" placeholder="Provider name" />
              <el-input v-model="fakeResponse" type="textarea" :rows="2" placeholder="Test model response" />
              <el-button type="primary" plain :loading="busy" @click="addFakeProvider">Add test provider</el-button>
            </div>
          </details>

          <details class="model-manager-nested">
            <summary>Use my platform account</summary>
            <div class="model-manager-advanced-content">
              <p class="task-note">
                Link an eligible OpenAI, Google, DeepSeek or Qwen account. Usage and allowance depend on the provider.
              </p>
              <el-select v-model="presetKey" class="full-width">
                <el-option
                  v-for="preset in catalog?.presets ?? []"
                  :key="preset.key"
                  :label="preset.label"
                  :value="preset.key"
                />
              </el-select>
              <el-button
                type="primary"
                plain
                :loading="busy"
                :disabled="!selectedPreset"
                @click="addAccountProvider"
              >Add {{ selectedPreset?.label ?? "platform" }}</el-button>

            </div>
          </details>

          <details class="model-manager-nested">
            <summary>Embedding model (knowledge base)</summary>
            <div class="model-manager-advanced-content">
              <el-input v-model="embeddingModelName" placeholder="Embedding model ID" />
              <el-input v-model="embeddingDisplayName" placeholder="Display name" />
              <el-button
                type="success"
                plain
                :disabled="!selectedProvider || selectedProvider.provider_type === 'fake'"
                :loading="busy"
                @click="addEmbeddingModel"
              >Add embedding model</el-button>
              <p class="task-note">Requires a selected OpenAI-compatible provider.</p>
            </div>
          </details>
        </div>
      </details>
    </div>

    <div v-if="testResult" class="model-test-result">
      <div class="model-test-meta">
        <el-tag type="success">Connection successful</el-tag>
        <span>{{ testResult.provider }} / {{ testResult.model }}</span>
        <span>{{ testResult.latency_ms }} ms</span>
      </div>
      <p>{{ testResult.content }}</p>
      <span class="task-note">Tokens: {{ testResult.input_tokens }} input / {{ testResult.output_tokens }} output</span>
    </div>
  </section>
</template>

<style scoped>
.model-manager-simple {
  display: grid;
  gap: 16px;
}

.model-manager-model-inputs {
  display: grid;
  grid-template-columns: minmax(0, 1fr) minmax(0, 1fr) auto;
  gap: 10px;
  align-items: start;
}

.model-manager-advanced,
.model-manager-nested {
  border: 1px solid var(--el-border-color, #dcdfe6);
  border-radius: 8px;
  padding: 12px 14px;
  background: var(--el-bg-color, #fff);
}

.model-manager-advanced > summary,
.model-manager-nested > summary {
  cursor: pointer;
  font-weight: 600;
  color: var(--el-text-color-regular, #606266);
}

.model-manager-advanced-content {
  display: grid;
  gap: 12px;
  padding-top: 14px;
}

.model-manager-nested {
  background: var(--el-fill-color-lighter, #fafafa);
}

.model-row-actions {
  display: flex;
  align-items: center;
  gap: 8px;
}

.fallback-select {
  width: 220px;
}

@media (max-width: 760px) {
  .model-manager-model-inputs {
    grid-template-columns: 1fr;
  }

  .model-row {
    align-items: flex-start;
    flex-direction: column;
  }

  .model-row-actions {
    width: 100%;
    flex-wrap: wrap;
  }

  .fallback-select {
    width: min(100%, 220px);
  }
}
</style>
