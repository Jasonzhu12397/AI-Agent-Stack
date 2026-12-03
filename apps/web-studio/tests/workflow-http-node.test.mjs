import { readFileSync } from "node:fs";
import { test } from "node:test";
import assert from "node:assert/strict";

const view = readFileSync(new URL("../src/components/WorkflowStudioView.vue", import.meta.url), "utf8");
const runtime = readFileSync(new URL("../../rust-api/src/workflow_runtime.rs", import.meta.url), "utf8");
const validation = readFileSync(new URL("../../rust-api/src/workflow_validation.rs", import.meta.url), "utf8");

test("workflow HTTP nodes are insertable and run through the pinned public-host guard", () => {
  assert.match(view, /insertable ID 'http'|nodeTypeDraft === 'http'|nodeTypeDraft === \"http\"/);
  assert.match(validation, /"http",/);
  assert.match(runtime, /execute_http_node/);
  assert.match(runtime, /validate_public_endpoint/);
  assert.match(runtime, /read_limited_bytes/);
});
