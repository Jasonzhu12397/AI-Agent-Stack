import type { ExecutionTarget, ExecutionTargetInfo } from "../services/api";

/** Glyph per boundary so the chip and the rail agree on what is selected. */
export const TARGET_ICONS: Record<ExecutionTarget, string> = {
  external_ai: "◈",
  cloud: "☁",
  eph: "⚙",
  target: "◎",
  local: "⌂",
};

export function targetIcon(key: string): string {
  return TARGET_ICONS[key as ExecutionTarget] ?? "☁";
}

/**
 * A boundary is selectable only when the server said it is connected. The
 * browser cannot promote an offline agent to "online" by guessing.
 */
export function isSelectable(info: ExecutionTargetInfo | undefined): boolean {
  return Boolean(info && info.available);
}

export function unavailableReason(info: ExecutionTargetInfo): string {
  return info.detail || info.reason || "not connected";
}
