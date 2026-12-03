import { readFileSync } from "node:fs";
import { test } from "node:test";
import assert from "node:assert/strict";

const view = readFileSync(new URL("../src/components/WorkflowStudioView.vue", import.meta.url), "utf8");

test("the workflow definition can lower its token ceiling", () => {
  assert.match(view, /workflowTokenBudget/);
  assert.match(view, /setWorkflowTokenBudget/);
});
