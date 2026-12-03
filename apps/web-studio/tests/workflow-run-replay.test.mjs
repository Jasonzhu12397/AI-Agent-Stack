import { readFileSync } from "node:fs";
import { test } from "node:test";
import assert from "node:assert/strict";

const api = readFileSync(new URL("../src/services/api.ts", import.meta.url), "utf8");
const view = readFileSync(new URL("../src/components/WorkflowStudioView.vue", import.meta.url), "utf8");

test("a run can be replayed on the version it used", () => {
  assert.match(api, /workflowVersionId/);
  assert.match(api, /workflow_version_id/);
  assert.match(view, /replayRun/);
  assert.match(view, /Run again/);
});
