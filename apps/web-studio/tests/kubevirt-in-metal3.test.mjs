import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";

const view = readFileSync(new URL("../src/components/Metal3FleetView.vue", import.meta.url), "utf8");
const rust = readFileSync(new URL("../../../apps/rust-api/src/agent_runtime_api.rs", import.meta.url), "utf8");
const agent = readFileSync(new URL("../../../apps/target_agent/main.py", import.meta.url), "utf8");

test("KubeVirt is a Metal3 view fed by a real Target Agent command", () => {
  assert.match(view, /type FleetTab =[\s\S]*?"addons"/);
  assert.doesNotMatch(view, /id: "kubevirt"/);
  assert.doesNotMatch(view, /id: "kubeovn"/);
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

test("node bundles live under the OS image tab, not as a separate navigation entry", () => {
  const osImages = readFileSync(new URL("../src/components/OsImagesView.vue", import.meta.url), "utf8");
  const bundles = readFileSync(new URL("../src/components/NodeBundlesView.vue", import.meta.url), "utf8");
  const api = readFileSync(new URL("../src/services/api.ts", import.meta.url), "utf8");
  const runner = readFileSync(new URL("../../../packages/node_files_runner.py", import.meta.url), "utf8");
  assert.match(view, /type FleetTab =[\s\S]*?"images"/);
  assert.doesNotMatch(view, /id: "bundles"/);
  assert.match(osImages, /<NodeBundlesView/);
  assert.match(bundles, /bundle_sha256: bundle\.sha256/);
  assert.match(bundles, /manifest_name: "manifest\.yaml"/);
  assert.doesNotMatch(bundles, /\bmanifest: "manifest\.yaml"/);
  assert.doesNotMatch(bundles, /uploadNodeBundle|deleteNodeBundle|createNodeBundleTicket/);
  assert.doesNotMatch(api, /node-bundles\/.*ticket/s);
  assert.match(runner, /def resolve_image_bundle/);
  assert.doesNotMatch(runner, /bundle_url/);
  assert.match(runner, /NODE_FILES_BUNDLE_NOT_PROVISIONED/);
});

test("node bundle dispatch history is the real project command ledger", () => {
  const bundles = readFileSync(new URL("../src/components/NodeBundlesView.vue", import.meta.url), "utf8");
  assert.match(bundles, /getProjectAgentCommands\(props\.tenantId, props\.projectId, \{ limit: 100 \}\)/);
  assert.match(bundles, /command\.command_type\.includes\("\.node_files\."\)/);
  assert.match(bundles, /await approveAgentCommand\(command\.id, command\.plan_hash\)/);
  assert.match(bundles, /needsSecondApprover\(command\.id\)|needsSecondApprover\(command\)/);
  assert.match(bundles, /A second tenant admin must approve this request/);
  assert.match(bundles, /await cancelAgentCommand\(command\.id\)/);
  assert.doesNotMatch(bundles, /mockCommand|sampleExecution/i);
});

test("operators copy the reviewed digest instead of downloading a bundle", () => {
  const bundles = readFileSync(new URL("../src/components/NodeBundlesView.vue", import.meta.url), "utf8");
  assert.match(bundles, /navigator\.clipboard\.writeText\(bundle\.sha256\)/);
  assert.doesNotMatch(bundles, /async function download\(bundle: NodeBundle\)/);
  assert.doesNotMatch(bundles, /Download build lock/);
});

test("execute dispatches can opt into learned repair and declared rollback", () => {
  const bundles = readFileSync(new URL("../src/components/NodeBundlesView.vue", import.meta.url), "utf8");
  const runner = readFileSync(new URL("../../../packages/node_files_runner.py", import.meta.url), "utf8");
  assert.match(bundles, /bundle_id: bundle\.id/);
  assert.match(bundles, /payload\.auto_repair = dispatchAutoRepair\.value/);
  assert.match(bundles, /payload\.rollback_on_failure = dispatchRollback\.value/);
  assert.match(bundles, /dispatchAction\.value === "execute"/);
  assert.match(runner, /auto_repair = bool\(payload\.get\("auto_repair", False\)\)/);
  assert.match(runner, /if rollback_on_failure:/);
});
