import test from "node:test";
import assert from "node:assert/strict";
import {
  SESSION_TOKEN_HEADER,
  SESSION_TOKEN_KEY,
  sessionTokenHeaders,
} from "../src/domain/sessionToken.ts";

test("session token header is empty without a token", () => {
  assert.deepEqual(sessionTokenHeaders(""), {});
  assert.deepEqual(sessionTokenHeaders(null), {});
  assert.deepEqual(sessionTokenHeaders(undefined), {});
});

test("session token header carries the stored token", () => {
  assert.deepEqual(sessionTokenHeaders("abc123"), {
    [SESSION_TOKEN_HEADER]: "abc123",
  });
  assert.equal(SESSION_TOKEN_KEY, "agent-stack-session-token");
});
