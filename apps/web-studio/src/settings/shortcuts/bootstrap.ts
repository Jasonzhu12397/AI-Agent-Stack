import { buildBindings, type ShortcutBindings, type ShortcutRegistryEntry } from "./logic.ts";
import { cacheShortcuts, readCachedShortcuts } from "./runtime.ts";

/**
 * The dispatcher reads the cache on every key press, so it needs the registry
 * defaults before the user has ever opened Settings. Merge the server registry
 * over whatever the user saved last and write the result back.
 */
export async function syncShortcutCache(
  storage: Storage | null | undefined,
  loadRegistry: () => Promise<{ results: ShortcutRegistryEntry[] }>,
): Promise<ShortcutBindings> {
  const cached = readCachedShortcuts(storage);
  try {
    const registry = await loadRegistry();
    if (!registry?.results?.length) return cached;
    const merged = buildBindings(registry.results, cached);
    cacheShortcuts(merged, storage);
    return merged;
  } catch {
    return cached;
  }
}
