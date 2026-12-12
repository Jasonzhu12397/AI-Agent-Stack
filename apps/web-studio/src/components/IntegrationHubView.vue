<script setup lang="ts">
/**
 * Connector hub backed by the same agent-plugin definitions the chat composer
 * reads. The earlier screen listed a separate legacy plugin table, so a console
 * with seven working connectors showed "0 definitions" and offered an install
 * button for connectors the chat already had.
 */
import { computed, onMounted, ref, watch } from "vue";
import { t } from "../i18n";
import PluginStudioDialog from "./PluginStudioDialog.vue";
import PlatformAccountsPanel from "./PlatformAccountsPanel.vue";
import McpToolPanel from "./McpToolPanel.vue";
import PluginOAuthPanel from "./PluginOAuthPanel.vue";
import {
  activateAgentPluginVersion,
  completeAgentPluginOAuth,
  getAgentPluginDefinitions,
  getAgentPluginInstallations,
  getAgentPluginVersions,
  getProjectAgentCapabilities,
  installAgentPlugin,
  invokeAgentPluginCapability,
  rotateAgentPluginCredential,
  setAgentPluginEnabled,
  setAgentPluginInstallationStatus,
  type AgentPluginDefinition,
  type AgentPluginInstallation,
  type AgentPluginManifestCapability,
  type AgentPluginVersion,
  type InstalledAgentCapability,
} from "../services/api";

const props = defineProps<{ tenantId: string; projectId: string }>();

const definitions = ref<AgentPluginDefinition[]>([]);
const installations = ref<AgentPluginInstallation[]>([]);
const capabilities = ref<InstalledAgentCapability[]>([]);
const selectedId = ref("");
const granted = ref<string[]>([]);
const credentialRef = ref("");
const loading = ref(false);
const submitting = ref(false);
const error = ref("");
const info = ref("");
const studioOpen = ref(false);
const pluginOauthCredential = ref("");
const runCapability = ref("");
const runArgs = ref("{}");
const advancedRunArgs = ref(false);
const runFormValues = ref<Record<string, unknown>>({});
const runBusy = ref(false);
const runOutput = ref("");
const runError = ref("");
const rotateOpen = ref(false);
const activeCategory = ref("All");
const rotateRef = ref("");
const versions = ref<AgentPluginVersion[]>([]);
const versionsBusy = ref(false);

const selected = computed(
  () => definitions.value.find((item) => item.id === selectedId.value) ?? null,
);
const selectedInstallation = computed(() => {
  if (!selected.value) return null;
  return (
    installations.value.find(
      (item) => item.plugin?.id === selected.value?.id && item.status !== "uninstalled",
    ) ?? null
  );
});
const installedCount = computed(
  () => installations.value.filter((item) => item.status !== "uninstalled").length,
);
function catalogMeta(definition: AgentPluginDefinition) {
  return definition.manifest?.catalog ?? {};
}

const categoryFilters = computed<string[]>(() => {
  const seen: string[] = [];
  for (const definition of definitions.value) {
    const category = catalogMeta(definition).category;
    if (category && !seen.includes(category)) seen.push(category);
  }
  return ["All", ...seen];
});

const visibleDefinitions = computed(() =>
  activeCategory.value === "All"
    ? definitions.value
    : definitions.value.filter(
        (definition) => catalogMeta(definition).category === activeCategory.value,
      ),
);

function isProvisioned(definition: AgentPluginDefinition): boolean {
  return catalogMeta(definition).availability !== "unprovisioned";
}

const selectedCapabilities = computed<AgentPluginManifestCapability[]>(() =>
  selected.value?.capability_definitions?.length
    ? selected.value.capability_definitions
    : (selected.value?.capabilities ?? []).map((name) => ({ name })),
);

function capabilityDetail(name: string): string {
  return selectedCapabilities.value.find((item) => item.name === name)?.description ?? "";
}

function capabilityRisk(name: string): string {
  return selectedCapabilities.value.find((item) => item.name === name)?.risk_level ?? "low";
}

async function refresh(): Promise<void> {
  if (!props.tenantId) {
    definitions.value = [];
    installations.value = [];
    capabilities.value = [];
    return;
  }
  loading.value = true;
  error.value = "";
  try {
    definitions.value = await getAgentPluginDefinitions(props.tenantId);
    installations.value = props.projectId
      ? await getAgentPluginInstallations(props.tenantId, props.projectId)
      : [];
    capabilities.value = props.projectId
      ? (await getProjectAgentCapabilities(props.tenantId, props.projectId)).capabilities
      : [];
    if (!definitions.value.some((item) => item.id === selectedId.value)) {
      selectedId.value = definitions.value[0]?.id ?? "";
    }
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Unable to load connectors.";
  } finally {
    loading.value = false;
  }
}

