import test from "node:test";
import assert from "node:assert/strict";

import {
  SHORTCUT_STORAGE_KEY,
  cacheShortcuts,
  detectShortcutPlatform,
  installShortcuts,
  matchesShortcut,
  parseShortcut,
  readCachedShortcuts,
} from "../src/settings/shortcuts/runtime.ts";
import { syncShortcutCache } from "../src/settings/shortcuts/bootstrap.ts";

function memoryStorage(seed = {}) {
  const map = new Map(Object.entries(seed));
  return {
    getItem: (key) => (map.has(key) ? map.get(key) : null),
    setItem: (key, value) => map.set(key, String(value)),
    dump: () => Object.fromEntries(map),
  };
}

test("test_parse_shortcut_supports_mod_and_named_keys", () => {
  assert.deepEqual(parseShortcut("Mod+K", "other"), { modifiers: new Set(["Ctrl"]), key: "K" });
  assert.deepEqual(parseShortcut("Mod+K", "mac"), { modifiers: new Set(["Meta"]), key: "K" });
  const settings = parseShortcut("Ctrl+Shift+,", "other");
  assert.deepEqual(settings?.modifiers, new Set(["Ctrl", "Shift"]));
  assert.equal(settings?.key, ",");
  assert.equal(parseShortcut("Escape", "other"), null);
  assert.equal(parseShortcut("Ctrl+A+B", "other"), null);
});

test("test_matches_shortcut_is_exact_on_modifiers", () => {
  const other = { platform: "linux x86_64" };
  const mac = { platform: "MacIntel" };
  assert.equal(matchesShortcut({ key: "k", ctrlKey: true }, "Mod+K", "other"), true);
  assert.equal(matchesShortcut({ key: "K", ctrlKey: true, shiftKey: true }, "Mod+K", "other"), false);
  assert.equal(matchesShortcut({ key: "k", metaKey: true }, "Mod+K", "other"), false);
  assert.equal(matchesShortcut({ key: "k", metaKey: true }, "Mod+K", "mac"), true);
  assert.equal(matchesShortcut({ key: ",", ctrlKey: true, shiftKey: true }, "Ctrl+Shift+,", "other"), true);
  assert.equal(matchesShortcut({ key: "k", ctrlKey: true, isComposing: true }, "Mod+K", "other"), false);
  assert.equal(matchesShortcut({ key: "k", ctrlKey: true, defaultPrevented: true }, "Mod+K", "other"), false);
  assert.equal(detectShortcutPlatform(other), "other");
  assert.equal(detectShortcutPlatform(mac), "mac");
});

test("test_shortcut_cache_round_trip", () => {
  const storage = memoryStorage();
  cacheShortcuts({ "settings.open": "Ctrl+,", "command.palette": "Ctrl+K" }, storage);
  assert.deepEqual(storage.dump()[SHORTCUT_STORAGE_KEY] !== undefined, true);
  assert.deepEqual(readCachedShortcuts(storage), { "settings.open": "Ctrl+,", "command.palette": "Ctrl+K" });
  const broken = memoryStorage({ [SHORTCUT_STORAGE_KEY]: "{not json" });
  assert.deepEqual(readCachedShortcuts(broken), {});
  assert.deepEqual(readCachedShortcuts({ getItem: () => { throw new Error("denied"); } }), {});
  assert.deepEqual(readCachedShortcuts(null), {});
});

test("test_install_shortcuts_dispatches_and_ignores_text_fields", () => {
  const storage = memoryStorage({ [SHORTCUT_STORAGE_KEY]: JSON.stringify({ "settings.open": "Ctrl+," }) });
  const listeners = new Map();
  const root = {
    addEventListener: (type, handler) => listeners.set(type, handler),
    removeEventListener: (type) => listeners.delete(type),
  };
  const calls = [];
  const dispose = installShortcuts({
    handlers: { "settings.open": () => calls.push("settings") },
    root,
    storage,
    platform: "other",
  });
  const prevent = [];
  listeners.get("keydown")({ key: ",", ctrlKey: true, preventDefault: () => prevent.push(1), stopPropagation: () => {} });
  listeners.get("keydown")({ key: ",", ctrlKey: true, target: { tagName: "INPUT" } });
  listeners.get("keydown")({ key: ",", ctrlKey: false });
  assert.deepEqual(calls, ["settings"]);
  assert.equal(prevent.length, 1);
  dispose();
  assert.equal(listeners.has("keydown"), false);
});

test("test_sync_shortcut_cache_merges_registry_defaults", async () => {
  const storage = memoryStorage();
  const registry = {
    results: [
      { id: "settings.open", default_combination: "Mod+,", scope: "global", description: "Settings" },
      { id: "command.palette", default_combination: "Mod+K", scope: "global", description: "Palette" },
    ],
  };
  const merged = await syncShortcutCache(storage, async () => registry);
  assert.deepEqual(merged, { "settings.open": "Mod+,", "command.palette": "Mod+K" });
  assert.deepEqual(readCachedShortcuts(storage), merged);
  const failures = await syncShortcutCache(storage, async () => { throw new Error("offline"); });
  assert.deepEqual(failures, merged);
});
