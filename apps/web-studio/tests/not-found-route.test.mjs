import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { dirname, join } from "node:path";

const root = join(dirname(fileURLToPath(import.meta.url)), "..", "src");
const router = readFileSync(join(root, "router", "index.ts"), "utf8");
const view = readFileSync(join(root, "components", "NotFoundView.vue"), "utf8");

// An unknown URL used to render the shell with no content, which reads like a
// broken build. Every navigable surface must fall through to a real 404 page.
test("unknown paths fall through to the not-found view", () => {
  assert.match(router, /path:\s*"\/:pathMatch\(\.\*\)\*"/, "router needs a catch-all record");
  assert.match(router, /name:\s*"not-found"/, "catch-all record needs a name");
  assert.match(router, /component:\s*NotFoundView/, "catch-all must mount the 404 view");
  assert.match(router, /import NotFoundView from "\.\.\/components\/NotFoundView\.vue"/);
});

test("governance and docs redirects are not shadowed by workspace entries", () => {
  const section = router.match(/const WORKSPACE_SECTIONS[\s\S]*?\n\];/)?.[0] ?? "";
  assert.doesNotMatch(section, /"\/organization"/);
  assert.doesNotMatch(section, /"\/docs"/);
});

test("the not-found view offers a way back into the workspace", () => {
  const paths = [...view.matchAll(/path:\s*"(\/[^"]*)"/g)].map((match) => match[1]);
  assert.ok(paths.includes("/"), "404 page must link home");
  assert.ok(paths.length >= 3, `expected several shortcuts, got ${paths.join(", ")}`);
});

test("the not-found copy is translated", () => {
  const dictionary = readFileSync(join(root, "i18n", "zh.ts"), "utf8");
  for (const phrase of ["This page does not exist", "Nothing is routed at this address."]) {
    assert.ok(dictionary.includes(`"${phrase}`), `zh.ts is missing ${phrase}`);
  }
});

// Sidebar wording sends people to /plugins, /skills or /partners even though the
// canonical route is /integrations. Those are redirects now, not 404 pages.
test("integration and scheduler aliases redirect to the canonical routes", () => {
  const aliases = [...router.matchAll(/const (INTEGRATION_ALIASES|SCHEDULER_ALIASES) = \[([^\]]*)\]/g)];
  const groups = Object.fromEntries(aliases.map((m) => [m[1], m[2]]));
  assert.match(groups.INTEGRATION_ALIASES ?? "", /"\/plugins"/);
  assert.match(groups.SCHEDULER_ALIASES ?? "", /"\/schedules"/);
  assert.match(router, /path:\s*"\/integrations"/, "redirect target must be a real route");
  assert.match(router, /path:\s*"\/organization"/, "governance entry is a tab redirect");
  assert.match(router, /path:\s*"\/docs"/, "docs entry is a tab redirect");
  assert.match(router, /path:\s*"\/scheduled"/, "redirect target must be a real route");
  // A redirect must be registered before the catch-all so it wins.
  const catchAll = router.indexOf('"/:pathMatch(.*)*"');
  assert.ok(router.indexOf("INTEGRATION_ALIASES.map") < catchAll, "aliases must precede the catch-all");
});
