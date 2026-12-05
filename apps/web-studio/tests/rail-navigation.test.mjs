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
  "/integrations",
  "/external-ai",
  "/infrastructure",
  "/registry",
  "/governance",
  "/audit",
  "/organization",
  "/docs",
];

test("every control-plane surface is a visible rail destination", () => {
  for (const path of SURFACES) {
    assert.match(
      rail,
      new RegExp(`to: "${path.replace("/", "\\/")}"`),
      `${path} must be reachable from the rail`,
    );
  }
});

test("BMC and Kubernetes are tabs inside Metal3, not separate rail surfaces", () => {
  assert.doesNotMatch(rail, /to: "\/bmc"/);
  assert.doesNotMatch(rail, /to: "\/kubernetes"/);
  const view = readFileSync(
    new URL("../src/components/Metal3FleetView.vue", import.meta.url),
    "utf8",
  );
  assert.match(view, /id: "bmc"/);
  assert.match(view, /id: "kubernetes"/);
  assert.match(view, /activeTab === 'kubernetes'/);
});

test("the rail does not hide surfaces behind a More popover", () => {
  assert.doesNotMatch(rail, /el-popover/, "a popover hid eleven workbenches once; keep them in the list");
  assert.doesNotMatch(rail, /moreItems/, "secondary destinations must stay first-class");
});

test("rail groups stay readable and translated", () => {
  for (const key of ["Create", "Build", "Connect", "Operate", "Govern"]) {
    assert.match(rail, new RegExp(`label: t\\("${key}"\\)`), `group ${key} must use the locale engine`);
  }
});
