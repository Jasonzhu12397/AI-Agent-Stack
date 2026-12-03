import { readFileSync } from "node:fs";
import { test } from "node:test";
import assert from "node:assert/strict";

const view = readFileSync(new URL("../src/components/WorkflowStudioView.vue", import.meta.url), "utf8");

test("agent nodes expose an optional token budget", () => {
  assert.match(view, /Token budget \(optional\)/);
  assert.match(view, /token_budget/);
});
