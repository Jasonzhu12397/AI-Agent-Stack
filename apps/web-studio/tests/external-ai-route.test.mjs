import { readFileSync } from "node:fs";
import { test } from "node:test";
import assert from "node:assert/strict";

const router = readFileSync(new URL("../src/router/index.ts", import.meta.url), "utf8");

test("external-ai resolves to its own view, not the generic workspace", () => {
  assert.equal((router.match(/path: "\/external-ai"/g) ?? []).length, 1);
  assert.match(router, /name: "external-ai",\n\s+component: ExternalAiView/);
});
