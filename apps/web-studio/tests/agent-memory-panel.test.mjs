import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";

const view = readFileSync(
  new URL("../src/components/InfrastructureAgentsView.vue", import.meta.url),
  "utf8",
);
const actions = readFileSync(
  new URL("../../../packages/agent_memory_actions.py", import.meta.url),
  "utf8",
);
const rust = readFileSync(
  new URL("../../../apps/rust-api/src/agent_runtime_api.rs", import.meta.url),
  "utf8",
);

test("the Agent console inspects real node memory instead of sample lessons", () => {
  assert.match(view, /<h4>Agent memory<\/h4>/);
  assert.match(view, /`\$\{prefix\}\.memory\.\$\{action\}`/);
  assert.match(view, /await getAgentCommands\(node\.id\)/);
  assert.match(view, /command\.result\.experiences/);
  assert.doesNotMatch(view, /sampleExperience|mockMemory/i);
  assert.match(actions, /if action\.endswith\("\.memory\.recall"\):/);
  assert.match(actions, /if action\.endswith\("\.memory\.stats"\):/);
  assert.match(rust, /"target\.memory\.recall"/);
});

test("memory export and import stay explicit and reviewable", () => {
  assert.match(view, /runMemory\('export'\)/);
  assert.match(rust, /"target\.memory\.import",\n/);
});

test("the console can ask the Agent to rank learned repairs for a failure", () => {
  assert.match(view, /<h4>Failure diagnosis<\/h4>/);
  assert.match(view, /`\$\{prefix\}\.node_files\.diagnose`/);
  assert.match(view, /diagnosisResult.suggested_repairs/);
  assert.match(actions, /if action\.endswith\("\.node_files\.diagnose"\):/);
  assert.doesNotMatch(view, /sampleRepair|mockRepair/i);
});

test("lessons move between nodes without inventing repair data", () => {
  assert.match(view, /function downloadLessons\(\)/);
  assert.match(view, /JSON\.stringify\(memoryLessons\.value, null, 2\)/);
  assert.match(view, /readLessonFile/);
  assert.match(view, /`\$\{prefix\}\.memory\.import`/);
  assert.match(view, /Submitted for approval/);
  assert.doesNotMatch(view, /fakeLessons|sampleLessons/i);
});
