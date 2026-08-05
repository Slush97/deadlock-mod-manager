import { toast } from "@deadlock-mods/ui/components/sonner";
import { invoke } from "@tauri-apps/api/core";
import { useTranslation } from "react-i18next";
import { useConfirm } from "@/components/providers/alert-dialog";
import logger from "@/lib/logger";
import {
  compactProfileModOrder,
  isPurgeComplete,
  purgeMod,
} from "@/lib/mods/purge";
import { usePersistedStore } from "@/lib/store";
import { type LocalMod, ModStatus } from "@/types/mods";
import { isTauriError } from "@/types/tauri";
import { useVpkScan } from "./use-vpk-scan";

const useUninstall = () => {
  const { t } = useTranslation();
  const confirm = useConfirm();
  const removeMod = usePersistedStore((state) => state.removeMod);
  const setModStatus = usePersistedStore((state) => state.setModStatus);
  const setModEnabledInCurrentProfile = usePersistedStore(
    (state) => state.setModEnabledInCurrentProfile,
  );
  const getActiveProfile = usePersistedStore((state) => state.getActiveProfile);
  const { refetch: refetchVpkScan } = useVpkScan();

  const uninstall = async (mod: LocalMod, remove: boolean) => {
    try {
      if (remove) {
        const shouldUninstall = !!(await confirm({
          title: t("mods.deleteConfirmTitle"),
          body: t("mods.deleteConfirmBody"),
          tone: "destructive",
          actionButton: t("mods.deleteConfirmAction"),
          cancelButton: t("mods.deleteConfirmCancel"),
        }));
        if (!shouldUninstall) {
          return;
        }
      }

      const activeProfile = getActiveProfile();
      const profileFolder = activeProfile?.folderName ?? null;

      if (!remove) {
        if (mod.status === ModStatus.Installed) {
          logger
            .withMetadata({
              modId: mod.remoteId,
              vpks: mod.installedVpks,
              profileFolder,
            })
            .info("Uninstalling mod");
          await invoke("uninstall_mod", {
            modId: mod.remoteId,
            vpks: mod.installedVpks ?? [],
            profileFolder,
          });
          setModStatus(mod.remoteId, ModStatus.Downloaded);
          setModEnabledInCurrentProfile(mod.remoteId, false);
        }

        toast.success(t("mods.disableSuccess"));
        return;
      }

      logger
        .withMetadata({
          modId: mod.remoteId,
          vpks: mod.installedVpks,
          status: mod.status,
          profileFolder,
        })
        .info("Purging mod");
      const report = await purgeMod(mod, profileFolder);

      if (!isPurgeComplete(report)) {
        logger
          .withMetadata({ modId: mod.remoteId, report })
          .warn("Purge left files behind");
        toast.error(t("mods.deleteError"), {
          description: t("mods.deleteErrorVpkInUse"),
        });
        return;
      }

      removeMod(mod.remoteId);
      await compactProfileModOrder(profileFolder);
      refetchVpkScan();

      if (report.fontCleanupFailed) {
        toast.warning(t("mods.deleteSuccess"), {
          description: t("mods.deleteWarningFontCleanup"),
        });
        return;
      }

      toast.success(t("mods.deleteSuccess"));
    } catch (error) {
      // Tauri rejects with a plain {kind, message} object, which `errorOnly`
      // renders as an empty line.
      logger
        .withMetadata({ modId: mod.remoteId, remove, error })
        .error("Failed to uninstall mod");

      if (isTauriError(error) && error.kind === "vpkInUse") {
        toast.error(remove ? t("mods.deleteError") : t("mods.disableError"), {
          description: t("mods.deleteErrorVpkInUse"),
        });
        return;
      }

      toast.error(remove ? t("mods.deleteError") : t("mods.disableError"));
    }
  };

  return { uninstall };
};

export default useUninstall;
