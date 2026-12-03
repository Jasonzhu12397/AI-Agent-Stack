import { readFileSync } from "node:fs";
import { test } from "node:test";
import assert from "node:assert/strict";

const view = readFileSync(new URL("../src/components/WorkflowStudioView.vue", import.meta.url), "utf8");
const runtime = readFileSync(new URL("../../rust-api/src/workflow_runtime.rs", import.meta.url), "utf8");
const validation = readFileSync(new URL("../../rust-api/src/workflow_validation.rs", import.meta.url), "utf8");

test("workflow wait nodes expose a bounded pause", () => {
  assert.match(view, /addWorkflowNode\('wait'\)/);
  assert.match(view, /duration_seconds/);
  assert.match(validation, /"wait",/);
  assert.match(runtime, /"wait" =>/);
});
