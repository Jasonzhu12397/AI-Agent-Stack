import { readFileSync } from "node:fs";
import { test } from "node:test";
import assert from "node:assert/strict";

const rail = readFileSync(new URL("../src/components/WorkspaceRail.vue", import.meta.url), "utf8");

const SURFACES = [
  "/",
  "/chat",
  "/scheduled",
  "/agents",
  "/teams",
  "/workflows",
  "/models",
  "/marketplace",
  "/knowledge",
  "/management?tab=plugins",
];

test("every control-plane surface is a visible rail destination", () => {
  for (const path of SURFACES) {
    assert.ok(
      rail.includes(`to: "${path}"`),
      `${path} must be reachable from the rail`,
    );
  }
});

test("management modules live in one center, with Metal3 sub-tabs", () => {
  for (const path of ["/integrations", "/external-ai", "/organization", "/docs", "/infrastructure", "/bmc", "/kubernetes", "/registry", "/governance", "/payments", "/backend", "/audit"]) {
    assert.doesNotMatch(rail, new RegExp(`to: "${path.replace("/", "\\/")}"`));
  }
  const view = readFileSync(
    new URL("../src/components/Metal3FleetView.vue", import.meta.url),
    "utf8",
  );
  for (const id of ["bmc", "kubernetes", "registry"]) {
    assert.match(view, new RegExp(`id: "${id}"`));
  }
  const center = readFileSync(
    new URL("../src/components/ManagementCenterView.vue", import.meta.url),
    "utf8",
  );
  for (const id of ["plugins", "external-ai", "metal3", "governance", "payments", "backend", "audit", "organization", "docs"]) {
    assert.match(center, new RegExp(`id: "${id}"`));
  }
});

test("secondary surfaces expand inline under More instead of a popover", () => {
  assert.doesNotMatch(rail, /el-popover/, "secondary destinations must expand inside the rail");
  assert.match(rail, /function moreOpen\(group:/);
  assert.match(rail, /function toggleMore\(key: string\)/);
  assert.match(rail, /group\.items\.slice\(0, group\.primaryCount\)/);
  assert.match(rail, /group\.items\.slice\(group\.primaryCount\)/);
  assert.doesNotMatch(rail, /label: t\("Build"\)/, "the invented Build group is gone");
  const plugins = rail.slice(rail.indexOf('key: "plugins"'), rail.indexOf(']);', rail.indexOf('key: "plugins"')));
  assert.match(plugins, /primaryCount: 1/, "only the plugin center stays pinned in that group");
  assert.match(plugins, /to: "\/agents"/, "plugin and skill workbenches stay in the rail behind More");
});

test("rail groups stay readable and translated", () => {
  for (const key of ["Create", "Plugins & skills"]) {
    assert.match(rail, new RegExp(`label: t\\("${key}"\\)`), `group ${key} must use the locale engine`);
  }
});
