import {
  APPEARANCE_STORAGE_KEY,
  applyAppearance,
  normalizeAppearance,
  readCachedAppearance,
  type AppearanceSettings,
  type AppearanceStorage,
} from "./logic";

type Root = {
  dataset: Record<string, string | undefined>;
  style: { setProperty(name: string, value: string): void };
  classList?: { toggle(token: string, force?: boolean): boolean };
};

function storage(): Storage | null {
  try {
    return window.localStorage;
  } catch {
    return null;
  }
}

/**
 * Cache-first theme application. The server copy is the source of truth, but it
 * needs a request, so the shell paints from the last known value immediately and
 * the Appearance page reconciles with the server afterwards.
 */
export function applyStoredAppearance(root: Root = document.documentElement): AppearanceSettings {
  const settings = readCachedAppearance(storage() as AppearanceStorage);
  const prefersDark = typeof window !== "undefined" && typeof window.matchMedia === "function"
    ? window.matchMedia("(prefers-color-scheme: dark)").matches
    : false;
  applyAppearance(settings, root, prefersDark);
  return settings;
}

export function cacheAppearance(settings: AppearanceSettings): void {
  const target = storage();
  if (!target) return;
  try {
    target.setItem(APPEARANCE_STORAGE_KEY, JSON.stringify(normalizeAppearance(settings)));
  } catch {
    /* quota or private mode: the server copy remains authoritative */
  }
}

/**
 * Applied once at boot: a refresh on any route keeps the chosen palette, and a
 * "system" preference follows the OS without a reload.
 */
export function installAppearance(root: Root = document.documentElement): () => void {
  const apply = () => {
    applyStoredAppearance(root);
  };
  apply();
  if (typeof window !== "undefined" && typeof window.matchMedia === "function") {
    const media = window.matchMedia("(prefers-color-scheme: dark)");
    media.addEventListener?.("change", apply);
    return () => media.removeEventListener?.("change", apply);
  }
  return () => undefined;
}
