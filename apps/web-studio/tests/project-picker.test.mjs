import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

const chatSource = readFileSync(
  new URL("../src/components/ChatWorkspaceView.vue", import.meta.url),
  "utf8",
);
const workspaceSource = readFileSync(
  new URL("../src/state/workspace.ts", import.meta.url),
  "utf8",
);

test("chat project picker renders selectable projects and all three starter templates", () => {
  assert.match(chatSource, /v-for="project in visibleProjects"/);
  assert.match(chatSource, /v-model="projectSearch"/);
  assert.match(chatSource, /v-for="template in projectTemplates"/);
  assert.match(chatSource, /Enterprise Data & AI Connectors/);
  assert.match(chatSource, /Infrastructure & SRE Ops/);
  assert.match(chatSource, /BareMetal & Cloud Native Infra/);
  assert.match(chatSource, /Create a custom project/);
});

test("project picker card styles target the actual picker container", () => {
  assert.match(chatSource, /class="chat-project-picker"/);
  assert.match(chatSource, /\.chat-project-picker \.chat-project-option/);
  assert.match(chatSource, /\.chat-project-picker \.chat-project-template/);
});

test("creating a starter project preserves its template slug", () => {
  assert.match(chatSource, /createWorkspaceProject\(template\.name, template\.slug\)/);
  assert.match(workspaceSource, /requestedSlug\?: string/);
  assert.match(workspaceSource, /while \(existing\.has\(slug\)\)/);
});
