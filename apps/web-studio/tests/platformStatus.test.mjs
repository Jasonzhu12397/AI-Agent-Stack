import test from "node:test";
import assert from "node:assert/strict";
import {
  databaseName,
  platformFoundationDetail,
  queueLabel,
} from "../src/domain/platformStatus.ts";

test("names the engine the API reported", () => {
  assert.equal(databaseName("postgresql"), "PostgreSQL");
  assert.equal(databaseName("sqlite"), "SQLite");
  assert.equal(databaseName(""), "Database");
  assert.equal(databaseName("unknown"), "Database");
});

test("queue label follows the engine", () => {
  assert.equal(queueLabel("sqlite"), "Durable SQLite queue");
  assert.equal(queueLabel("postgresql"), "Durable PostgreSQL queue");
  assert.equal(queueLabel(""), "Durable PostgreSQL queue");
});

test("the foundation line stops advertising PostgreSQL on a SQLite preview", () => {
  const preview = platformFoundationDetail("sqlite");
  assert.match(preview, /SQLite preview store/);
  assert.doesNotMatch(preview, /PostgreSQL, Redis and durable task queue\.$/);

  const production = platformFoundationDetail("postgresql");
  assert.match(production, /PostgreSQL, Redis and durable task queue\./);
});
