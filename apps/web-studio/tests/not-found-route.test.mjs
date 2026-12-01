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
