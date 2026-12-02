import type { ExecutionTarget, ExecutionTargetInfo } from "../services/api";

/** Glyph per boundary so the chip and the rail agree on what is selected. */
export const TARGET_ICONS: Record<ExecutionTarget, string> = {
  external_ai: "◎",
  cloud: "▣",
  eph: "▤",
  target: "▤",
  local: "⌂",
};

/** The composer presents the four supported remote execution choices. */
export const VISIBLE_EXECUTION_TARGETS: readonly ExecutionTarget[] = [
  "external_ai",
  "cloud",
  "eph",
  "target",
];

const TARGET_TITLES: Record<ExecutionTarget, string> = {
  external_ai: "External AI (External AI Agent)",
  cloud: "Cloud Sandbox (Cloud Isolated Execution)",
  eph: "EPH-Agent (Bootstrap Cluster Execution)",
  target: "Target-Agent (Target Kubernetes Cluster)",
  local: "Local machine",
};

const TARGET_DESCRIPTIONS: Record<ExecutionTarget, string> = {
  external_ai:
    "Connect third-party AI agents through the currently supported REST or OpenAI-compatible adapters. A2A, MCP, and OpenAPI adapters are not enabled yet.",
  cloud:
    "Isolated cloud execution for general AI chat and coding, or coordinating EPH/Target-Agent tasks.",
  eph:
    "Single-node EPH-like OS bootstrap environment for first-time Redfish, Ironic, and BMH provisioning.",
  target:
    "Target Kubernetes control plane for BMH takeover, Multi-CNI operations, and cluster self-healing.",
  local: "Run approved diagnostics on the member's local machine.",
};

export function targetIcon(key: string): string {
  return TARGET_ICONS[key as ExecutionTarget] ?? TARGET_ICONS.cloud;
}

export function targetTitle(key: ExecutionTarget): string {
  return TARGET_TITLES[key] ?? TARGET_TITLES.cloud;
}

export function targetDescription(key: ExecutionTarget): string {
  return TARGET_DESCRIPTIONS[key] ?? TARGET_DESCRIPTIONS.cloud;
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
