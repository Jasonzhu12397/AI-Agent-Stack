<script setup lang="ts">
import { t, tf } from "../i18n";
import { onMounted, ref, watch } from "vue";
import {
  addTenantMember,
  createServiceIdentity,
  createTenantInvitation,
  getProjects,
  getServiceIdentities,
  getTenantInvitations,
  getTenantMembers,
  removeTenantMember,
  revokeServiceIdentity,
  revokeTenantInvitation,
  rotateServiceIdentity,
  updateServiceIdentity,
  updateTenantMember,
  type Project,
  type ServiceIdentity,
  type ServiceIdentityRole,
  type TenantInvitation,
  type TenantMember,
} from "../services/api";

const props = defineProps<{ tenantId: string }>();
const members = ref<TenantMember[]>([]);
const invitations = ref<TenantInvitation[]>([]);
const inviteEmail = ref("");
const invitationLink = ref("");
const serviceIdentities = ref<ServiceIdentity[]>([]);
const projects = ref<Project[]>([]);
const serviceName = ref("");
const serviceRole = ref<ServiceIdentityRole>("member");
const serviceExpiry = ref<"30" | "90" | "365" | "never">("30");
const selectedProjectIds = ref<string[]>([]);
const projectGrantRole = ref<ServiceIdentityRole>("member");
const revealedToken = ref("");
const tokenDialogVisible = ref(false);
const username = ref("");
const role = ref<TenantMember["role"]>("member");
const loading = ref(false);
const submitting = ref(false);
const error = ref("");
const info = ref("");

async function refresh(): Promise<void> {
  if (!props.tenantId) {
    members.value = [];
    invitations.value = [];
    serviceIdentities.value = [];
    projects.value = [];
    return;
  }
  loading.value = true;
  error.value = "";
  try {
    const [memberRows, invitationRows, identityRows, projectPage] = await Promise.all([
      getTenantMembers(props.tenantId),
      getTenantInvitations(props.tenantId),
      getServiceIdentities(props.tenantId),
      getProjects(props.tenantId),
    ]);
    members.value = memberRows;
    invitations.value = invitationRows;
    serviceIdentities.value = identityRows;
    projects.value = projectPage.results;
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Unable to load organization members.";
  } finally {
    loading.value = false;
  }
}

async function invite(): Promise<void> {
  if (!username.value.trim()) return;
  submitting.value = true;
  error.value = "";
  info.value = "";
  try {
    await addTenantMember(props.tenantId, username.value.trim(), role.value);
    info.value = t("Member added to the organization.");
    username.value = "";
    role.value = "member";
    await refresh();
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Unable to add member.";
  } finally {
    submitting.value = false;
  }
}

async function createInvitation(): Promise<void> {
  if (!inviteEmail.value.trim()) return;
  submitting.value = true;
  error.value = "";
  info.value = "";
  invitationLink.value = "";
  try {
    const invitation = await createTenantInvitation(
      props.tenantId,
      inviteEmail.value.trim(),
      role.value,
    );
    invitationLink.value = window.location.origin + invitation.accept_url;
    info.value = t("Invitation created. Share the one-time link with the invitee.");
    inviteEmail.value = "";
    await refresh();
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Unable to create invitation.";
  } finally {
    submitting.value = false;
  }
}

async function copyInvitationLink(): Promise<void> {
  if (!invitationLink.value) return;
  try {
    await navigator.clipboard.writeText(invitationLink.value);
    info.value = t("Invitation link copied.");
  } catch {
    error.value = t("Copy failed. Select the link and copy it manually.");
  }
}

async function revokeInvitation(invitation: TenantInvitation): Promise<void> {
  if (!window.confirm("Revoke the invitation for " + invitation.email + "?")) return;
  try {
    await revokeTenantInvitation(props.tenantId, invitation.id);
    info.value = t("Invitation revoked.");
    await refresh();
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Unable to revoke invitation.";
  }
}

async function createIdentity(): Promise<void> {
  if (!serviceName.value.trim()) return;
  submitting.value = true;
  error.value = "";
  info.value = "";
  try {
    const created = await createServiceIdentity(props.tenantId, {
      name: serviceName.value.trim(),
      role: serviceRole.value,
      expires_in_days:
        serviceExpiry.value === "never" ? undefined : Number(serviceExpiry.value),
      project_grants: selectedProjectIds.value.map((projectId) => ({
        project_id: projectId,
        role: projectGrantRole.value,
      })),
    });
    revealedToken.value = created.token;
    tokenDialogVisible.value = true;
    serviceName.value = "";
    selectedProjectIds.value = [];
    await refresh();
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Unable to create service identity.";
  } finally {
    submitting.value = false;
  }
}

