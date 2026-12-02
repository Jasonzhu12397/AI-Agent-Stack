import test from "node:test";
import assert from "node:assert/strict";
import { targetIcon, isSelectable, unavailableReason } from "../src/chat/executionTargets.ts";

const info = (overrides) => ({
  key: "eph",
  label: "EPH bootstrap",
  tools: [],
  available: false,
  reason: "agent_offline",
  detail: "No EPH agent with a fresh heartbeat is enrolled in this project.",
  ...overrides,
});

test("each boundary keeps its own glyph", () => {
  assert.equal(targetIcon("external_ai"), "◈");
  assert.equal(targetIcon("eph"), "⚙");
  assert.equal(targetIcon("target"), "◎");
  assert.equal(targetIcon("local"), "⌂");
  assert.equal(targetIcon("unknown"), "☁");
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
