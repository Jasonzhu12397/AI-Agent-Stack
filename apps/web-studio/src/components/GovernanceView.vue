<script setup lang="ts">
import { t, tf } from "../i18n";
import { computed, onMounted, onUnmounted, ref, watch } from "vue";
import { ElMessageBox } from "element-plus";
import {
  approveAgentCommand,
  approveCapabilityApproval,
  getCapabilityApprovals,
  getCapabilityPolicy,
  getProjects,
  putCapabilityPolicy,
  rejectCapabilityApproval,
  type CapabilityApproval,
  type CapabilityPolicy,
  type CapabilityPolicyRule,
  type Project,
  cancelAgentCommand,
  getAgentNodes,
  getAgentPluginDefinitions,
  getAgentPluginInstallations,
  getProjectAgentCommands,
  getTenantMembers,
  type AgentCommand,
  type AgentNode,
  type AgentPluginDefinition,
  type AgentPluginInstallation,
  type TenantMember,
} from "../services/api";
import { currentUser } from "../router";

const props = defineProps<{ tenantId: string; projectId: string }>();
const nodes = ref<AgentNode[]>([]);
const commands = ref<AgentCommand[]>([]);
const capabilityApprovals = ref<CapabilityApproval[]>([]);
const plugins = ref<AgentPluginDefinition[]>([]);
const installations = ref<AgentPluginInstallation[]>([]);
const members = ref<TenantMember[]>([]);
const loading = ref(false);
const busyId = ref("");
const error = ref("");
const info = ref("");
const scope = ref<"pending" | "all">("pending");
const capabilityScope = ref<"pending" | "all">("pending");
const policyAvailable = ref(false);
const policyDefault = ref<"allow" | "deny">("allow");
const policyRules = ref<CapabilityPolicyRule[]>([]);
const policyProjects = ref<Project[]>([]);
const policySaving = ref(false);
const policyRuleProject = ref("");
const policyRulePlugin = ref("");
const policyRuleCapability = ref("");
const policyRuleEffect = ref<"allow" | "deny">("deny");

const pendingCommands = computed(() => commands.value.filter((item) => item.status === "waiting_approval"));
const pendingCapabilityApprovals = computed(() =>
  capabilityApprovals.value.filter((item) => item.status === "pending"),
);
const visibleCapabilityApprovals = computed(() =>
  capabilityScope.value === "pending" ? pendingCapabilityApprovals.value : capabilityApprovals.value,
);
const administratorCount = computed(() =>
  members.value.filter((member) => member.role === "owner" || member.role === "admin").length,
);
const needsSecondAdministrator = computed(() => administratorCount.value < 2);
const visibleCommands = computed(() => (scope.value === "pending" ? pendingCommands.value : commands.value));
const enabledPlugins = computed(() => plugins.value.filter((item) => item.enabled));
const installedPlugins = computed(() => installations.value.filter((item) => item.status === "installed"));

async function refreshPolicy(): Promise<void> {
  if (!props.tenantId) {
    policyAvailable.value = false;
    return;
  }
  try {
    const [policy, projectPage] = await Promise.all([
      getCapabilityPolicy(props.tenantId),
      getProjects(props.tenantId),
    ]);
    policyDefault.value = policy.default_effect;
    policyRules.value = policy.rules;
    policyProjects.value = projectPage.results;
    policyAvailable.value = true;
  } catch {
    policyAvailable.value = false;
  }
}

function addPolicyRule(): void {
  const capability = policyRuleCapability.value.trim();
  policyRules.value.push({
    project_id: policyRuleProject.value || null,
    plugin_id: policyRulePlugin.value || null,
    capability: capability || null,
    effect: policyRuleEffect.value,
  });
  policyRuleCapability.value = "";
}

function removePolicyRule(index: number): void {
  policyRules.value.splice(index, 1);
}

