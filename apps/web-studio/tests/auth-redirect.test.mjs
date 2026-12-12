import test from "node:test";
import assert from "node:assert/strict";
import { safeNextPath } from "../src/router/guard.ts";

test("post-login redirects stay on this origin", () => {
  assert.equal(safeNextPath("/management?tab=organization"), "/management?tab=organization");
  assert.equal(safeNextPath("/accept-invitation?token=inv_abc"), "/accept-invitation?token=inv_abc");
  assert.equal(safeNextPath("https://evil.example"), "/");
  assert.equal(safeNextPath("//evil.example"), "/");
  assert.equal(safeNextPath("/\\evil.example"), "/");
  assert.equal(safeNextPath("/path\r\nLocation: https://evil.example"), "/");
  assert.equal(safeNextPath(null), "/");
});