async function loadVersions(): Promise<void> {
  if (!props.tenantId || !selected.value) {
    versions.value = [];
    return;
  }
  try {
    versions.value = await getAgentPluginVersions(props.tenantId, selected.value.plugin_key);
  } catch {
    versions.value = [];
  }
}

async function activateVersion(version: AgentPluginVersion): Promise<void> {
  if (!version.is_active && version.enabled === false && versions.value.some((item) => item.is_active)) {
    // Activating an older version deliberately retires the active one.
    if (!window.confirm(`${t("Activate")} v${version.version}?`)) return;
  }
  versionsBusy.value = true;
  error.value = "";
  try {
    await activateAgentPluginVersion(version.id);
    info.value = `${selected.value?.name ?? ""} v${version.version} ${t("activated")}.`;
    await refresh();
    await loadVersions();
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Unable to activate the version.";
  } finally {
    versionsBusy.value = false;
  }
}

watch(selectedId, () => {
  void loadVersions();
  credentialRef.value = "";
  rotateOpen.value = false;
  rotateRef.value = "";
  granted.value = [...(selected.value?.capabilities ?? [])];
});

watch(
  () => [props.tenantId, props.projectId],
  () => void refresh(),
);
async function finishPluginOAuth(): Promise<void> {
  const params = new URLSearchParams(window.location.search);
  const code = params.get("code");
  const state = params.get("state");
  if (!code || !state) return;
  const pending = window.sessionStorage.getItem("plugin-oauth-pending");
  if (!pending) {
    error.value = t("The authorization returned without its plugin draft. Start again.");
    return;
  }
  try {
    const parsed = JSON.parse(pending) as { tenantId?: string };
    if (parsed.tenantId && parsed.tenantId !== props.tenantId) {
      throw new Error(t("The authorization belongs to another workspace."));
    }
    const result = await completeAgentPluginOAuth(props.tenantId, code, state);
    pluginOauthCredential.value = result.credential;
    studioOpen.value = true;
    info.value = t("OAuth authorization completed. Finish the plugin draft and publish.");
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : t("Unable to complete authorization.");
  } finally {
    window.sessionStorage.removeItem("plugin-oauth-pending");
    window.history.replaceState({}, "", window.location.pathname);
  }
}

onMounted(() => {
  void refresh();
  void finishPluginOAuth();
});

async function toggleDefinition(): Promise<void> {
  if (!selected.value) return;
  submitting.value = true;
  error.value = "";
  try {
    const updated = await setAgentPluginEnabled(selected.value.id, !selected.value.enabled);
    info.value = updated.enabled
      ? `${updated.name} ${t("is enabled")}.`
      : `${updated.name} ${t("is disabled")}.`;
    await refresh();
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Unable to update the connector.";
  } finally {
    submitting.value = false;
  }
}

async function installSelected(): Promise<void> {
  if (!selected.value || !props.projectId) return;
  submitting.value = true;
  error.value = "";
  info.value = "";
  try {
    const installation = await installAgentPlugin(props.tenantId, props.projectId, selected.value.id, {
      granted_capabilities: granted.value,
      credential_ref: selected.value.auth_required ? credentialRef.value.trim() : "",
    });
    info.value = `${selected.value.name} ${t("installed with")} ${installation.granted_capabilities.length} ${t("capabilities")}.`;
    await refresh();
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Unable to install the connector.";
  } finally {
    submitting.value = false;
  }
}

async function changeStatus(status: "installed" | "disabled" | "uninstalled"): Promise<void> {
  const installation = selectedInstallation.value;
  if (!installation) return;
  if (
    status === "uninstalled" &&
    !window.confirm(`${t("Uninstall")} ${installation.plugin?.name ?? ""}?`)
  ) {
    return;
  }
  submitting.value = true;
  error.value = "";
  try {
    await setAgentPluginInstallationStatus(installation.id, status);
    info.value = `${installation.plugin?.name ?? installation.plugin_key ?? ""}: ${status}.`;
    await refresh();
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Unable to update the installation.";
  } finally {
    submitting.value = false;
  }
}

function canRun(capability: AgentPluginManifestCapability): boolean {
  const installation = selectedInstallation.value;
  if (!installation || installation.status !== "installed") return false;
  return (
    installation.granted_capabilities.length === 0 ||
    installation.granted_capabilities.includes(capability.name)
  );
}

