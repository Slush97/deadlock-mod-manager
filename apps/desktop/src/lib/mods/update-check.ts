import { type LocalMod, ModStatus } from "@/types/mods";

// Mods added from disk get a `local-` remoteId (use-mod-processor) and have no
// upstream to compare against. An unknown downloadedAt falls back to the epoch
// rather than to a remote timestamp: that offers one update, after which the
// update flow stamps downloadedAt and the mod stops asking.
export const buildUpdateCheckPayload = (
  localMods: LocalMod[],
): Array<{ remoteId: string; installedAt: string }> =>
  localMods
    .filter(
      (mod) =>
        mod.status === ModStatus.Installed &&
        mod.remoteId &&
        !mod.remoteId.startsWith("local-"),
    )
    .map((mod) => ({
      remoteId: mod.remoteId,
      installedAt: new Date(mod.downloadedAt ?? 0).toISOString(),
    }));