async function rotateIdentity(identity: ServiceIdentity): Promise<void> {
  if (!window.confirm("Rotate the token for " + identity.name + "? The current token stops working immediately.")) return;
  try {
    const rotated = await rotateServiceIdentity(props.tenantId, identity.id);
    revealedToken.value = rotated.token;
    tokenDialogVisible.value = true;
    info.value = t("Service identity token rotated.");
    await refresh();
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Unable to rotate service identity token.";
  }
}

async function changeIdentityRole(identity: ServiceIdentity, nextRole: ServiceIdentityRole): Promise<void> {
  try {
    if (nextRole !== identity.role) {
      await updateServiceIdentity(props.tenantId, identity.id, { role: nextRole });
    }
    await refresh();
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Unable to update service identity role.";
  }
}

async function revokeIdentity(identity: ServiceIdentity): Promise<void> {
  if (!window.confirm("Revoke " + identity.name + "? Its token and memberships are removed permanently.")) return;
  try {
    await revokeServiceIdentity(props.tenantId, identity.id);
    info.value = t("Service identity revoked.");
    await refresh();
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Unable to revoke service identity.";
  }
}

async function copyServiceToken(): Promise<void> {
  try {
    await navigator.clipboard.writeText(revealedToken.value);
    info.value = t("Token copied.");
  } catch {
    error.value = t("Copy failed. Select the token and copy it manually.");
  }
}

function projectName(projectId: string): string {
  return projects.value.find((project) => project.id === projectId)?.name ?? projectId;
}

function grantSummary(identity: ServiceIdentity): string {
  if (!identity.project_grants.length) return t("Tenant only");
  return identity.project_grants
    .map((grant) => projectName(grant.project_id) + " (" + grant.role + ")")
    .join(", ");
}

async function changeRole(member: TenantMember, nextRole: TenantMember["role"]): Promise<void> {
  try {
    await updateTenantMember(props.tenantId, member.id, nextRole);
    await refresh();
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Unable to update member role.";
  }
}

async function remove(member: TenantMember): Promise<void> {
  if (!window.confirm("Remove " + member.username + " from this organization?")) return;
  try {
    await removeTenantMember(props.tenantId, member.id);
    info.value = member.username + " removed.";
    await refresh();
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Unable to remove member.";
  }
}

watch(() => props.tenantId, () => void refresh());
onMounted(() => void refresh());
</script>