type RunField = {
  key: string;
  type: string;
  isFile: boolean;
  required: boolean;
  description: string;
  enumValues: string[];
  minimum?: number;
  maximum?: number;
  itemType: string;
};

// The backend publishes each capability's JSON Schema. The console renders
// that schema as a form, so a non-technical operator never writes JSON.
const runFields = computed<RunField[]>(() => {
  const capability = selectedCapabilities.value.find((item) => item.name === runCapability.value);
  const schema = (capability?.input_schema ?? {}) as {
    properties?: Record<string, Record<string, unknown>>;
    required?: string[];
  };
  const required = Array.isArray(schema.required) ? schema.required : [];
  return Object.entries(schema.properties ?? {}).map(([key, raw]) => {
    const property = raw ?? {};
    const type =
      typeof property.type === "string"
        ? property.type
        : Array.isArray(property.anyOf) && property.anyOf[0]?.type
          ? String(property.anyOf[0].type)
          : "string";
    const enumValues = Array.isArray(property.enum)
      ? property.enum.map((value) => String(value))
      : [];
    const isFile =
      type === "object" &&
      typeof (property.properties as Record<string, unknown> | undefined)?.base64 === "object";
    return {
      key,
      type,
      isFile,
      required: required.includes(key),
      description: typeof property.description === "string" ? property.description : "",
      enumValues,
      minimum: typeof property.minimum === "number" ? property.minimum : undefined,
      maximum: typeof property.maximum === "number" ? property.maximum : undefined,
      itemType:
        typeof (property.items as { type?: unknown } | undefined)?.type === "string"
          ? String((property.items as { type: string }).type)
          : "string",
    };
  });
});

function argumentTemplate(capability: AgentPluginManifestCapability): string {
  const schema = capability.input_schema ?? {};
  const properties = (schema.properties ?? {}) as Record<string, { default?: unknown }>;
  const required = Array.isArray(schema.required) ? (schema.required as string[]) : [];
  const draft: Record<string, unknown> = {};
  for (const [key, value] of Object.entries(properties)) {
    if (required.includes(key)) {
      draft[key] = value?.default ?? "";
    } else if (value?.default !== undefined) {
      draft[key] = value.default;
    }
  }
  return JSON.stringify(draft, null, 2);
}

function openRun(capability: AgentPluginManifestCapability): void {
  runCapability.value = capability.name;
  runArgs.value = argumentTemplate(capability);
  advancedRunArgs.value = false;
  const schema = (capability.input_schema ?? {}) as {
    properties?: Record<string, { default?: unknown; type?: string }>;
  };
  const draft: Record<string, unknown> = {};
  for (const [key, value] of Object.entries(schema.properties ?? {})) {
    draft[key] = value?.default ?? (value?.type === "boolean" ? false : "");
  }
  runFormValues.value = draft;
  runOutput.value = "";
  runError.value = "";
}

function fileHandler(key: string): (upload: unknown) => void {
  return (upload) => void onRunFile(key, upload);
}

async function onRunFile(key: string, upload: unknown): Promise<void> {
  const file = (upload as { raw?: File } | null)?.raw;
  if (!file) return;
  runError.value = "";
  if (file.size > 384 * 1024) {
    runError.value = `${key}: files must be 384 KiB or smaller.`;
    runFormValues.value[key] = "";
    return;
  }
  const dataUrl = await new Promise<string>((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(String(reader.result ?? ""));
    reader.onerror = () => reject(new Error("Unable to read the file."));
    reader.readAsDataURL(file);
  });
  const base64 = dataUrl.slice(dataUrl.indexOf(",") + 1);
  runFormValues.value[key] = JSON.stringify({
    filename: file.name,
    content_type: file.type || "application/octet-stream",
    base64,
  });
}

function formArguments(): Record<string, unknown> {
  const args: Record<string, unknown> = {};
  for (const field of runFields.value) {
    const raw = runFormValues.value[field.key];
    if (raw === "" || raw === undefined || raw === null) continue;
    if (field.type === "integer" || field.type === "number") {
      const value = Number(raw);
      if (!Number.isFinite(value)) throw new Error(`${field.key} must be a number.`);
      args[field.key] = value;
      continue;
    }
    if (field.type === "boolean") {
      args[field.key] = Boolean(raw);
      continue;
    }
    if (field.type === "array" || field.type === "object") {
      if (typeof raw === "string") {
        try {
          args[field.key] = JSON.parse(raw);
        } catch {
          throw new Error(`${field.key} must be valid JSON.`);
        }
      } else {
        args[field.key] = raw;
      }
      continue;
    }
    args[field.key] = raw;
  }
  for (const field of runFields.value) {
    if (field.required && args[field.key] === undefined) {
      throw new Error(`${field.key} is required.`);
    }
  }
  return args;
}

