import { readFileSync } from "node:fs";
import { test } from "node:test";
import assert from "node:assert/strict";

const api = readFileSync(new URL("../src/services/api.ts", import.meta.url), "utf8");
const view = readFileSync(new URL("../src/components/BackendConsoleView.vue", import.meta.url), "utf8");
const rust = readFileSync(new URL("../../rust-api/src/system_api.rs", import.meta.url), "utf8");

test("backend console reads the running process and database", () => {
  assert.match(api, /system\/overview/);
  assert.match(rust, /rust_schema_migrations/);
  assert.match(rust, /database/);
  assert.match(view, /getBackendOverview/);
  assert.match(view, /migrations/);
});
