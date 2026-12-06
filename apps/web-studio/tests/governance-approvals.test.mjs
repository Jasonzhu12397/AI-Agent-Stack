import { readFileSync } from "node:fs";
import { test } from "node:test";
import assert from "node:assert/strict";

const view = readFileSync(new URL("../src/components/GovernanceView.vue", import.meta.url), "utf8");

test("governance loads every project command instead of paging node by node", () => {
  assert.match(view, /getProjectAgentCommands\(props\.tenantId, props\.projectId, \{ limit: 200 \}\)/);
  assert.doesNotMatch(view, /getAgentCommands\(node\.id\)/);
});

test("governance exposes approval, cancellation and hash handoff", () => {
  assert.match(view, /await approveAgentCommand\(command\.id, command\.plan_hash\)/);
  assert.match(view, /await cancelAgentCommand\(command\.id\)/);
  assert.match(view, /await navigator\.clipboard\.writeText\(command\.plan_hash\)/);
  assert.match(view, /A second tenant admin must approve this request/);
  assert.match(view, /needsSecondApprover\(scope\.row\)/);
  assert.match(view, /type="expand"/);
  assert.match(view, /JSON\.stringify\(scope\.row\.payload, null, 2\)/);
  assert.match(view, /const visibleCommands = computed/);
  assert.match(view, /scope\.value === "pending"/);
  assert.match(view, /<el-table :data="visibleCommands"/);
  assert.match(view, /scope\.row\.status === 'waiting_approval' \|\| scope\.row\.status === 'queued'/);
  assert.match(view, /Awaiting Agent claim/);
  assert.match(view, /getTenantMembers\(props\.tenantId\)/);
  assert.match(view, /needsSecondAdministrator/);
  assert.match(view, /Approve this immutable command\?/);
  assert.match(view, /window\.setInterval\(/);
});