async function submitRun(): Promise<void> {
  if (!selected.value || !props.projectId || !runCapability.value) return;
  let args: Record<string, unknown>;
  try {
    if (advancedRunArgs.value) {
      const parsed = JSON.parse(runArgs.value || "{}");
      if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
        throw new Error("Arguments must be a JSON object.");
      }
      args = parsed as Record<string, unknown>;
    } else {
      args = formArguments();
    }
  } catch (cause) {
    runError.value = cause instanceof Error ? cause.message : "Invalid arguments.";
    return;
  }
  runBusy.value = true;
  runError.value = "";
  runOutput.value = "";
  try {
    const response = await invokeAgentPluginCapability(
      props.tenantId,
      props.projectId,
      selected.value.id,
      runCapability.value,
      args,
    );
    runOutput.value = JSON.stringify(response.result, null, 2);
    info.value = `${runCapability.value} ${t("returned in")} ${response.latency_ms} ms.`;
    await refresh();
  } catch (cause) {
    runError.value = cause instanceof Error ? cause.message : "Capability invocation failed.";
  } finally {
    runBusy.value = false;
  }
}

async function submitRotate(): Promise<void> {
  if (!selectedInstallation.value) return;
  const reference = rotateRef.value.trim();
  if (!reference) {
    error.value = "Enter a credential reference.";
    return;
  }
  submitting.value = true;
  error.value = "";
  try {
    await rotateAgentPluginCredential(selectedInstallation.value.id, reference);
    info.value = t("credential rotated for") + " " + (selected.value?.name ?? "");
    rotateOpen.value = false;
    rotateRef.value = "";
    await refresh();
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Unable to rotate the credential.";
  } finally {
    submitting.value = false;
  }
}

function lastInvocation(name: string): string {
  const entry = capabilities.value.find((item) => item.name === name);
  if (!entry?.last_invocation) return t("never called");
  return `${entry.last_invocation.status} · ${new Date(entry.last_invocation.created_at).toLocaleString()}`;
}
</script>