async function savePolicy(): Promise<void> {
  policySaving.value = true;
  error.value = "";
  info.value = "";
  try {
    const policy: CapabilityPolicy = {
      default_effect: policyDefault.value,
      rules: policyRules.value.map((rule) => ({
        project_id: rule.project_id,
        plugin_id: rule.plugin_id,
        capability: rule.capability,
        effect: rule.effect,
      })),
    };
    const saved = await putCapabilityPolicy(props.tenantId, policy);
    policyDefault.value = saved.default_effect;
    policyRules.value = saved.rules;
    info.value = t("Capability policy saved. It applies before approvals and cannot be bypassed by an approval.");
    policyAvailable.value = true;
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Unable to save capability policy.";
  } finally {
    policySaving.value = false;
  }
}

function policyProjectLabel(projectId: string | null): string {
  if (!projectId) return t("Any project");
  return policyProjects.value.find((project) => project.id === projectId)?.name ?? projectId;
}

function policyPluginLabel(pluginId: string | null): string {
  if (!pluginId) return t("Any connector");
  return plugins.value.find((plugin) => plugin.id === pluginId)?.name ?? pluginId;
}

async function refresh(): Promise<void> {
  if (!props.tenantId || !props.projectId) {
    nodes.value = [];
    commands.value = [];
    capabilityApprovals.value = [];
    plugins.value = [];
    installations.value = [];
    members.value = [];
    return;
  }
  loading.value = true;
  error.value = "";
  try {
    const [nodePage, definitions, installed, commandPage, tenantMembers, approvals] = await Promise.all([
      getAgentNodes(props.tenantId, props.projectId),
      getAgentPluginDefinitions(props.tenantId),
      getAgentPluginInstallations(props.tenantId, props.projectId),
      getProjectAgentCommands(props.tenantId, props.projectId, { limit: 200 }),
      getTenantMembers(props.tenantId),
      getCapabilityApprovals(props.tenantId),
    ]);
    nodes.value = nodePage.results;
    plugins.value = definitions;
    installations.value = installed;
    members.value = tenantMembers;
    capabilityApprovals.value = approvals.results;
    commands.value = commandPage.results
      .slice()
      .sort((left, right) => right.created_at.localeCompare(left.created_at));
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Unable to load governance data.";
  } finally {
    loading.value = false;
  }
}

function needsSecondApprover(command: AgentCommand): boolean {
  return typeof command.requested_by_id === "number" && command.requested_by_id === currentUser.value?.id;
}

async function copyPlanHash(command: AgentCommand): Promise<void> {
  if (!command.plan_hash) return;
  try {
    await navigator.clipboard.writeText(command.plan_hash);
    info.value = t("Plan hash copied for the reviewing administrator.");
  } catch {
    error.value = t("Clipboard access was refused.");
  }
}

async function decideCapabilityApproval(
  approval: CapabilityApproval,
  decision: "approve" | "reject",
): Promise<void> {
  try {
    const result = await ElMessageBox.prompt(
      `${approval.capability}\n${approval.plugin_key}\nSHA-256 ${approval.arguments_hash}`,
      decision === "approve" ? t("Approve this capability call?") : t("Reject this capability call?"),
      {
        confirmButtonText: decision === "approve" ? t("Approve") : t("Reject"),
        cancelButtonText: t("Cancel"),
        inputPlaceholder: t("Optional reason"),
        inputValue: "",
        type: "warning",
      },
    );
    busyId.value = approval.id;
    error.value = "";
    info.value = "";
    if (decision === "approve") {
      await approveCapabilityApproval(props.tenantId, approval.id, result.value ?? "");
      info.value = t("Capability approval recorded. The caller can retry once with the approval id.");
    } else {
      await rejectCapabilityApproval(props.tenantId, approval.id, result.value ?? "");
      info.value = t("Capability call rejected.");
    }
    await refresh();
  } catch (cause) {
    if (cause === "cancel" || cause === "close") return;
    error.value = cause instanceof Error ? cause.message : "Capability approval failed.";
  } finally {
    busyId.value = "";
  }
}

async function cancelCommand(command: AgentCommand): Promise<void> {
  busyId.value = command.id;
  error.value = "";
  info.value = "";
  try {
    await cancelAgentCommand(command.id);
    info.value = t("Command cancelled before an Agent could claim it.");
    await refresh();
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Command cancellation failed.";
  } finally {
    busyId.value = "";
  }
}

