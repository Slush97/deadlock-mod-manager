import type { ModDto } from "@deadlock-mods/shared";
import type { StateCreator } from "zustand";
import { SortType } from "@/lib/constants";
import logger from "@/lib/logger";
import { isInstalledModWithVpks } from "@/lib/mods/installed-helpers";
import { ModStatusStateMachine } from "@/lib/state-machines/mod-status";
import {
  type AnalyzeAddonsResult,
  type LocalMod,
  type ModDownloadItem,
  type ModFileTree,
  ModStatus,
  type Progress,
} from "@/types/mods";
import type { State } from "..";
import {
  applyToModsAndActiveProfile,
  applyToModsAndAllProfiles,
  checkActiveProfileMirror,
} from "../utils/mod-slice";

export type ModProgress = {
  percentage: number;
  speed?: number;
};

export type HeroDetectionProgress = {
  status: "idle" | "scanning";
  current: number;
  total: number;
  currentModName: string | null;
};

export type ModsState = {
  localMods: LocalMod[];
  modProgress: Record<string, ModProgress>;
  defaultSort: SortType;
  // Analysis dialog state
  analysisResult: AnalyzeAddonsResult | null;
  analysisDialogOpen: boolean;
  // Hero detection state (ephemeral)
  heroDetection: HeroDetectionProgress;

  setDefaultSort: (sortType: SortType) => void;
  addLocalMod: (mod: ModDto, additional?: Partial<LocalMod>) => void;
  addIdentifiedLocalMod: (
    mod: ModDto,
    filePath: string,
    markAsInstalled?: boolean,
  ) => void;
  removeMod: (remoteId: string) => void;
  setModStatus: (remoteId: string, status: ModStatus) => void;
  refreshDownloadedAt: (remoteId: string) => void;
  setModProgress: (remoteId: string, progress: Progress) => void;
  clearMods: () => void;
  setInstalledVpks: (
    remoteId: string,
    vpks: string[],
    fileTree?: ModFileTree,
  ) => void;
  setInstalledFileTree: (remoteId: string, fileTree: ModFileTree) => void;
  setSelectedDownloads: (
    remoteId: string,
    downloads: ModDownloadItem[],
  ) => void;
  setModDownloads: (remoteId: string, downloads: ModDownloadItem[]) => void;
  refreshModMetadata: (remoteId: string, mod: ModDto) => void;
  setActiveVariantArchive: (remoteId: string, archiveName: string) => void;
  getModProgress: (remoteId: string) => ModProgress | undefined;
  setAnalysisResult: (result: AnalyzeAddonsResult | null) => void;
  setAnalysisDialogOpen: (open: boolean) => void;
  clearAnalysisDialog: () => void;
  setModOrder: (remoteId: string, order: number) => void;
  reorderMods: (orderedRemoteIds: string[]) => void;
  updateModVpksAfterReorder: (vpkMappings: Array<[string, string[]]>) => void;
  getOrderedMods: () => LocalMod[];
  getNextInstallOrder: () => number;
  migrateLegacyMods: () => void;
  setDetectedHero: (
    remoteId: string,
    hero: string | null,
    usesCriticalPaths?: boolean,
  ) => void;
  setHeroOverride: (
    remoteId: string,
    heroOverride: string | null | undefined,
  ) => void;
  clearAllDetectedHeroes: () => void;
  setHeroDetection: (progress: Partial<HeroDetectionProgress>) => void;
};

export const modsDeepMergeKeys =
  [] as const satisfies readonly (keyof ModsState)[];

const fileStamp = (value: Date | null) =>
  value === null ? null : new Date(value).getTime();

// Load order for the mods that have one, download recency for the rest. A mod
// only carries `installOrder` while it is installed (D-1), so the fallback is
// what every non-installed mod sorts by.
const byLoadOrder = (left: LocalMod, right: LocalMod) => {
  const leftOrder = left.installOrder ?? Number.POSITIVE_INFINITY;
  const rightOrder = right.installOrder ?? Number.POSITIVE_INFINITY;
  if (leftOrder !== rightOrder) {
    return leftOrder - rightOrder;
  }
  const leftDate = left.downloadedAt
    ? new Date(left.downloadedAt).getTime()
    : 0;
  const rightDate = right.downloadedAt
    ? new Date(right.downloadedAt).getTime()
    : 0;
  return leftDate - rightDate;
};

