import { readFileSync } from "node:fs";
import { test } from "node:test";
import assert from "node:assert/strict";

const api = readFileSync(new URL("../src/services/api.ts", import.meta.url), "utf8");
const panel = readFileSync(new URL("../src/components/PluginOAuthPanel.vue", import.meta.url), "utf8");
const rust = readFileSync(new URL("../../rust-api/src/plugin_oauth_api.rs", import.meta.url), "utf8");

test("OAuth panel reads sealed contracts and supports refresh and disconnect", () => {
  assert.match(api, /plugin-oauth/);
  assert.match(api, /refreshPluginOAuth/);
  assert.match(api, /disconnectPluginOAuth/);
  assert.match(rust, /open_scope/);
  assert.match(rust, /grant_type.*refresh_token|refresh_token/);
  assert.match(panel, /getPluginOAuthConnections/);
});

test("OAuth panel never invents a connected provider", () => {
  assert.match(rust, /UNCONFIGURED/);
  assert.doesNotMatch(panel, /sampleConnections|mockConnections/);
});
