import test from "node:test";
import assert from "node:assert/strict";
import {
  targetIcon,
  targetTitle,
  targetDescription,
  VISIBLE_EXECUTION_TARGETS,
  isSelectable,
  unavailableReason,
} from "../src/chat/executionTargets.ts";

const info = (overrides) => ({
  key: "eph",
  label: "EPH bootstrap",
  tools: [],
  available: false,
  reason: "agent_offline",
  detail: "No EPH agent with a fresh heartbeat is enrolled in this project.",
  ...overrides,
});

test("composer exposes the four intended execution boundaries in reference order", () => {
  assert.deepEqual(VISIBLE_EXECUTION_TARGETS, ["external_ai", "cloud", "eph", "target"]);
});

test("each boundary keeps a distinct icon and reference title", () => {
  assert.equal(targetIcon("external_ai"), "◎");
  assert.equal(targetIcon("cloud"), "▣");
  assert.equal(targetIcon("eph"), "▤");
  assert.equal(targetIcon("target"), "▤");
  assert.equal(targetIcon("local"), "⌂");
  assert.equal(targetTitle("external_ai"), "External AI (External AI Agent)");
  assert.equal(targetTitle("cloud"), "Cloud Sandbox (Cloud Isolated Execution)");
  assert.equal(targetTitle("eph"), "EPH-Agent (Bootstrap Cluster Execution)");
  assert.equal(targetTitle("target"), "Target-Agent (Target Kubernetes Cluster)");
  assert.equal(targetIcon("unknown"), "▣");
});

test("every visible boundary explains its execution responsibility", () => {
  for (const key of VISIBLE_EXECUTION_TARGETS) {
    assert.ok(targetDescription(key).length > 50);
  }
  assert.match(targetDescription("external_ai"), /A2A, MCP, and OpenAPI adapters are not enabled yet/);
  assert.match(targetDescription("eph"), /Redfish, Ironic, and BMH/);
  assert.match(targetDescription("target"), /Multi-CNI/);
});

test("only a server-confirmed boundary is selectable", () => {
  assert.equal(isSelectable(info({ available: true })), true);
  assert.equal(isSelectable(info({ available: false })), false);
  assert.equal(isSelectable(undefined), false);
});

test("an unavailable boundary explains why", () => {
  assert.equal(unavailableReason(info({})).includes("heartbeat"), true);
  assert.equal(unavailableReason(info({ detail: "", reason: "no_external_agent" })), "no_external_agent");
});
