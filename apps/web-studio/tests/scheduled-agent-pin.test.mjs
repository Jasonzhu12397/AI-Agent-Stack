import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";

const view = readFileSync(new URL("../src/components/ScheduledJobsView.vue", import.meta.url), "utf8");
const api = readFileSync(new URL("../src/services/api.ts", import.meta.url), "utf8");

test("a scheduled job records the external agent it pins", () => {
  assert.match(api, /external_agent_id: string \| null;/);
  assert.match(api, /external_agent_id\?: string \| null;/);
  assert.match(view, /form\.value\.external_agent_id/);
  assert.match(view, /agent\.last_status === "online"/);
});

test("the list shows which agent a job reaches", () => {
  assert.match(view, /function agentLabel/);
  assert.match(view, /job\.execution_target === 'external_ai'/);
  assert.match(view, /⟺|⇄/);
});
