import { invoke } from "@tauri-apps/api/core";
import { createLogger } from "@/lib/logger";
import type { VpkManifest } from "@/types/profiles";

const logger = createLogger("profile-vpk-manifest");

const EMPTY_MANIFEST: VpkManifest = { version: 0, mods: {} };

export const loadProfileVpkManifest = async (
  profileFolder: string | null,
): Promise<VpkManifest> => {
  try {
    return await invoke<VpkManifest>("get_profile_vpk_manifest", {
      profileFolder,
    });
  } catch (error) {
    logger
      .withMetadata({ profileFolder })
      .withError(error)
      .warn("Failed to load profile VPK manifest");
    return EMPTY_MANIFEST;
  }
};
