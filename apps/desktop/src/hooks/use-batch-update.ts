import type { ModDto } from "@deadlock-mods/shared";
import { toast } from "@deadlock-mods/ui/components/sonner";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { useCallback, useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import logger from "@/lib/logger";
import {
  applyInstalledSelection,
  deriveInstalledOriginalNames,
} from "@/lib/mods/installed-originals";
import { loadProfileVpkManifest } from "@/lib/mods/profile-vpk-manifest";
import { usePersistedStore } from "@/lib/store";
import { parseBatchUpdateResult } from "@/lib/validation/batch-update";
import type {
  BatchUpdateProgressEvent,
  ModDownloadItem,
  ModFileTree,
  ProfileImportMod,
  UpdateProgress,
  UpdatableMod,
} from "@/types/mods";
import { ModStatus } from "@/types/mods";

export const useBatchUpdate = () => {
  const [updateProgress, setUpdateProgress] = useState<UpdateProgress | null>(
    null,
  );
  const [updatableMods, setUpdatableMods] = useState<UpdatableMod[]>([]);
  const { t } = useTranslation();
  const {
    getActiveProfile,
    setInstalledVpks,
    setModStatus,
    refreshDownloadedAt,
    refreshModMetadata,
    setModDownloads,
    setActiveVariantArchive,
    setSelectedDownloads: setStoreSelectedDownloads,
    localMods,
    backupEnabled,
    maxBackupCount,
  } = usePersistedStore();

  useEffect(() => {
    const unlistenPromise = listen<BatchUpdateProgressEvent>(
      "batch-update-progress",
      (event) => {
        const progress = event.payload;
        setUpdateProgress({
          currentStep: progress.currentStep,
          currentMod: progress.currentModName || undefined,
          completedMods: progress.currentModIndex,
          totalMods: progress.totalMods,
          overallProgress: progress.overallProgress,
          isDownloading: progress.currentStep === "downloading",
          isInstalling: progress.currentStep === "installing",
        });
      },
    );

    return () => {
      unlistenPromise.then((unlisten) => unlisten());
    };
  }, []);

  const prepareUpdates = useCallback(
    async (updates: Array<{ mod: ModDto; downloads: ModDownloadItem[] }>) => {
      const manifest = await loadProfileVpkManifest(
        getActiveProfile()?.folderName ?? null,
      );

      const prepared = updates.map((update) => {
        const localMod = localMods.find(
          (m) => m.remoteId === update.mod.remoteId,
        );

        let selectedDownloads: ModDownloadItem[];
        if (update.downloads.length === 1) {
          selectedDownloads = update.downloads;
        } else {
          const savedNames = new Set(
            (localMod?.selectedDownloads ?? []).map((sd) => sd.name),
          );
          const installedArchiveNames = new Set(
            (localMod?.installedFileTree?.files ?? [])
              .filter((f) => f.is_selected)
              .map((f) => f.archive_name),
          );

          const matched = update.downloads.filter(
            (d) => savedNames.has(d.name) || installedArchiveNames.has(d.name),
          );
          selectedDownloads = matched.length > 0 ? matched : update.downloads;
        }

        let selectedFileTree = localMod?.installedFileTree;
        if (localMod && selectedFileTree) {
          selectedFileTree = applyInstalledSelection(
            selectedFileTree,
            deriveInstalledOriginalNames(
              localMod,
              manifest.mods[localMod.remoteId],
            ),
          );
        }

        return {
          mod: update.mod,
          downloads: update.downloads,
          selectedDownloads,
          selectedFileTree,
        };
      });

      setUpdatableMods(prepared);
      return prepared;
    },
    [localMods, getActiveProfile],
  );

  const setSelectedDownloads = (
    remoteId: string,
    downloads: ModDownloadItem[],
  ) => {
    setUpdatableMods((mods) =>
      mods.map((m) =>
        m.mod.remoteId === remoteId
          ? { ...m, selectedDownloads: downloads }
          : m,
      ),
    );
  };

  const setSelectedFileTree = (remoteId: string, fileTree: ModFileTree) => {
    setUpdatableMods((mods) =>
      mods.map((m) =>
        m.mod.remoteId === remoteId ? { ...m, selectedFileTree: fileTree } : m,
      ),
    );
  };

  const executeBatchUpdate = async (): Promise<void> => {
    const activeProfile = getActiveProfile();
    const profileFolder = activeProfile?.folderName ?? "";

    logger
      .withMetadata({
        modsCount: updatableMods.length,
        profileFolder,
      })
      .info("Starting batch mod update");

    setUpdateProgress({
      currentStep: t("myMods.batchUpdate.updating"),
      completedMods: 0,
      totalMods: updatableMods.length,
      overallProgress: 0,
      isDownloading: false,
      isInstalling: false,
    });

    const batchUpdateMods: ProfileImportMod[] = updatableMods.map((um) => {
      const localMod = localMods.find((m) => m.remoteId === um.mod.remoteId);
      return {
        modId: um.mod.remoteId,
        modName: um.mod.name,
        downloadFiles: um.selectedDownloads.map((d) => ({
          url: d.url,
          name: d.name,
          size: d.size,
        })),
        fileTree: um.selectedFileTree,
        installedVpks: localMod?.installedVpks ?? [],
        isMap: um.mod.isMap,
      };
    });

    try {
      const rawResult = await invoke("batch_update_mods", {
        mods: batchUpdateMods,
        profileFolder,
        skipBackup: !backupEnabled,
        maxBackups: maxBackupCount,
      });

      const result = parseBatchUpdateResult(rawResult);

      if (result.malformedInstalledMods > 0) {
        logger
          .withMetadata({ malformed: result.malformedInstalledMods })
          .error("Discarded unreadable batch update entries");
      }

      for (const installedModInfo of result.installedMods) {
        const updatableMod = updatableMods.find(
          (m) => m.mod.remoteId === installedModInfo.modId,
        );

        if (updatableMod) {
          refreshModMetadata(installedModInfo.modId, updatableMod.mod);
          setModDownloads(installedModInfo.modId, updatableMod.downloads);
          setInstalledVpks(
            installedModInfo.modId,
            installedModInfo.installedVpks,
            installedModInfo.fileTree,
          );
          setStoreSelectedDownloads(
            installedModInfo.modId,
            updatableMod.selectedDownloads,
          );
          // Nothing else sets this on the batch path: the listener that
          // normally does is gated on pendingDownloads, which batch updates
          // never populate.
          setActiveVariantArchive(
            installedModInfo.modId,
            updatableMod.selectedDownloads.map((d) => d.name).join(","),
          );
          setModStatus(installedModInfo.modId, ModStatus.Installed);
          refreshDownloadedAt(installedModInfo.modId);
        }
      }

      setUpdateProgress(null);

      if (result.failed.length > 0) {
        logger
          .withMetadata({
            failed: result.failed.length,
            succeeded: result.succeeded.length,
          })
          .warn("Some mods failed to update");
        // Failed mods were parked at Extracting by the download events and the
        // writeback above only restores successes; re-derive their status from
        // manifest + disk so they neither spin forever nor drop out of update
        // checks.
        const { activeProfileId, syncProfileEnabledMods } =
          usePersistedStore.getState();
        await syncProfileEnabledMods(activeProfileId);
        toast.warning(
          t("myMods.batchUpdate.partialSuccess", {
            succeeded: result.succeeded.length,
            failed: result.failed.length,
          }),
        );
      } else {
        toast.success(t("myMods.batchUpdate.complete"));
      }
    } catch (error) {
      logger.withError(error).error("Batch mod update failed");
      setUpdateProgress(null);
      throw error;
    }
  };

  return {
    updatableMods,
    setSelectedDownloads,
    setSelectedFileTree,
    prepareUpdates,
    executeBatchUpdate,
    updateProgress,
  };
};
