import { readFileSync } from "node:fs";
import { test } from "node:test";
import assert from "node:assert/strict";

const router = readFileSync(new URL("../src/router/index.ts", import.meta.url), "utf8");

test("external-ai is a tab of the management center", () => {
  assert.equal((router.match(/path: "\/external-ai"/g) ?? []).length, 1);
  assert.match(router, /path: "\/external-ai", redirect: \{ path: "\/management", query: \{ tab: "external-ai" \} \}/);
  const center = readFileSync(
    new URL("../src/components/ManagementCenterView.vue", import.meta.url),
    "utf8",
  );
  assert.match(center, /id: "external-ai"/);
  assert.match(center, /<ExternalAiView/);
});
