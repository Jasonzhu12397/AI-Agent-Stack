import { ref } from "vue";
import { apiBase } from "../services/api";

/**
 * One polling loop for `/health/ready`.
 *
 * The status card and the delivery matrix both read the same snapshot, so a
 * second consumer must not add a second fetch: `refreshHealth` is idempotent and
 * the interval is owned by `startHealthPolling`.
 */

type Health = { status: string; database?: string; database_dialect?: string };

export const apiStatus = ref("Checking");
export const databaseStatus = ref("Checking");
export const databaseDialect = ref("");

let polling: number | undefined;

export async function refreshHealth(): Promise<void> {
  try {
    const response = await fetch(`${apiBase}/health/ready`);
    const health = (await response.json()) as Health;
    apiStatus.value = response.ok ? "Online" : "Unavailable";
    databaseStatus.value = health.database === "ok" ? "Ready" : "Unavailable";
    databaseDialect.value = health.database_dialect ?? "";
  } catch {
    apiStatus.value = "Unavailable";
    databaseStatus.value = "Unknown";
    databaseDialect.value = "";
  }
}

export function startHealthPolling(intervalMs = 10000): void {
  if (polling !== undefined) return;
  void refreshHealth();
  polling = window.setInterval(() => void refreshHealth(), intervalMs);
}
