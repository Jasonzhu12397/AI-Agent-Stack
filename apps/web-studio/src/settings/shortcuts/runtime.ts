import { normalizeCombination, type ShortcutBindings } from "./logic.ts";

export const SHORTCUT_STORAGE_KEY = "ai-agent-studio-shortcuts";

export type ShortcutActionId =
  | "settings.open"
  | "command.palette"
  | "sidebar.toggle"
  | "agent.new"
  | "workflow.run";

export type ShortcutHandlers = Partial<Record<ShortcutActionId, () => void>>;

export type ShortcutPlatform = "mac" | "other";

export interface KeyboardLike {
  key: string;
  code?: string;
  ctrlKey?: boolean;
  metaKey?: boolean;
  altKey?: boolean;
  shiftKey?: boolean;
  isComposing?: boolean;
  defaultPrevented?: boolean;
  preventDefault?: () => void;
  stopPropagation?: () => void;
  target?: unknown;
}

interface ParsedCombination {
  modifiers: Set<"Ctrl" | "Alt" | "Shift" | "Meta">;
  key: string;
}

/** Registry entries are written as "Mod+K", so the parser accepts that token too. */
export function parseShortcut(combination: string, platform: ShortcutPlatform = "other"): ParsedCombination | null {
  if (typeof combination !== "string") return null;
  const parts = combination
    .split("+")
    .map((part) => part.trim())
    .filter(Boolean);
  if (parts.length < 2) return null;
  const modifiers = new Set<"Ctrl" | "Alt" | "Shift" | "Meta">();
  let key = "";
  for (const part of parts) {
    const lower = part.toLowerCase();
    if (lower === "mod" || lower === "cmdorctrl" || lower === "commandorcontrol") {
      modifiers.add(platform === "mac" ? "Meta" : "Ctrl");
      continue;
    }
    if (lower === "ctrl" || lower === "control" || lower === "ctl") {
      modifiers.add("Ctrl");
      continue;
    }
    if (lower === "alt" || lower === "option" || lower === "opt") {
      modifiers.add("Alt");
      continue;
    }
    if (lower === "shift") {
      modifiers.add("Shift");
      continue;
    }
    if (lower === "meta" || lower === "cmd" || lower === "command" || lower === "win" || lower === "super") {
      modifiers.add("Meta");
      continue;
    }
    if (key) return null;
    key = part;
  }
  if (!key) return null;
  return { modifiers, key };
}

function normalizeKeyName(value: string): string {
  const lower = value.toLowerCase();
  const aliases: Record<string, string> = {
    esc: "escape",
    " ": "space",
    spacebar: "space",
    return: "enter",
    del: "delete",
    arrowup: "up",
    arrowdown: "down",
    arrowleft: "left",
    arrowright: "right",
    ",": ",",
  };
  return aliases[lower] ?? lower;
}

/** Exact modifier match: pressing extra modifiers must not trigger a shortcut. */
export function matchesShortcut(
  event: KeyboardLike,
  combination: string,
  platform: ShortcutPlatform = "other",
): boolean {
  if (!event || event.defaultPrevented) return false;
  if (event.isComposing) return false;
  const parsed = parseShortcut(combination, platform);
  if (!parsed) return false;
  if (normalizeKeyName(event.key ?? "") !== normalizeKeyName(parsed.key)) return false;
  if (parsed.modifiers.has("Ctrl") !== Boolean(event.ctrlKey)) return false;
  if (parsed.modifiers.has("Meta") !== Boolean(event.metaKey)) return false;
  if (parsed.modifiers.has("Alt") !== Boolean(event.altKey)) return false;
  if (parsed.modifiers.has("Shift") !== Boolean(event.shiftKey)) return false;
  return true;
}

function isEditableTarget(target: unknown): boolean {
  if (!target || typeof target !== "object") return false;
  const element = target as { tagName?: string; isContentEditable?: boolean; getAttribute?: (name: string) => string | null };
  const tag = (element.tagName ?? "").toLowerCase();
  if (tag === "input" || tag === "textarea" || tag === "select") return true;
  if (element.isContentEditable) return true;
  return element.getAttribute?.("role") === "textbox";
}

export function readCachedShortcuts(storage: Storage | null | undefined): ShortcutBindings {
  if (!storage) return {};
  try {
    const raw = storage.getItem(SHORTCUT_STORAGE_KEY);
    if (!raw) return {};
    const parsed = JSON.parse(raw) as unknown;
    if (!parsed || typeof parsed !== "object") return {};
    const result: ShortcutBindings = {};
    for (const [id, combination] of Object.entries(parsed as Record<string, unknown>)) {
      if (typeof combination === "string" && combination.trim()) result[id] = combination;
    }
    return result;
  } catch {
    return {};
  }
}

export function cacheShortcuts(bindings: ShortcutBindings, storage: Storage | null | undefined): void {
  if (!storage) return;
  try {
    storage.setItem(SHORTCUT_STORAGE_KEY, JSON.stringify(bindings));
  } catch {
    /* private mode: the server copy stays authoritative */
  }
}

function browserStorage(): Storage | null {
  try {
    return window.localStorage;
  } catch {
    return null;
  }
}

export function detectShortcutPlatform(nav: { platform?: string; userAgent?: string } | undefined = typeof navigator === "undefined" ? undefined : navigator): ShortcutPlatform {
  const value = `${nav?.platform ?? ""} ${nav?.userAgent ?? ""}`.toLowerCase();
  return value.includes("mac") || value.includes("iphone") || value.includes("ipad") ? "mac" : "other";
}

interface InstallOptions {
  handlers: ShortcutHandlers;
  root?: Window | HTMLElement;
  storage?: Storage | null;
  platform?: ShortcutPlatform;
}

/**
 * One global dispatcher so the shortcuts saved in Settings actually drive the
 * shell. The cache is re-read on every key press, which keeps a save in the
 * settings centre effective without a reload.
 */
export function installShortcuts(options: InstallOptions): () => void {
  const root = options.root ?? (typeof window === "undefined" ? undefined : window);
  if (!root || typeof root.addEventListener !== "function") return () => {};
  const storage = options.storage === undefined ? browserStorage() : options.storage;
  const platform = options.platform ?? detectShortcutPlatform();
  const handler = (rawEvent: Event) => {
    const event = rawEvent as unknown as KeyboardLike;
    if (event.defaultPrevented || event.isComposing) return;
    if (isEditableTarget(event.target)) return;
    const bindings = readCachedShortcuts(storage);
    for (const [id, combination] of Object.entries(bindings)) {
      const action = options.handlers[id as ShortcutActionId];
      if (!action) continue;
      if (!matchesShortcut(event, combination, platform)) continue;
      event.preventDefault?.();
      event.stopPropagation?.();
      action();
      return;
    }
  };
  root.addEventListener("keydown", handler);
  return () => root.removeEventListener?.("keydown", handler);
}
