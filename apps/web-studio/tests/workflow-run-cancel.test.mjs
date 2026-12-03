import { readFileSync } from "node:fs";
import { test } from "node:test";
import assert from "node:assert/strict";

const view = readFileSync(new URL("../src/components/WorkflowStudioView.vue", import.meta.url), "utf8");

test("running workflow runs can be cancelled", () => {
  assert.match(view, /cancelTask/);
  assert.match(view, /canCancelRun/);
  assert.match(view, /Cancel run/);
});
