import { invoke } from "@tauri-apps/api/core";
import { createLogger } from "@/lib/logger";
import type { LocalMod } from "@/types/mods";

const logger = createLogger("purge");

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
): Promise<PurgeModReport> =>
  await invoke<PurgeModReport>("purge_mod", {
    modId: mod.remoteId,
    vpks: mod.installedVpks ?? [],
    profileFolder,
  });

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
