import { createLogger } from "@/lib/logger";
import type { LocalMod, ModFileTree } from "@/types/mods";
import type { VpkManifestEntry } from "@/types/profiles";

const logger = createLogger("installed-originals");

/**
 * The original VPK file names a mod currently has installed. Both the update
 * flow and the re-enable flow need these to pick files out of an archive;
 * matching enabled `pakNN_dir.vpk` names against archive contents — what both
 * used to do — never matches anything, so nothing ever stayed selected.
 */
export const deriveInstalledOriginalNames = (
  mod: LocalMod,
  manifestEntry?: VpkManifestEntry,
): string[] => {
  const manifestOriginals = manifestEntry?.originalVpkNames ?? [];
  if (manifestOriginals.length > 0) {
    return manifestOriginals;
  }

  const files = mod.installedFileTree?.files ?? [];
  const selected = files.filter((file) => file.is_selected);
  if (selected.length > 0) {
    return selected.map((file) => file.name);
  }

  if (files.length > 1) {
    logger
      .withMetadata({ remoteId: mod.remoteId, totalFiles: files.length })
      .warn("No recorded VPK selection for mod, falling back to every file");
  }

  return files.map((file) => file.name);
};

/**
 * A file tree with the recorded selection re-applied. Names that match nothing
 * describe a layout the mod no longer ships, so everything is selected rather
 * than installing nothing at all.
 */
export const applyInstalledSelection = (
  fileTree: ModFileTree,
  originalNames: string[],
): ModFileTree => {
  const selected = new Set(originalNames);
  const matchesTree = fileTree.files.some((file) => selected.has(file.name));

  if (!matchesTree) {
    logger
      .withMetadata({ originalNames })
      .warn(
        "Recorded VPK selection matches no file in the tree, selecting all",
      );
  }

  return {
    ...fileTree,
    files: fileTree.files.map((file) => ({
      ...file,
      is_selected: matchesTree ? selected.has(file.name) : true,
    })),
  };
};
