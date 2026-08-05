import type { LocalMod } from "@/types/mods";

/**
 * Fold a fresh ordered list into the one an open reorder dialog is showing.
 *
 * The dialog owns the order while the user drags, so the mods it already lists
 * keep the positions they have; the store only decides who is on the list and
 * what each entry looks like. Mods that vanished drop out, mods that appeared
 * land where the store puts them relative to what survived.
 */
export const reconcileOrderedMods = (
  current: LocalMod[],
  next: LocalMod[],
): LocalMod[] => {
  const nextByRemoteId = new Map(next.map((mod) => [mod.remoteId, mod]));

  const reconciled: LocalMod[] = [];
  const kept = new Set<string>();
  for (const mod of current) {
    const fresh = nextByRemoteId.get(mod.remoteId);
    if (fresh && !kept.has(mod.remoteId)) {
      reconciled.push(fresh);
      kept.add(mod.remoteId);
    }
  }

  next.forEach((mod, index) => {
    if (kept.has(mod.remoteId)) {
      return;
    }
    reconciled.splice(Math.min(index, reconciled.length), 0, mod);
  });

  return reconciled;
};
