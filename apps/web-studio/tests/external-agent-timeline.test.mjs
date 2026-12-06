import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";

const api = readFileSync(new URL("../src/services/api.ts", import.meta.url), "utf8");
const view = readFileSync(new URL("../src/components/ExternalAiView.vue", import.meta.url), "utf8");
const chat = readFileSync(new URL("../src/components/ChatWorkspaceView.vue", import.meta.url), "utf8");
const zh = readFileSync(new URL("../src/i18n/zh.ts", import.meta.url), "utf8");

test("external agent task history is fetched from the settled task API", () => {
  assert.match(api, /export type ExternalAgentTask/);
  assert.match(api, /external-agent-tasks\/`/);
  assert.match(api, /export function getExternalAgentTasks/);
});

test("the External AI page lists delegated tasks with agent and settlement state", () => {
  assert.match(view, /getExternalAgentTasks/);
  assert.match(view, /const tasks = ref<ExternalAgentTask\[\]>/);
  assert.match(view, /<h2>\{\{ t\("Delegated tasks"\) \}\}<\/h2>/);
  assert.match(view, /taskType\(row\.status\)/);
  assert.match(view, /prop="completed_at"/);
});

test("assistant replies on the external boundary surface their delegation receipt", () => {
  assert.match(chat, /function isExternalTurn/);
  assert.match(chat, /message\.usage\?\.execution_target === "external_ai"/);
  assert.match(chat, /class="chat-delegation"/);
  assert.match(chat, /usageText\(message, "external_task_id"\)/);
});

test("the ledger summarises real task outcomes, not a static banner", () => {
  assert.match(view, /const taskSummary = computed/);
  assert.match(view, /taskSummary\.median/);
  assert.match(view, /class="task-summary"/);
});

test("a task can be opened without leaving the ledger", () => {
  assert.match(view, /function inspectTask/);
  assert.match(view, /v-model="taskOpen"/);
  assert.match(view, /taskDetail\.response/);
});

test("timeline labels are translated", () => {
  for (const key of ["Delegated tasks", "External delegation", "Settled"]) {
    assert.ok(zh.includes(`"${key}":`), `missing zh entry: ${key}`);
  }
});

test("an operator can run one prompt from the registry without leaving the page", () => {
  assert.match(api, /export function runExternalAgentPrompt/);
  assert.match(api, /delegate\/`/);
  assert.match(view, /runExternalAgentPrompt/);
  assert.match(view, /function openDelegation/);
  assert.match(view, /<el-dialog v-model="delegateOpen"/);
  assert.match(view, /delegation\.output/);
});

test("MCP registration exposes a pinned tool and probe reports discovered tools", () => {
  assert.match(api, /tool_name\?: string/);
  assert.match(api, /tools\?: string\[\]/);
  assert.match(view, /form\.protocol === 'mcp'/);
  assert.match(view, /result\.tools\?\.length/);
});
