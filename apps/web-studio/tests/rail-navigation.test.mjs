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
  "/management",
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

test("the rail does not hide surfaces behind a More popover", () => {
  assert.doesNotMatch(rail, /el-popover/, "a popover hid eleven workbenches once; keep them in the list");
  assert.doesNotMatch(rail, /moreItems/, "secondary destinations must stay first-class");
});

test("rail groups stay readable and translated", () => {
  for (const key of ["Create", "Build", "Connect"]) {
    assert.match(rail, new RegExp(`label: t\\("${key}"\\)`), `group ${key} must use the locale engine`);
  }
});