<template>
  <section class="connector-hub">
    <header class="hub-head">
      <div>
        <p class="hub-kicker">{{ t("CONNECTOR REGISTRY") }}</p>
        <h2>{{ t("Integration Hub") }}</h2>
        <p class="hub-sub">
          {{ t("Register, review and install connectors this project can call.") }}
        </p>
      </div>
      <div class="hub-head-actions">
        <el-button plain :loading="loading" @click="refresh">{{ t("Refresh catalog") }}</el-button>
        <el-button type="primary" plain @click="studioOpen = true">{{ t("Add plugin") }}</el-button>
      </div>
    </header>

    <el-alert v-if="error" :title="error" type="error" show-icon closable @close="error = ''" />
    <el-alert v-if="info" :title="info" type="success" show-icon closable @close="info = ''" />

    <section class="hub-model-accounts">
      <div class="hub-panel-title">
        <h3>{{ t("Model platforms · API key or account") }}</h3>
        <span>{{ t("shared with Model Manager") }}</span>
      </div>
      <p class="hub-sub">
        {{
          t(
            "OpenAI, Google Gemini, DeepSeek, Qwen and Doubao are model platforms, not tools. Add a real API key or authorize an account here once; the models then appear in Model Manager and Chat for you only.",
          )
        }}
      </p>
      <PlatformAccountsPanel :tenant-id="props.tenantId" />
    </section>

    <div class="hub-grid">
      <section class="hub-panel">
        <div class="hub-panel-title">
          <h3>{{ t("Connector catalog") }}</h3>
          <span>{{ definitions.length }} {{ t("definitions") }}</span>
        </div>
        <p v-if="!loading && !definitions.length" class="hub-empty">
          {{ t("No connector definitions registered") }}
        </p>
        <div v-if="definitions.length" class="hub-filters">
          <button
            v-for="category in categoryFilters"
            :key="category"
            type="button"
            class="hub-filter"
            :class="{ on: category === activeCategory }"
            @click="activeCategory = category"
          >
            {{ category === "All" ? t("All categories") : category }}
          </button>
        </div>
        <button
          v-for="definition in visibleDefinitions"
          :key="definition.id"
          type="button"
          class="hub-row"
          :class="{ on: definition.id === selectedId }"
          @click="selectedId = definition.id"
        >
          <span class="hub-row-main">
            <strong>{{ definition.name }}</strong>
            <small>{{ definition.plugin_key }} · v{{ definition.version }}</small>
            <small v-if="catalogMeta(definition).vendor || catalogMeta(definition).category">
              {{ catalogMeta(definition).vendor || "" }}
              <template v-if="catalogMeta(definition).category">
                · {{ catalogMeta(definition).category }}
              </template>
              <template v-if="catalogMeta(definition).usage_count">
                · {{ catalogMeta(definition).usage_count }} {{ t("uses") }}
              </template>
            </small>
          </span>
          <span class="hub-row-tags">
            <el-tag v-if="!definition.enabled" size="small" type="info" effect="plain">
              {{ t("disabled") }}
            </el-tag>
            <el-tag
              v-if="
                installations.some(
                  (item) => item.plugin?.id === definition.id && item.status !== 'uninstalled',
                )
              "
              size="small"
              type="success"
              effect="plain"
            >
              {{ t("Installed") }}
            </el-tag>
            <el-tag size="small" effect="plain">{{ definition.protocol }}</el-tag>
          </span>
        </button>
      </section>

      <section class="hub-panel">
        <div class="hub-panel-title">
          <h3>{{ t("Connector details") }}</h3>
          <span v-if="selected">{{ selected.capabilities.length }} {{ t("capabilities") }}</span>
        </div>
        <p v-if="!selected" class="hub-empty">{{ t("Select a connector to inspect its tools") }}</p>
        <template v-else>
          <div class="hub-detail-head">
            <div>
              <h4>{{ selected.name }}</h4>
              <p>{{ selected.description }}</p>
            </div>
            <el-switch :model-value="selected.enabled" :loading="submitting" @change="toggleDefinition" />
          </div>
          <dl class="hub-meta">
            <div>
              <dt>{{ t("Protocol") }}</dt>
              <dd>{{ selected.protocol }}</dd>
            </div>
            <div>
              <dt>{{ t("Endpoint") }}</dt>
              <dd>
                {{
                  selected.protocol === "open_data"
                    ? t("Built into the platform")
                    : selected.endpoint_url || "—"
                }}
              </dd>
            </div>
            <div>
              <dt>{{ t("Credential") }}</dt>
              <dd>{{ selected.auth_required ? t("required") : t("not required") }}</dd>
            </div>
          </dl>

          <div v-if="versions.length > 1" class="hub-versions">
            <div class="hub-panel-title">
              <h5>{{ t("Schema versions") }}</h5>
              <span>{{ versions.length }}</span>
            </div>
            <div v-for="version in versions" :key="version.id" class="hub-version-row">
              <div>
                <strong>v{{ version.version }}</strong>
                <small>{{ new Date(version.created_at).toLocaleDateString() }}</small>
                <small v-if="version.schema_fingerprint">
                  {{ version.schema_fingerprint.slice(0, 12) }}
                </small>
              </div>
              <div class="hub-cap-tags">
                <el-tag v-if="version.is_active" size="small" type="success" effect="plain">
                  {{ t("active") }}
                </el-tag>
                <el-button
                  v-else
                  size="small"
                  text
                  type="primary"
                  :loading="versionsBusy"
                  @click="activateVersion(version)"
                >
                  {{ t("Activate") }}
                </el-button>
              </div>
            </div>
          </div>

          <div class="hub-caps">
            <h5>{{ t("Capabilities") }}</h5>
            <div v-for="capability in selectedCapabilities" :key="capability.name" class="hub-cap">
              <div>
                <code>{{ capability.name }}</code>
                <small v-if="capabilityDetail(capability.name)">{{
                  capabilityDetail(capability.name)
                }}</small>
              </div>
              <div class="hub-cap-tags">
                <el-tag size="small" effect="plain">{{ capabilityRisk(capability.name) }}</el-tag>
                <small>{{ lastInvocation(capability.name) }}</small>
                <el-button
                  v-if="canRun(capability)"
                  size="small"
                  text
                  type="primary"
                  @click="openRun(capability)"
                >
                  {{ t("Run") }}
                </el-button>
              </div>
            </div>
          </div>

          <div v-if="runCapability" class="hub-run">
            <p class="hub-panel-label">{{ t("Run capability") }} · <code>{{ runCapability }}</code></p>
            <el-checkbox v-model="advancedRunArgs" class="hub-form-toggle">
              {{ t("Advanced JSON arguments") }}
            </el-checkbox>
            <div v-if="advancedRunArgs">
              <el-input v-model="runArgs" type="textarea" :rows="6" spellcheck="false" />
            </div>
            <div v-else class="hub-form">
              <p v-if="!runFields.length" class="hub-empty">
                {{ t("This capability takes no parameters.") }}
              </p>
              <label v-for="field in runFields" :key="field.key" class="hub-form-field">
                <span>
                  {{ field.key }}
                  <em v-if="field.required">{{ t("required") }}</em>
                </span>
                <el-select
                  v-if="field.enumValues.length"
                  v-model="runFormValues[field.key]"
                  :placeholder="field.description || field.key"
                >
                  <el-option
                    v-for="option in field.enumValues"
                    :key="option"
                    :label="option"
                    :value="option"
                  />
                </el-select>
                <el-switch
                  v-else-if="field.type === 'boolean'"
                  v-model="runFormValues[field.key]"
                />
                <el-input-number
                  v-else-if="field.type === 'integer' || field.type === 'number'"
                  v-model="runFormValues[field.key]"
                  :min="field.minimum"
                  :max="field.maximum"
                  :precision="field.type === 'integer' ? 0 : undefined"
                  controls-position="right"
                />
                <el-upload
                  v-else-if="field.isFile"
                  :auto-upload="false"
                  :show-file-list="false"
                  :on-change="fileHandler(field.key)"
                >
                  <el-button size="small">{{ t("Choose a file") }}</el-button>
                </el-upload>
                <el-input
                  v-else
                  v-model="runFormValues[field.key]"
                  :type="field.type === 'array' || field.type === 'object' ? 'textarea' : 'text'"
                  :rows="3"
                  :placeholder="field.description || field.key"
                  spellcheck="false"
                />
                <small v-if="field.description">{{ field.description }}</small>
              </label>
            </div>
            <div class="hub-actions">
              <el-button type="primary" size="small" :loading="runBusy" @click="submitRun">
                {{ t("Run capability") }}
              </el-button>
              <el-button size="small" text @click="runCapability = ''">{{ t("Close") }}</el-button>
            </div>
            <p v-if="runError" class="hub-run-error">{{ runError }}</p>
            <pre v-if="runOutput" class="hub-run-output">{{ runOutput }}</pre>
          </div>

          <div v-if="selectedInstallation" class="hub-install">
            <p class="hub-panel-label">{{ t("Installed in this project") }}</p>
            <p class="hub-install-line">
              <el-tag
                size="small"
                :type="selectedInstallation.status === 'installed' ? 'success' : 'info'"
                effect="plain"
              >
                {{ selectedInstallation.status }}
              </el-tag>
              <span>{{ selectedInstallation.granted_capabilities.length }} {{ t("capabilities") }}</span>
              <span>{{
                selectedInstallation.credential_configured
                  ? t("credential configured")
                  : t("no credential")
              }}</span>
            </p>
            <div class="hub-actions">
              <el-button
                v-if="selectedInstallation.status === 'installed'"
                :loading="submitting"
                @click="changeStatus('disabled')"
              >
                {{ t("Disable") }}
              </el-button>
              <el-button
                v-if="selectedInstallation.status === 'disabled'"
                :loading="submitting"
                type="primary"
                @click="changeStatus('installed')"
              >
                {{ t("Enable") }}
              </el-button>
              <el-button
                v-if="selected.auth_required && selectedInstallation.status === 'installed'"
                @click="rotateOpen = !rotateOpen"
              >
                {{ t("Rotate credential") }}
              </el-button>
              <el-button :loading="submitting" @click="changeStatus('uninstalled')">{{
                t("Uninstall")
              }}</el-button>
            </div>
            <div v-if="rotateOpen" class="hub-rotate">
              <el-input
                v-model="rotateRef"
                :placeholder="t('credential reference')"
                spellcheck="false"
              />
              <el-button
                type="primary"
                size="small"
                :loading="submitting"
                @click="submitRotate"
              >
                {{ t("Save credential") }}
              </el-button>
            </div>
          </div>

          <div v-else class="hub-install">
            <p class="hub-panel-label">{{ t("Install in this project") }}</p>
            <el-checkbox-group v-model="granted" class="hub-grant">
              <el-checkbox v-for="capability in selected.capabilities" :key="capability" :value="capability">
                {{ capability }}
              </el-checkbox>
            </el-checkbox-group>
            <el-input
              v-if="selected.auth_required && !selected.credential_configured"
              v-model="credentialRef"
              class="hub-credential"
              :placeholder="t('Secret reference, e.g. vault://acme/wecom')"
            />
            <p v-else-if="selected.auth_required" class="hub-hint">
              {{ t("Credential is sealed in the plugin vault and is bound on install.") }}
            </p>
            <p v-if="!isProvisioned(selected)" class="hub-hint">
              {{ t("This connector needs an endpoint before it can be installed.") }}
            </p>
            <el-button
              type="primary"
              :loading="submitting"
              :disabled="!projectId || !granted.length || !isProvisioned(selected)"
              @click="installSelected"
            >
              {{ t("Install") }}
            </el-button>
          </div>
        </template>
      </section>
    </div>

    <PluginStudioDialog
      :tenant-id="tenantId"
      :project-id="projectId"
      :initial-credential="pluginOauthCredential"
      v-model="studioOpen"
      @published="(pluginId: string) => { selectedId = pluginId; void refresh(); }"
    />

    <section class="hub-panel hub-installations">
      <div class="hub-panel-title">
        <h3>{{ t("Project installations") }}</h3>
        <span>{{ installedCount }} {{ t("installed records") }}</span>
      </div>
      <p v-if="!installedCount" class="hub-empty">{{ t("No connector installed in this project") }}</p>
      <table v-else class="hub-table">
        <thead>
          <tr>
            <th>{{ t("Connector") }}</th>
            <th>{{ t("Status") }}</th>
            <th>{{ t("Granted capabilities") }}</th>
            <th>{{ t("Credential") }}</th>
            <th></th>
          </tr>
        </thead>
        <tbody>
          <tr
            v-for="installation in installations.filter((item) => item.status !== 'uninstalled')"
            :key="installation.id"
          >
            <td>
              <strong>{{ installation.plugin?.name ?? installation.plugin_key }}</strong>
              <small>{{ installation.plugin?.plugin_key }} · v{{ installation.plugin_version }}</small>
            </td>
            <td>
              <el-tag size="small" effect="plain">{{ installation.status }}</el-tag>
            </td>
            <td>{{ installation.granted_capabilities.join(", ") || "—" }}</td>
            <td>{{ installation.credential_configured ? t("configured") : t("not configured") }}</td>
            <td>
              <el-button link @click="selectedId = installation.plugin?.id ?? selectedId">
                {{ t("Inspect") }}
              </el-button>
            </td>
          </tr>
        </tbody>
      </table>
    </section>
    <PluginOAuthPanel
      :tenant-id="props.tenantId"
      :project-id="props.projectId"
      @authorize="studioOpen = true"
    />
    <McpToolPanel :tenant-id="props.tenantId" :project-id="props.projectId" />
  </section>
