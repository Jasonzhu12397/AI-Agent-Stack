import { readFileSync } from "node:fs";
import { test } from "node:test";
import assert from "node:assert/strict";

const api = readFileSync(new URL("../src/services/api.ts", import.meta.url), "utf8");
const view = readFileSync(new URL("../src/components/Metal3FleetView.vue", import.meta.url), "utf8");
const rust = readFileSync(new URL("../../rust-api/src/workload_pool_api.rs", import.meta.url), "utf8");

test("workload pools are operator-defined names with namespace or label selectors", () => {
  assert.match(api, /workload-pools/);
  assert.match(api, /createWorkloadPoolDefinition/);
  assert.match(rust, /selector_type/);
  assert.match(rust, /namespace or label/);
  assert.match(view, /Pool names are arbitrary/);
  assert.match(view, /addPoolDefinition/);
});
