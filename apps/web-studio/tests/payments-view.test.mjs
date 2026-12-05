import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";

const view = readFileSync(new URL("../src/components/PaymentsView.vue", import.meta.url), "utf8");
const api = readFileSync(new URL("../src/services/api.ts", import.meta.url), "utf8");
const router = readFileSync(new URL("../src/router/index.ts", import.meta.url), "utf8");

test("payments console talks to the persisted credential and ledger APIs", () => {
  for (const fn of [
    "getPaymentCredentials",
    "putPaymentCredentials",
    "verifyPaymentCredentials",
    "getPaymentReconciliation",
  ]) {
    assert.match(api, new RegExp(`export function ${fn}`));
  }
  assert.match(api, /payments\/credentials\/\$\{channel\}/);
  assert.match(api, /billing\/reconciliation/);
});

test("payments console never renders a stored secret value", () => {
  assert.doesNotMatch(view, /report\.secret/i);
  assert.match(view, /report\.filled\.includes/);
  assert.match(view, /type="password"/);
});

test("payments is a management-center tab instead of a top-level page", () => {
  assert.match(router, /path: "\/payments", redirect: \{ path: "\/management", query: \{ tab: "payments"/);
  const center = readFileSync(
    new URL("../src/components/ManagementCenterView.vue", import.meta.url),
    "utf8",
  );
  assert.match(center, /id: "payments"/);
  assert.match(center, /<PaymentsView/);
});
