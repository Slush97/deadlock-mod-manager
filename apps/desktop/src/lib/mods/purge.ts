import { invoke } from "@tauri-apps/api/core";
import { downloadManager } from "@/lib/download/manager";
import { createLogger } from "@/lib/logger";
import { usePersistedStore } from "@/lib/store";
import { type LocalMod, ModStatus } from "@/types/mods";

const logger = createLogger("purge");

const IN_FLIGHT_STATUSES = new Set<ModStatus>([
  ModStatus.Downloading,
  ModStatus.Paused,
  ModStatus.Extracting,
]);

export interface PurgeModReport {
  removedVpks: string[];
  missingVpks: string[];
  failedVpks: string[];
  manifestCleaned: boolean;
  fontCleanupFailed: boolean;
}

/**
 * A purge only reports partial success; it never throws for files that were
 * already gone. The store entry may go once the manifest is clean and no file
 * survived, whatever warnings came with it.
 */
export const isPurgeComplete = (report: PurgeModReport): boolean =>
  report.manifestCleaned && report.failedVpks.length === 0;

export const purgeMod = async (
  mod: LocalMod,
  profileFolder: string | null,
): Promise<PurgeModReport> => {
  const { setModStatus } = usePersistedStore.getState();

  // Marking the mod first is what drives the per-card spinner, and it also
  // parks the mod in a state the download listeners cannot transition out of,
  // so a cancelled download can no longer flip it back mid-purge.
  setModStatus(mod.remoteId, ModStatus.Removing);

  // A download still running would write its files back in after the purge, so
  // it has to stop first. Failing to cancel only means it already finished.
  if (IN_FLIGHT_STATUSES.has(mod.status)) {
    try {
      await downloadManager.cancelDownload(mod.remoteId);
    } catch (error) {
      logger
        .withMetadata({ modId: mod.remoteId, error })
        .warn("No in-flight download to cancel before purging");
    }
  }

  try {
    const report = await invoke<PurgeModReport>("purge_mod", {
      modId: mod.remoteId,
      vpks: mod.installedVpks ?? [],
      profileFolder,
    });

    setModStatus(
      mod.remoteId,
      isPurgeComplete(report) ? ModStatus.Removed : ModStatus.FailedToRemove,
    );
    return report;
  } catch (error) {
    setModStatus(mod.remoteId, ModStatus.FailedToRemove);
    throw error;
  }
};

/**
 * Close the pak-number hole a purge leaves behind and pull the resulting order
 * back into the store. Best-effort: the deletion itself already succeeded, and
 * the next compaction or startup recovery converges anyway.
 */
export const compactProfileModOrder = async (
  profileFolder: string | null,
): Promise<void> => {
  try {
    await invoke("compact_profile_mod_order", { profileFolder });
    const { activeProfileId, syncProfileEnabledMods } =
      usePersistedStore.getState();
    await syncProfileEnabledMods(activeProfileId);
  } catch (error) {
    logger
      .withMetadata({ profileFolder, error })
      .warn("Failed to compact mod load order after purging");
  }
};

/**
 * Purge a set of mods without one failure abandoning the rest: every purge is
 * settled, `onPurged` fires per mod that really went, and the mods that survived
 * come back so the caller can keep them in the library.
 */
export const purgeMods = async (
  mods: LocalMod[],
  profileFolder: string | null,
  onPurged: (mod: LocalMod) => void,
): Promise<LocalMod[]> => {
  const results = await Promise.allSettled(
    mods.map((mod) => purgeMod(mod, profileFolder)),
  );

  const retained: LocalMod[] = [];
  for (const [index, result] of results.entries()) {
    const mod = mods[index];
    if (!mod) {
      continue;
    }

    if (result.status === "fulfilled" && isPurgeComplete(result.value)) {
      onPurged(mod);
      continue;
    }

    logger
      .withMetadata({
        modId: mod.remoteId,
        report: result.status === "fulfilled" ? result.value : undefined,
        error: result.status === "rejected" ? result.reason : undefined,
      })
      .error("Failed to purge mod");
    retained.push(mod);
  }

  return retained;
};
