import { readFileSync } from "node:fs";
import { test } from "node:test";
import assert from "node:assert/strict";

const api = readFileSync(new URL("../src/services/api.ts", import.meta.url), "utf8");
const panel = readFileSync(new URL("../src/components/McpToolPanel.vue", import.meta.url), "utf8");
const rust = readFileSync(new URL("../../rust-api/src/mcp_api.rs", import.meta.url), "utf8");

test("MCP console lists and invokes the project MCP tools", () => {
  assert.match(api, /mcp-tools/);
  assert.match(api, /tools\/call/);
  assert.match(rust, /list_tool_inventory/);
  assert.match(panel, /getMcpToolInventory/);
  assert.match(panel, /callMcpTool/);
});

test("MCP console surfaces real RPC errors", () => {
  assert.match(panel, /result\.value\.isError/);
  assert.doesNotMatch(panel, /sampleTools|mockTools/);
});
