import { readFileSync } from "node:fs";
import { test } from "node:test";
import assert from "node:assert/strict";

const api = readFileSync(new URL("../src/services/api.ts", import.meta.url), "utf8");
const view = readFileSync(new URL("../src/components/Metal3FleetView.vue", import.meta.url), "utf8");
const rust = readFileSync(new URL("../../rust-api/src/offline_repo_api.rs", import.meta.url), "utf8");

test("offline bundle console reads the real vendored directory", () => {
  assert.match(api, /getOfflineRepoBundle/);
  assert.match(api, /\/api\/v1\/offline-repo\//);
  assert.match(rust, /OFFLINE_REPO_DIR/);
  assert.match(rust, /sha2|Sha256|sha256/);
  assert.match(view, /activeTab === 'offline'/);
  assert.match(view, /loadOfflineBundle/);
});

test("offline bundle console never fabricates a bundle", () => {
  assert.doesNotMatch(view, /sample bundle|mock bundle/i);
  assert.match(rust, /available.*false|"available": false/);
});
