<script setup lang="ts">
import { computed, onMounted, ref } from "vue";
import { useRoute, useRouter } from "vue-router";
import { t } from "../i18n";
import { authStatus, currentUser } from "../router";
import { acceptTenantInvitation } from "../services/api";

const route = useRoute();
const router = useRouter();
const token = computed(() => (typeof route.query.token === "string" ? route.query.token.trim() : ""));
const loading = ref(false);
const error = ref("");
const accepted = ref<{ tenant_id: string; role: string } | null>(null);

async function accept(): Promise<void> {
  if (!token.value || loading.value) return;
  loading.value = true;
  error.value = "";
  try {
    accepted.value = await acceptTenantInvitation(token.value);
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : "Invitation could not be accepted.";
  } finally {
    loading.value = false;
  }
}

onMounted(() => {
  if (authStatus.value === "authenticated" && token.value) void accept();
});
</script>

<template>
  <main class="login-page">
    <section class="login-card">
      <a class="brand" href="/">
        <span class="brand-mark">A</span>
        <span>Nova <strong>Agent Studio</strong></span>
      </a>
      <p class="eyebrow">TENANT INVITATION</p>
      <h1>{{ accepted ? "Invitation accepted" : "Join the workspace" }}</h1>
      <p v-if="!token" class="login-intro">This invitation link is missing its token. Ask an administrator for a new link.</p>
      <div v-else-if="loading" class="login-intro">Accepting your invitation...</div>
      <div v-else-if="accepted" class="login-intro">
        You have joined the tenant as {{ accepted.role }}.
        <el-button class="login-submit" type="primary" size="large" @click="router.push('/')">Continue to workspace</el-button>
      </div>
      <div v-else-if="!currentUser" class="login-intro">
        Sign in with the email address this invitation was sent to. The same browser will finish joining after sign-in.
        <router-link
          class="invitation-signin"
          :to="{ path: '/login', query: { next: route.fullPath } }"
        >Sign in to accept</router-link>
      </div>
      <el-alert v-if="error" :title="error" type="error" :show-icon="true" :closable="false" />
      <el-button v-if="currentUser && token && !accepted && !loading" type="primary" size="large" @click="accept">
        {{ t("Accept invitation") }}
      </el-button>
    </section>
  </main>
</template>

<style scoped>
.login-intro {
  margin-bottom: 24px;
  line-height: 1.6;
}
.login-card :deep(.login-submit) {
  width: 100%;
  margin-top: 20px;
}
.invitation-signin {
  display: inline-block;
  margin-top: 16px;
  color: #0b6bcb;
  font-weight: 600;
}
</style>