async function approveCommand(command: AgentCommand): Promise<void> {
  if (!command.plan_hash) {
    error.value = t("Approval refused: command has no plan hash.");
    return;
  }
  try {
    await ElMessageBox.confirm(
      `${command.command_type}\n${command.plan_hash}`,
      t("Approve this immutable command?"),
      { confirmButtonText: t("Approve"), cancelButtonText: t("Cancel"), type: "warning" },
    );
  } catch {
    return;
  }
  busyId.value = command.id;
  error.value = "";
  info.value = "";
  try {
    await approveAgentCommand(command.id, command.plan_hash);
    info.value = t("Command approval recorded against the current plan hash.");
    await refresh();
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Command approval failed.";
  } finally {
    busyId.value = "";
  }
}

let refreshTimer: number | undefined;
watch(() => [props.tenantId, props.projectId], () => {
  void refresh();
  void refreshPolicy();
});
onMounted(() => {
  void refresh();
  void refreshPolicy();
  refreshTimer = window.setInterval(() => {
    if (!loading.value) void refresh();
  }, 15000);
});
onUnmounted(() => {
  if (refreshTimer !== undefined) window.clearInterval(refreshTimer);
});
</script>

<template>
  <section class="operations-view">
    <header class="operations-heading">
      <div><p class="eyebrow">POLICY & APPROVALS</p><h3>Governance Center</h3>
        <p>Review actions against server-side authorization and plan-hash validation.</p>
      </div>
      <el-button plain :loading="loading" @click="refresh">Refresh</el-button>
    </header>
    <el-alert v-if="error" :title="error" type="error" show-icon :closable="true" @close="error = ''" />
    <el-alert v-if="info" :title="info" type="success" show-icon :closable="true" @close="info = ''" />
    <el-alert
      v-if="needsSecondAdministrator && (pendingCommands.length || pendingCapabilityApprovals.length)"
      :title="t('Only one tenant administrator can approve. Add a second administrator before relying on the approval gate.')"
      type="warning"
      show-icon
      :closable="false"
    >
      <router-link class="organization-link" to="/management?tab=organization">{{ t("Open Organization") }}</router-link>
    </el-alert>
    <div class="operations-metrics">
      <article><span>Pending command approvals</span><strong>{{ pendingCommands.length }}</strong></article>
      <article><span>Pending capability approvals</span><strong>{{ pendingCapabilityApprovals.length }}</strong></article>
      <article><span>Connector definitions</span><strong>{{ enabledPlugins.length }}</strong></article>
      <article><span>Installed connectors</span><strong>{{ installedPlugins.length }}</strong></article>
    </div>
    <section class="operations-panel">
      <div class="operations-panel-heading">
        <h4>Infrastructure command approvals</h4>
        <div class="approval-scope">
          <el-radio-group v-model="scope" size="small">
            <el-radio-button value="pending">{{ t("Pending") }}</el-radio-button>
            <el-radio-button value="all">{{ t("All commands") }}</el-radio-button>
          </el-radio-group>
          <span>PLAN-HASH BOUND</span>
        </div>
      </div>
      <el-table :data="visibleCommands" size="small" class="task-table">
        <el-table-column type="expand" width="40">
          <template #default="scope">
            <div class="payload-review">
              <span>{{ t("Immutable command payload bound to the plan hash") }}</span>
              <pre>{{ JSON.stringify(scope.row.payload, null, 2) }}</pre>
            </div>
          </template>
        </el-table-column>
        <el-table-column prop="command_type" label="Command" min-width="170" />
        <el-table-column label="Node" min-width="130">
          <template #default="scope">{{ nodes.find((node) => node.id === scope.row.node_id)?.name ?? scope.row.node_id.slice(0, 8) }}</template>
        </el-table-column>
        <el-table-column label="Plan hash" min-width="150">
          <template #default="scope">
            <code>{{ scope.row.plan_hash ? scope.row.plan_hash.slice(0, 16) : "missing" }}</code>
            <el-button v-if="scope.row.plan_hash" text size="small" class="hash-copy" @click="copyPlanHash(scope.row)">{{ t("Copy") }}</el-button>
          </template>
        </el-table-column>
        <el-table-column label="Status" width="130">
          <template #default="scope"><el-tag size="small" :type="scope.row.status === 'succeeded' ? 'success' : scope.row.status === 'failed' ? 'danger' : scope.row.status === 'waiting_approval' ? 'warning' : 'info'">{{ scope.row.status }}</el-tag></template>
        </el-table-column>
        <el-table-column label="Created" min-width="150">
          <template #default="scope">{{ new Date(scope.row.created_at).toLocaleString() }}</template>
        </el-table-column>
        <el-table-column label="Review" width="250" fixed="right">
          <template #default="scope">
            <div v-if="scope.row.status === 'waiting_approval' || scope.row.status === 'queued'" class="approval-actions">
              <template v-if="scope.row.status === 'waiting_approval'">
                <el-button v-if="!needsSecondApprover(scope.row)" type="primary" size="small" :loading="busyId === scope.row.id" :disabled="!scope.row.plan_hash" @click="approveCommand(scope.row)">Approve</el-button>
                <small v-else class="approval-note">{{ t("A second tenant admin must approve this request.") }}</small>
              </template>
              <small v-else class="claim-note">{{ t("Awaiting Agent claim") }}</small>
              <el-button text type="danger" size="small" :loading="busyId === scope.row.id" @click="cancelCommand(scope.row)">Cancel</el-button>
            </div>
            <span v-else class="claim-note">{{ t("Resolved") }}</span>
          </template>
        </el-table-column>
      </el-table>
      <el-empty v-if="!loading && !visibleCommands.length" :description="scope === 'pending' ? 'No infrastructure commands are waiting for approval' : 'No infrastructure commands have been recorded yet'" :image-size="60" />
    </section>
    <section class="operations-panel">
      <div class="operations-panel-heading">
        <h4>High-risk capability approvals</h4>
        <div class="approval-scope">
          <el-radio-group v-model="capabilityScope" size="small">
            <el-radio-button label="pending">Pending</el-radio-button>
            <el-radio-button label="all">History</el-radio-button>
          </el-radio-group>
          <span>REQUESTER-BOUND · 15 MIN</span>
        </div>
      </div>
      <el-table :data="visibleCapabilityApprovals" size="small" class="task-table">
        <el-table-column type="expand" width="36">
          <template #default="scope">
            <div class="payload-review">
              <span>Requested arguments (secrets redacted)</span>
              <pre>{{ scope.row.arguments ? JSON.stringify(scope.row.arguments, null, 2) : "Arguments were not retained for this request." }}</pre>
            </div>
          </template>
        </el-table-column>
        <el-table-column prop="capability" label="Capability" min-width="170" />
        <el-table-column prop="plugin_key" label="Connector" min-width="150" />
        <el-table-column label="Requester" min-width="150">
          <template #default="scope">{{ scope.row.requester_username ?? scope.row.requester_id ?? "unknown" }}</template>
        </el-table-column>
        <el-table-column label="Argument hash" min-width="150">
          <template #default="scope"><code>{{ scope.row.arguments_hash.slice(0, 16) }}</code></template>
        </el-table-column>
        <el-table-column label="Status" min-width="110">
          <template #default="scope">
            <el-tag size="small" :type="scope.row.status === 'pending' ? 'warning' : scope.row.status === 'approved' ? 'success' : scope.row.status === 'rejected' ? 'danger' : 'info'">{{ scope.row.status }}</el-tag>
          </template>
        </el-table-column>
        <el-table-column label="Expires" min-width="150">
          <template #default="scope">{{ scope.row.expires_at ? new Date(scope.row.expires_at).toLocaleString() : "unknown" }}</template>
        </el-table-column>
        <el-table-column label="Review" width="190" fixed="right">
          <template #default="scope">
            <div v-if="scope.row.status === 'pending'" class="approval-actions">
              <el-button type="primary" size="small" :loading="busyId === scope.row.id" @click="decideCapabilityApproval(scope.row, 'approve')">Approve</el-button>
              <el-button text type="danger" size="small" :loading="busyId === scope.row.id" @click="decideCapabilityApproval(scope.row, 'reject')">Reject</el-button>
            </div>
            <span v-else class="claim-note">{{ scope.row.decided_by_username ? "Decided by " + scope.row.decided_by_username : "Decided" }}{{ scope.row.reason ? ": " + scope.row.reason : "" }}</span>
          </template>
        </el-table-column>
      </el-table>
      <el-empty v-if="!loading && !visibleCapabilityApprovals.length" :description="capabilityScope === 'pending' ? 'No high-risk capability calls are waiting for approval' : 'No capability approvals recorded yet'" :image-size="60" />
    </section>
    <section v-if="policyAvailable" class="operations-panel">
      <div class="operations-panel-heading">
        <h4>Capability policy</h4>
        <div class="approval-scope">
          <el-select v-model="policyDefault" size="small" aria-label="Default effect">
            <el-option label="Allow by default" value="allow" />
            <el-option label="Deny by default" value="deny" />
          </el-select>
          <span>DENY WINS</span>
        </div>
      </div>
      <p class="operations-note">Rules are evaluated before installation grants and high-risk approvals. A deny rule always wins; with deny-by-default, at least one matching allow rule is required.</p>
      <div class="member-invite-form">
        <el-select v-model="policyRuleProject" placeholder="Any project" clearable aria-label="Policy project">
          <el-option v-for="project in policyProjects" :key="project.id" :label="project.name" :value="project.id" />
        </el-select>
        <el-select v-model="policyRulePlugin" placeholder="Any connector" clearable aria-label="Policy connector">
          <el-option v-for="plugin in plugins" :key="plugin.id" :label="plugin.name" :value="plugin.id" />
        </el-select>
        <el-input v-model="policyRuleCapability" placeholder="github.create_issue" @keyup.enter="addPolicyRule" />
        <el-select v-model="policyRuleEffect" aria-label="Policy effect">
          <el-option label="Deny" value="deny" />
          <el-option label="Allow" value="allow" />
        </el-select>
        <el-button plain @click="addPolicyRule">Add rule</el-button>
      </div>
      <el-table :data="policyRules" size="small" class="task-table">
        <el-table-column label="Project" min-width="150">
          <template #default="scope">{{ policyProjectLabel(scope.row.project_id) }}</template>
        </el-table-column>
        <el-table-column label="Connector" min-width="150">
          <template #default="scope">{{ policyPluginLabel(scope.row.plugin_id) }}</template>
        </el-table-column>
        <el-table-column label="Capability" min-width="170">
          <template #default="scope">{{ scope.row.capability ?? "Any capability" }}</template>
        </el-table-column>
        <el-table-column label="Effect" width="100">
          <template #default="scope"><el-tag size="small" :type="scope.row.effect === 'deny' ? 'danger' : 'success'">{{ scope.row.effect }}</el-tag></template>
        </el-table-column>
        <el-table-column label="Action" width="90">
          <template #default="scope"><el-button text type="danger" size="small" @click="removePolicyRule(scope.$index)">Remove</el-button></template>
        </el-table-column>
      </el-table>
      <el-empty v-if="!policyRules.length" description="No capability policy rules" :image-size="48" />
      <div class="approval-actions">
        <el-button type="primary" :loading="policySaving" @click="savePolicy">Save policy</el-button>
      </div>
    </section>
    <p class="operations-note">Connector definitions and installations are read-only here; install, rotate and run them from Integration Hub. Command approvals stay plan-hash bound.</p>
  </section>
</template>


<style scoped>
.approval-actions {
  display: flex;
  min-width: 220px;
  flex-direction: column;
  align-items: stretch;
  gap: 8px;
}
.approval-note { color: #7a5b2e; font-size: 12px; line-height: 1.4; }
.claim-note { color: #54635e; font-size: 12px; }
.hash-copy { margin-left: 6px; padding: 0; }
.approval-scope { display: flex; align-items: center; gap: 14px; }
.approval-scope > span { color: #54635e; font-size: 11px; letter-spacing: 0.08em; }
.organization-link { color: #0a7f58; font-size: 12px; font-weight: 600; text-decoration: none; }
.payload-review { display: grid; gap: 4px; padding: 4px 12px 10px; }
.payload-review span { color: #54635e; font-size: 12px; }
.payload-review pre { margin: 0; padding: 10px; overflow: auto; background: #f6f8f7; color: #24332e; font-size: 12px; line-height: 1.45; }
</style>
