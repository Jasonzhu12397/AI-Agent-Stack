import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";

const view = readFileSync(new URL("../src/components/Metal3FleetView.vue", import.meta.url), "utf8");
const rust = readFileSync(new URL("../../../apps/rust-api/src/agent_runtime_api.rs", import.meta.url), "utf8");
const agent = readFileSync(new URL("../../../apps/target_agent/main.py", import.meta.url), "utf8");

test("KubeVirt is a Metal3 view fed by a real Target Agent command", () => {
  assert.match(view, /type FleetTab =[\s\S]*?"kubevirt"/);
  assert.match(view, /createAgentCommand\(agent\.id, "target\.kubevirt\.observe", \{\}\)/);
  assert.match(rust, /"target\.kubevirt\.observe"/);
  assert.match(agent, /if action == "target\.kubevirt\.observe":/);
  assert.match(agent, /virtualmachineinstances\.virtualmachine\.kubevirt\.io/);
});

test("the KubeVirt view has no fallback sample inventory", () => {
  assert.doesNotMatch(view, /DGX|sampleVm|mockVm/i);
  assert.match(view, /kubevirtError\.value = t\("KubeVirt is not reachable/);
  assert.match(view, /The Target Agent did not answer the KubeVirt inventory in time/);
});