const withMirrorInvariant = (slice: ModsState, get: () => State): ModsState => {
  const wrapped: Record<string, unknown> = { ...slice };

  for (const [name, value] of Object.entries(wrapped)) {
    if (typeof value !== "function") {
      continue;
    }
    const action = value as (...args: never[]) => unknown;
    wrapped[name] = (...args: never[]) => {
      const result = action(...args);
      checkActiveProfileMirror(get(), name);
      return result;
    };
  }

  return wrapped as ModsState;
};

const createBaseModsSlice: StateCreator<State, [], [], ModsState> = (
  set,
  get,
) => ({
  localMods: [],
  modProgress: {},
  analysisResult: null,
  analysisDialogOpen: false,
  heroDetection: { status: "idle", current: 0, total: 0, currentModName: null },

  defaultSort: SortType.LAST_UPDATED,
  setDefaultSort: (sortType: SortType) => set({ defaultSort: sortType }),
  addLocalMod: (mod, additional) =>
    set((state) => {
      if (state.localMods.some((m) => m.remoteId === mod.remoteId)) {
        return state;
      }

      const effectiveStatus = additional?.status ?? ModStatus.Downloading;
      const newMod = {
        ...mod,
        status: ModStatus.Downloading,
        ...additional,
        downloadedAt:
          additional?.downloadedAt ??
          (effectiveStatus !== ModStatus.Downloading ? new Date() : undefined),
        selectedDownloads: additional?.selectedDownloads,
      };

      const { activeProfileId, profiles } = state;
      const currentProfile = profiles[activeProfileId];

      if (currentProfile) {
        const updatedProfile = {
          ...currentProfile,
          mods: [...currentProfile.mods, newMod],
        };

        return {
          localMods: [...state.localMods, newMod],
          profiles: {
            ...state.profiles,
            [activeProfileId]: updatedProfile,
          },
        };
      }

      return {
        localMods: [...state.localMods, newMod],
      };
    }),

  addIdentifiedLocalMod: (mod, filePath, markAsInstalled = true) =>
    set((state) => {
      logger
        .withMetadata({
          modId: mod.id,
          remoteId: mod.remoteId,
          name: mod.name,
          filePath,
          markAsInstalled,
          existingModCount: state.localMods.length,
        })
        .info("Adding identified local mod");

      if (state.localMods.some((m) => m.remoteId === mod.remoteId)) {
        logger
          .withMetadata({ remoteId: mod.remoteId })
          .info("Mod already exists in store, skipping");
        return state;
      }

      const maxOrder =
        state.localMods.length > 0
          ? Math.max(...state.localMods.map((m) => m.installOrder ?? -1))
          : -1;

      const fileName = filePath.split(/[\\/]/).pop() || filePath;
      const newMod = {
        ...mod,
        status: markAsInstalled ? ModStatus.Installed : ModStatus.Downloaded,
        downloadedAt: new Date(),
        installedVpks: markAsInstalled ? [fileName] : [],
        installOrder: markAsInstalled ? maxOrder + 1 : undefined,
        installedFileTree:
          markAsInstalled && filePath
            ? {
                files: [
                  {
                    name: fileName,
                    path: fileName,
                    size: 0,
                    is_selected: true,
                    archive_name: "",
                  },
                ],
                total_files: 1,
                has_multiple_files: false,
              }
            : undefined,
      };

      logger
        .withMetadata({
          modId: newMod.id,
          remoteId: newMod.remoteId,
          name: newMod.name,
        })
        .info("Adding new mod to store and enabling in current profile");

      const { activeProfileId, profiles } = state;
      const currentProfile = profiles[activeProfileId];

      if (currentProfile) {
        const profileEntry = {
          remoteId: mod.remoteId,
          enabled: true,
          lastModified: new Date(),
        };

        const updatedProfile = {
          ...currentProfile,
          enabledMods: {
            ...currentProfile.enabledMods,
            [mod.remoteId]: profileEntry,
          },
          mods: [...currentProfile.mods, newMod],
        };

        return {
          localMods: [...state.localMods, newMod],
          profiles: {
            ...state.profiles,
            [activeProfileId]: updatedProfile,
          },
        };
      }

      return {
        localMods: [...state.localMods, newMod],
      };
    }),

  setModStatus: (remoteId, status) => {
    const mod = get().localMods.find((m) => m.remoteId === remoteId);
    if (!mod) {
      logger.withMetadata({ remoteId }).error("Mod not found");
      return;
    }
    const validateStatus = ModStatusStateMachine.validateTransition(
      mod.status,
      status,
    );

    if (validateStatus.isErr()) {
      logger
        .withMetadata({ remoteId, status })
        .withError(validateStatus.error)
        .error("Invalid status transition");
      return;
    }

    const now = new Date();
    // `downloadedAt` is the update-check baseline, so it may only move when new
    // files land. Uninstall, disable-all and the launch-time map disable all
    // walk Installed -> Downloaded without touching the archive, which is why
    // that direction must not stamp; flows that really do replace the files
    // call refreshDownloadedAt.
    const updateMods = (mods: LocalMod[]) =>
      mods.map((candidate) => {
        if (candidate.remoteId !== remoteId) return candidate;
        return {
          ...candidate,
          status,
          downloadedAt:
            (status === ModStatus.Downloaded &&
              candidate.status !== ModStatus.Installed) ||
            (status === ModStatus.Installed && !candidate.downloadedAt)
              ? now
              : candidate.downloadedAt,
        };
      });

    set((state) => applyToModsAndActiveProfile(state, updateMods));
  },

  refreshDownloadedAt: (remoteId) =>
    set((state) => {
      const now = new Date();
      const updateMods = (mods: LocalMod[]) =>
        mods.map((mod) =>
          mod.remoteId === remoteId ? { ...mod, downloadedAt: now } : mod,
        );

      return applyToModsAndActiveProfile(state, updateMods);
    }),

  // The mod's archive directory is global on disk, so deleting it is global
  // too: leaving the entry in other profiles only produces mods that claim to
  // be installed with no files behind them. Per-profile presence is expressed
  // by enable/disable, not by ghost entries.
  removeMod: (remoteId) =>
    set((state) => {
      const modProgress = { ...state.modProgress };
      delete modProgress[remoteId];

      const perItemNSFWOverrides = { ...state.perItemNSFWOverrides };
      delete perItemNSFWOverrides[remoteId];

      return {
        localMods: state.localMods.filter((mod) => mod.remoteId !== remoteId),
        modProgress,
        perItemNSFWOverrides,
        favorites: state.favorites.filter((id) => id !== remoteId),
        profiles: Object.fromEntries(
          Object.entries(state.profiles).map(([profileId, profile]) => {
            const { [remoteId]: _removed, ...enabledMods } =
              profile.enabledMods;
            return [
              profileId,
              {
                ...profile,
                enabledMods,
                mods: profile.mods.filter((mod) => mod.remoteId !== remoteId),
              },
            ];
          }),
        ),
      };
    }),

  clearMods: () =>
    set((state) => ({
      localMods: [],
      modProgress: {},
      favorites: [],
      profiles: Object.fromEntries(
        Object.entries(state.profiles).map(([profileId, profile]) => [
          profileId,
          { ...profile, enabledMods: {}, mods: [] },
        ]),
      ),
    })),

  setModProgress: (remoteId, progress) =>
    set((state) => ({
      modProgress: {
        ...state.modProgress,
        [remoteId]: {
          percentage:
            ((progress?.progressTotal ?? 0) / (progress?.total ?? 1)) * 100,
          speed: progress?.transferSpeed,
        },
      },
    })),

  getModProgress: (remoteId) => get().modProgress[remoteId],

  setInstalledVpks: (
    remoteId: string,
    vpks: string[],
    fileTree?: ModFileTree,
  ) =>
    set((state) => {
      const updateMods = (mods: LocalMod[]) =>
        mods.map((mod) =>
          mod.remoteId === remoteId
            ? {
                ...mod,
                installedVpks: vpks,
                installedFileTree: fileTree ?? mod.installedFileTree,
              }
            : mod,
        );

      return applyToModsAndActiveProfile(state, updateMods);
    }),

  setInstalledFileTree: (remoteId: string, fileTree: ModFileTree) =>
    set((state) => {
      const updateMods = (mods: LocalMod[]) =>
        mods.map((mod) =>
          mod.remoteId === remoteId
            ? { ...mod, installedFileTree: fileTree }
            : mod,
        );

      return applyToModsAndActiveProfile(state, updateMods);
    }),

  setSelectedDownloads: (remoteId: string, downloads: ModDownloadItem[]) =>
    set((state) => {
      const updateMods = (mods: LocalMod[]) =>
        mods.map((mod) =>
          mod.remoteId === remoteId
            ? { ...mod, selectedDownloads: downloads }
            : mod,
        );

      return applyToModsAndActiveProfile(state, updateMods);
    }),

  setModDownloads: (remoteId: string, downloads: ModDownloadItem[]) =>
    set((state) => {
      const updateMods = (mods: LocalMod[]) =>
        mods.map((mod) =>
          mod.remoteId === remoteId ? { ...mod, downloads } : mod,
        );

      return applyToModsAndActiveProfile(state, updateMods);
    }),

  refreshModMetadata: (remoteId: string, mod: ModDto) =>
    set((state) => {
      const updateMods = (mods: LocalMod[]) =>
        mods.map((candidate) => {
          if (candidate.remoteId !== remoteId) {
            return candidate;
          }

          // Spreading the whole DTO keeps every remote field current without a
          // hand-maintained list that would silently drift; LocalMod's own
          // fields survive because ModDto has no keys for them.
          const next: LocalMod = { ...candidate, ...mod };

          // New files mean the cached hero describes the old ones, and
          // `undefined` is the sentinel useHeroDetection rescans on.
          if (
            fileStamp(candidate.filesUpdatedAt) !==
            fileStamp(mod.filesUpdatedAt)
          ) {
            next.detectedHero = undefined;
            next.usesCriticalPaths = undefined;
          }

          return next;
        });

      return applyToModsAndAllProfiles(state, updateMods);
    }),

  setActiveVariantArchive: (remoteId: string, archiveName: string) =>
    set((state) => {
      const updateMods = (mods: LocalMod[]) =>
        mods.map((mod) =>
          mod.remoteId === remoteId
            ? { ...mod, activeVariantArchive: archiveName }
            : mod,
        );

      return applyToModsAndActiveProfile(state, updateMods);
    }),

  setAnalysisResult: (result) => set({ analysisResult: result }),
  setAnalysisDialogOpen: (open) => set({ analysisDialogOpen: open }),
  clearAnalysisDialog: () =>
    set({ analysisResult: null, analysisDialogOpen: false }),

  setModOrder: (remoteId: string, order: number) =>
    set((state) => {
      const updateMods = (mods: LocalMod[]) =>
        mods.map((mod) =>
          mod.remoteId === remoteId ? { ...mod, installOrder: order } : mod,
        );

      return applyToModsAndActiveProfile(state, updateMods);
    }),

  // The result is always a dense 0..n-1 over the installed mods and nothing
  // else: an order on a mod with no files on disk indexes a pak number that
  // belongs to somebody else. Installed mods the caller left out follow the
  // ones it named, which is where the backend puts them too.
  reorderMods: (orderedRemoteIds: string[]) =>
    set((state) => {
      const installed = state.localMods.filter(isInstalledModWithVpks);
      const named = orderedRemoteIds.filter((remoteId) =>
        installed.some((mod) => mod.remoteId === remoteId),
      );
      const unnamed = installed
        .filter((mod) => !named.includes(mod.remoteId))
        .sort(byLoadOrder)
        .map((mod) => mod.remoteId);

      const orderByRemoteId = new Map(
        [...named, ...unnamed].map((remoteId, index) => [remoteId, index]),
      );
      const updateMods = (mods: LocalMod[]) =>
        mods.map((mod) => {
          const newOrder = orderByRemoteId.get(mod.remoteId);
          return newOrder === mod.installOrder
            ? mod
            : { ...mod, installOrder: newOrder };
        });

      return applyToModsAndActiveProfile(state, updateMods);
    }),

  updateModVpksAfterReorder: (vpkMappings: Array<[string, string[]]>) =>
    set((state) => {
      logger
        .withMetadata({
          mappingsCount: vpkMappings.length,
          mappings: vpkMappings.map(([remoteId, vpks]) => ({
            remoteId,
            vpkCount: vpks.length,
          })),
        })
        .info("Updating mod VPK mappings after reorder");

      const vpkMap = new Map(vpkMappings);
      const updateMods = (mods: typeof state.localMods) =>
        mods.map((mod) => {
          const newVpks = vpkMap.get(mod.remoteId);
          if (newVpks) {
            logger
              .withMetadata({
                remoteId: mod.remoteId,
                oldVpks: mod.installedVpks,
                newVpks,
              })
              .info("Updating VPKs for mod");
            return {
              ...mod,
              installedVpks: newVpks,
            };
          }
          return mod;
        });

      return applyToModsAndActiveProfile(state, updateMods);
    }),

  getOrderedMods: () =>
    get().localMods.filter(isInstalledModWithVpks).sort(byLoadOrder),

  getNextInstallOrder: () => {
    const { localMods } = get();
    if (localMods.length === 0) return 0;

    const maxOrder = Math.max(
      ...localMods.map((mod) => mod.installOrder ?? -1),
    );
    return maxOrder + 1;
  },

  migrateLegacyMods: () => {
    set((state) => {
      const installedMods = state.localMods.filter(
        (mod) =>
          mod.status === ModStatus.Installed &&
          mod.installedVpks &&
          mod.installedVpks.length > 0,
      );

      const needsMigration = installedMods.some(
        (mod) => mod.installOrder === undefined,
      );

      if (!needsMigration) {
        return state;
      }

      logger
        .withMetadata({
          totalMods: state.localMods.length,
          installedMods: installedMods.length,
          modsToMigrate: installedMods.filter(
            (mod) => mod.installOrder === undefined,
          ).length,
        })
        .info("Migrating legacy installed mods without install order");

      const sortedInstalledMods = [...installedMods].sort((a, b) => {
        const dateA = a.downloadedAt ? new Date(a.downloadedAt).getTime() : 0;
        const dateB = b.downloadedAt ? new Date(b.downloadedAt).getTime() : 0;
        return dateA - dateB;
      });

      const modOrderUpdates = new Map<string, number>();
      sortedInstalledMods.forEach((mod, index) => {
        if (mod.installOrder === undefined) {
          modOrderUpdates.set(mod.remoteId, index);
        }
      });

      const migratedMods = state.localMods.map((mod) => {
        const newOrder = modOrderUpdates.get(mod.remoteId);
        return {
          ...mod,
          installOrder: newOrder !== undefined ? newOrder : mod.installOrder,
        };
      });

      logger
        .withMetadata({ migratedInstalledMods: modOrderUpdates.size })
        .info("Legacy mod migration completed");

      return {
        ...state,
        localMods: migratedMods,
      };
    });
  },

  setDetectedHero: (
    remoteId: string,
    hero: string | null,
    usesCriticalPaths?: boolean,
  ) =>
    set((state) => {
      const updateMods = (mods: LocalMod[]) =>
        mods.map((mod) =>
          mod.remoteId === remoteId
            ? {
                ...mod,
                detectedHero: hero,
                usesCriticalPaths: usesCriticalPaths ?? mod.usesCriticalPaths,
              }
            : mod,
        );

      return applyToModsAndAllProfiles(state, updateMods);
    }),

  setHeroOverride: (remoteId, heroOverride) =>
    set((state) => {
      const updateMods = (mods: LocalMod[]) =>
        mods.map((mod) => {
          if (mod.remoteId !== remoteId) return mod;

          if (heroOverride === undefined) {
            const { heroOverride: _heroOverride, ...nextMod } = mod;
            return nextMod;
          }

          return {
            ...mod,
            heroOverride,
          };
        });

      return applyToModsAndAllProfiles(state, updateMods);
    }),

  clearAllDetectedHeroes: () =>
    set((state) => {
      // oxlint-disable-next-line unicorn/consistent-function-scoping
      const updateMods = (mods: LocalMod[]) =>
        mods.map((mod) => ({
          ...mod,
          detectedHero: undefined,
        }));

      return applyToModsAndAllProfiles(state, updateMods);
    }),

  setHeroDetection: (progress) =>
    set((state) => ({
      heroDetection: { ...state.heroDetection, ...progress },
    })),
});

export const createModsSlice: StateCreator<State, [], [], ModsState> = (
  set,
  get,
  store,
) => {
  const slice = createBaseModsSlice(set, get, store);
  return import.meta.env.DEV ? withMirrorInvariant(slice, get) : slice;
};
