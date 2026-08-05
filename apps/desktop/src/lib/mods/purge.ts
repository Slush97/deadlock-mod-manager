import { invoke } from "@tauri-apps/api/core";
import type { LocalMod } from "@/types/mods";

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