<template>
  <section class="operations-view">
    <header class="operations-heading">
      <div><p class="eyebrow">TENANT ACCESS CONTROL</p><h3>Organization Members</h3>
        <p>Manage tenant membership and role assignments through server-enforced RBAC.</p>
      </div>
      <el-button plain :loading="loading" @click="refresh">Refresh</el-button>
    </header>
    <el-alert v-if="error" :title="error" type="error" show-icon :closable="true" @close="error = ''" />
    <el-alert v-if="info" :title="info" type="success" show-icon :closable="true" @close="info = ''" />
    <div class="operations-panel">
      <h4>Add existing platform user</h4>
      <div class="member-invite-form">
        <el-input v-model="username" placeholder="Platform username" @keyup.enter="invite" />
        <el-select v-model="role" aria-label="Member role">
          <el-option label="Member" value="member" />
          <el-option label="Viewer" value="viewer" />
          <el-option label="Admin" value="admin" />
          <el-option label="Owner" value="owner" />
        </el-select>
        <el-button type="primary" :loading="submitting" :disabled="!username.trim()" @click="invite">Add member</el-button>
      </div>
      <p class="operations-note">Owner assignment and removal restrictions are enforced by the backend. Only an existing platform username can be added.</p>
    </div>
    <div class="operations-panel">
      <h4>Invite by email</h4>
      <div class="member-invite-form">
        <el-input v-model="inviteEmail" placeholder="name@example.com" @keyup.enter="createInvitation" />
        <el-select v-model="role" aria-label="Invitation role">
          <el-option label="Member" value="member" />
          <el-option label="Viewer" value="viewer" />
          <el-option label="Admin" value="admin" />
          <el-option label="Owner" value="owner" />
        </el-select>
        <el-button type="primary" :loading="submitting" :disabled="!inviteEmail.trim()" @click="createInvitation">Create invitation</el-button>
      </div>
      <p class="operations-note">Invitation links are bound to the email address, expire in seven days and can be accepted once.</p>
      <div v-if="invitationLink" class="invitation-link-row">
        <el-input :model-value="invitationLink" readonly />
        <el-button plain @click="copyInvitationLink">Copy link</el-button>
      </div>
    </div>
    <div class="operations-panel">
      <div class="operations-panel-heading"><h4>Invitations</h4><span>{{ invitations.length }} INVITATIONS</span></div>
      <el-table :data="invitations" size="small" class="task-table">
        <el-table-column prop="email" label="Email" min-width="180" />
        <el-table-column prop="role" label="Role" width="110" />
        <el-table-column prop="status" label="Status" width="110" />
        <el-table-column prop="expires_at" label="Expires" min-width="170" />
        <el-table-column label="Action" width="100">
          <template #default="scope">
            <el-button text type="danger" size="small" :disabled="scope.row.status !== 'pending'" @click="revokeInvitation(scope.row)">Revoke</el-button>
          </template>
        </el-table-column>
      </el-table>
      <el-empty v-if="!loading && !invitations.length" description="No invitations for this tenant" :image-size="56" />
    </div>

    <div class="operations-panel">
      <div class="operations-panel-heading"><h4>Service identities</h4><span>{{ serviceIdentities.length }} IDENTITIES</span></div>
      <p class="operations-note">Automation credentials for CI, scripts and external agents. Tokens inherit the tenant and project roles configured here and are shown only once.</p>
      <div class="member-invite-form">
        <el-input v-model="serviceName" placeholder="ci-deployer" @keyup.enter="createIdentity" />
        <el-select v-model="serviceRole" aria-label="Service identity role">
          <el-option label="Admin" value="admin" />
          <el-option label="Member" value="member" />
          <el-option label="Viewer" value="viewer" />
        </el-select>
        <el-select v-model="serviceExpiry" aria-label="Token expiry">
          <el-option label="30 days" value="30" />
          <el-option label="90 days" value="90" />
          <el-option label="1 year" value="365" />
          <el-option label="Never expires" value="never" />
        </el-select>
        <el-button type="primary" :loading="submitting" :disabled="!serviceName.trim()" @click="createIdentity">Create identity</el-button>
      </div>
      <div class="member-invite-form">
        <el-select v-model="selectedProjectIds" multiple collapse-tags placeholder="Projects" aria-label="Project grants">
          <el-option v-for="project in projects" :key="project.id" :label="project.name" :value="project.id" />
        </el-select>
        <el-select v-model="projectGrantRole" aria-label="Project grant role">
          <el-option label="Admin" value="admin" />
          <el-option label="Member" value="member" />
          <el-option label="Viewer" value="viewer" />
        </el-select>
      </div>
      <p class="operations-note">Selected projects receive the chosen project role. Leave empty for tenant-level access only.</p>
      <el-table :data="serviceIdentities" size="small" class="task-table">
        <el-table-column prop="name" label="Name" min-width="150" />
        <el-table-column label="Role" width="130">
          <template #default="scope">
            <el-select :model-value="scope.row.role" size="small" @change="(value: ServiceIdentityRole) => changeIdentityRole(scope.row, value)">
              <el-option label="Admin" value="admin" />
              <el-option label="Member" value="member" />
              <el-option label="Viewer" value="viewer" />
            </el-select>
          </template>
        </el-table-column>
        <el-table-column label="Projects" min-width="160">
          <template #default="scope">
            {{ grantSummary(scope.row) }}
          </template>
        </el-table-column>
        <el-table-column prop="status" label="Status" width="100" />
        <el-table-column label="Expires" min-width="170">
          <template #default="scope">{{ scope.row.expires_at ?? "Never" }}</template>
        </el-table-column>
        <el-table-column label="Last used" min-width="170">
          <template #default="scope">{{ scope.row.last_used_at ?? "Never" }}</template>
        </el-table-column>
        <el-table-column label="Actions" width="160">
          <template #default="scope">
            <el-button text size="small" :disabled="scope.row.status !== 'active'" @click="rotateIdentity(scope.row)">Rotate</el-button>
            <el-button text type="danger" size="small" :disabled="scope.row.status === 'revoked'" @click="revokeIdentity(scope.row)">Revoke</el-button>
          </template>
        </el-table-column>
      </el-table>
      <el-empty v-if="!loading && !serviceIdentities.length" description="No service identities for this tenant" :image-size="56" />
    </div>
    <div class="operations-panel">
      <div class="operations-panel-heading"><h4>Tenant members</h4><span>{{ members.length }} MEMBERS</span></div>
      <el-table :data="members" size="small" class="task-table">
        <el-table-column prop="username" label="User" min-width="140" />
        <el-table-column prop="email" label="Email" min-width="180" />
        <el-table-column label="Role" min-width="130">
          <template #default="scope">
            <el-select :model-value="scope.row.role" size="small" @change="(value: TenantMember['role']) => changeRole(scope.row, value)">
              <el-option label="Owner" value="owner" /><el-option label="Admin" value="admin" />
              <el-option label="Member" value="member" /><el-option label="Viewer" value="viewer" />
            </el-select>
          </template>
        </el-table-column>
        <el-table-column label="Action" width="100">
          <template #default="scope"><el-button text type="danger" size="small" @click="remove(scope.row)">Remove</el-button></template>
        </el-table-column>
      </el-table>
      <el-empty v-if="!loading && !members.length" description="No members returned for this tenant" :image-size="56" />
    </div>
  </section>
</template>
