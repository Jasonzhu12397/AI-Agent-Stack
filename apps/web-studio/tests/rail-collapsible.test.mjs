import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";

const rail = readFileSync(new URL("../src/components/WorkspaceRail.vue", import.meta.url), "utf8");

test("rail groups expand and collapse like the Doubao sidebar", () => {
  assert.match(rail, /const RAIL_GROUPS_KEY/);
  assert.match(rail, /function toggleGroup/);
  assert.match(rail, /:aria-expanded="openGroups\.has\(group\.key\)"/);
  assert.match(rail, /v-if="openGroups\.has\(group\.key\)"/);
});

test("a collapsed group can never hide the active page", () => {
  assert.match(rail, /group\.items\.some\(\(item\) => isActive\(item\.to\)\)/);
  assert.match(rail, /rail-group-chevron/);
});