</template>

<style scoped>
.connector-hub {
  display: flex;
  flex-direction: column;
  gap: 18px;
}
.hub-head {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 16px;
}
.hub-kicker {
  margin: 0;
  font-size: 11px;
  letter-spacing: 0.14em;
  color: var(--el-text-color-secondary);
}
.hub-head h2 {
  margin: 4px 0 6px;
  font-size: 26px;
}
.hub-sub {
  margin: 0;
  color: var(--el-text-color-regular);
}
.hub-grid {
  display: grid;
  grid-template-columns: minmax(280px, 1fr) minmax(380px, 1.6fr);
  gap: 18px;
}
.hub-panel {
  border: 1px solid var(--el-border-color-light);
  border-radius: 14px;
  padding: 16px;
  background: var(--el-bg-color);
}
.hub-model-accounts {
  border: 1px solid var(--el-border-color-light);
  border-radius: 14px;
  padding: 16px;
  margin-bottom: 18px;
  background: var(--el-bg-color);
}
.hub-form {
  display: grid;
  gap: 12px;
  margin-top: 10px;
}
.hub-form-field {
  display: grid;
  gap: 6px;
}
.hub-form-field > span {
  font-size: 13px;
  font-weight: 600;
}
.hub-form-field em {
  margin-left: 6px;
  color: var(--el-color-danger);
  font-style: normal;
  font-weight: 400;
}
.hub-form-field small {
  color: var(--el-text-color-secondary);
}
.hub-form-toggle {
  margin: 8px 0;
}
.hub-versions {
  margin-top: 14px;
}
.hub-version-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  padding: 8px 0;
  border-bottom: 1px solid var(--el-border-color-lighter);
}
.hub-version-row > div {
  display: flex;
  align-items: center;
  gap: 10px;
}
.hub-version-row small {
  color: var(--el-text-color-secondary);
}
.hub-head-actions {
  display: flex;
  gap: 8px;
}
.hub-form-row {
  display: grid;
  grid-template-columns: 1fr 1fr;
  gap: 12px;
}
.hub-panel-title {
  display: flex;
  align-items: baseline;
  justify-content: space-between;
  margin-bottom: 10px;
}
.hub-panel-title h3 {
  margin: 0;
  font-size: 15px;
}
.hub-panel-title span,
.hub-empty {
  font-size: 13px;
  color: var(--el-text-color-secondary);
}
.hub-filters {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
  margin-bottom: 10px;
}
.hub-filter {
  border: 1px solid var(--el-border-color-lighter);
  border-radius: 999px;
  background: transparent;
  padding: 3px 10px;
  font-size: 12px;
  color: var(--el-text-color-regular);
  cursor: pointer;
}
.hub-filter.on {
  border-color: var(--el-color-primary);
  color: var(--el-color-primary);
  background: var(--el-color-primary-light-9);
}
.hub-hint {
  margin: 6px 0;
  font-size: 12px;
  color: var(--el-text-color-secondary);
}
.hub-row {
  display: flex;
  width: 100%;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  padding: 10px 12px;
  margin-bottom: 6px;
  border: 1px solid transparent;
  border-radius: 10px;
  background: var(--el-fill-color-lighter);
  text-align: left;
  cursor: pointer;
}
.hub-row.on {
  border-color: var(--el-color-primary);
  background: var(--el-color-primary-light-9);
}
.hub-row-main {
  display: flex;
  flex-direction: column;
}
.hub-row-main small {
  color: var(--el-text-color-secondary);
}
.hub-row-tags {
  display: flex;
  flex-wrap: wrap;
  gap: 4px;
}
.hub-detail-head {
  display: flex;
  justify-content: space-between;
  gap: 12px;
}
.hub-detail-head h4 {
  margin: 0 0 4px;
}
.hub-detail-head p {
  margin: 0;
  color: var(--el-text-color-regular);
  font-size: 13px;
}
.hub-meta {
  display: grid;
  grid-template-columns: repeat(3, minmax(0, 1fr));
  gap: 10px;
  margin: 14px 0;
}
.hub-meta div {
  background: var(--el-fill-color-lighter);
  border-radius: 10px;
  padding: 8px 10px;
}
.hub-meta dt {
  font-size: 11px;
  color: var(--el-text-color-secondary);
}
.hub-meta dd {
  margin: 2px 0 0;
  font-size: 13px;
  word-break: break-all;
}
.hub-caps h5,
.hub-panel-label {
  margin: 12px 0 6px;
  font-size: 12px;
  letter-spacing: 0.06em;
  color: var(--el-text-color-secondary);
}
.hub-cap {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 10px;
  padding: 8px 0;
  border-bottom: 1px dashed var(--el-border-color-lighter);
}
.hub-cap div {
  display: flex;
  flex-direction: column;
  gap: 2px;
}
.hub-cap code {
  font-size: 12px;
}
.hub-cap small {
  color: var(--el-text-color-secondary);
}
.hub-cap-tags {
  align-items: flex-end;
  text-align: right;
}
.hub-rotate {
  display: flex;
  gap: 8px;
  align-items: center;
  margin-top: 8px;
}
.hub-run {
  margin-top: 10px;
  padding: 10px;
  border: 1px solid var(--el-border-color-lighter);
  border-radius: 8px;
  background: var(--el-fill-color-blank);
}
.hub-run-output {
  max-height: 260px;
  overflow: auto;
  margin: 8px 0 0;
  padding: 10px;
  border-radius: 6px;
  background: var(--el-fill-color-light);
  font-size: 12px;
  line-height: 1.5;
  white-space: pre-wrap;
  word-break: break-word;
}
.hub-run-error {
  margin: 8px 0 0;
  color: var(--el-color-danger);
  font-size: 12px;
}
.hub-install {
  margin-top: 8px;
  padding-top: 8px;
  border-top: 1px solid var(--el-border-color-lighter);
}
.hub-install-line {
  display: flex;
  flex-wrap: wrap;
  gap: 10px;
  align-items: center;
  font-size: 13px;
}
.hub-grant {
  display: flex;
  flex-direction: column;
  margin-bottom: 8px;
}
.hub-credential {
  margin-bottom: 10px;
}
.hub-actions {
  display: flex;
  gap: 8px;
}
.hub-table {
  width: 100%;
  border-collapse: collapse;
  font-size: 13px;
}
.hub-table th {
  text-align: left;
  font-weight: 600;
  color: var(--el-text-color-secondary);
  padding: 6px 8px;
}
.hub-table td {
  padding: 8px;
  border-top: 1px solid var(--el-border-color-lighter);
  vertical-align: top;
}
.hub-table td small {
  display: block;
  color: var(--el-text-color-secondary);
}
@media (max-width: 960px) {
  .hub-grid {
    grid-template-columns: minmax(0, 1fr);
  }
  .hub-meta {
    grid-template-columns: minmax(0, 1fr);
  }
}
</style>
