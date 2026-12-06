import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";

const api = readFileSync(new URL("../src/services/api.ts", import.meta.url), "utf8");
const view = readFileSync(new URL("../src/components/AuditView.vue", import.meta.url), "utf8");

test("global audit client uses the platform-admin endpoints", () => {
  assert.match(api, /export function getGlobalAuditEvents/);
  assert.match(api, /"\/api\/v1\/audit-events\/global\/\?"/);
  assert.match(api, /export function verifyGlobalAuditChain/);
  assert.match(api, /"\/api\/v1\/audit-events\/global\/verify\/"/);
});

test("audit view renders the global chain only after an authorised fetch", () => {
  assert.match(view, /fetchGlobalAuditPage\(\)/);
  assert.match(view, /getGlobalAuditEvents\(\{/);
  assert.match(view, /verifyGlobalAuditChain\(\)/);
  assert.match(view, /globalAuditAvailable/);
  assert.match(view, /Platform authentication chain/);
  assert.match(view, /cause instanceof ApiError && cause.status === 403/);
});

test("tenant audit client sends text, outcome, date and pagination filters", () => {
  assert.match(api, /export type AuditEventQuery/);
  assert.match(api, /query\.set\("q", options\.q\.trim\(\)\)/);
  assert.match(api, /query\.set\("outcome", options\.outcome\.trim\(\)\)/);
  assert.match(api, /query\.set\("from", options\.from\)/);
  assert.match(api, /query\.set\("to", options\.to\)/);
  assert.match(view, /fetchAuditPage\(\)/);
  assert.match(view, /auditSearch/);
  assert.match(view, /auditOutcome/);
  assert.match(view, /auditRange/);
  assert.match(view, /el-pagination/);
});

test("audit rows open an inspection drawer with hashes and metadata", () => {
  assert.match(view, /@row-click="showAuditEvent"/);
  assert.match(view, /auditDetailOpen/);
  assert.match(view, /JSON.stringify\(auditDetail\?\.metadata/);
  assert.match(view, /auditDetail\.event_hash/);
});

test("the CSV export reuses the tenant audit filters", () => {
  assert.match(api, /export async function exportAuditEvents/);
  assert.match(api, /options\.q\.trim\(\)/);
  assert.match(api, /options\.outcome\.trim\(\)/);
  assert.match(view, /exportAuditEvents\(props\.tenantId, \{/);
  assert.match(view, /q: auditSearch\.value/);
});

test("the global chain has its own text, outcome, date and page controls", () => {
  assert.match(api, /export type GlobalAuditEventQuery/);
  assert.match(api, /query\.set\("q", options\.q\.trim\(\)\)/);
  assert.match(view, /globalSearch/);
  assert.match(view, /globalOutcome/);
  assert.match(view, /globalRange/);
  assert.match(view, /@current-change="changeGlobalPage"/);
});

test("global CSV export carries the active filters", () => {
  assert.match(api, /exportGlobalAuditEvents\(\s*\n?\s*options/);
  assert.match(view, /exportGlobalAuditEvents\(\{\s*\n?\s*q: globalSearch\.value/s);
  assert.match(view, /outcome: globalOutcome\.value/);
  assert.match(view, /from: globalRange\.value\?\.\[0\]/);
});
