import { beforeEach, describe, expect, it, mock } from "bun:test";
import type { ModDto } from "@deadlock-mods/shared";
import type { LocalMod } from "@/types/mods";
import type { ModProfile, ProfileId } from "@/types/profiles";

const noop = () => undefined;

let invokeImpl: (name: string) => Promise<unknown> = async () => undefined;
let getModImpl: (remoteId: string) => Promise<unknown> = async () => null;

const createLoggerMockExports = () => {
  const make = (): Record<string, unknown> => {
    const obj: Record<string, unknown> = {};
    obj.withMetadata = () => make();
    obj.withError = () => make();
    obj.warn = noop;
    obj.error = noop;
    obj.info = noop;
    obj.debug = noop;
    obj.trace = noop;
    return obj;
  };
  return { createLogger: () => make(), default: make() };
};

mock.module("@/lib/logger", createLoggerMockExports);
mock.module(
  new URL("../../logger.ts", import.meta.url).href,
  createLoggerMockExports,
);
mock.module("@tauri-apps/api/core", () => ({
  invoke: (name: string) => invokeImpl(name),
}));
mock.module("@tauri-apps/plugin-store", () => ({ getStore: async () => null }));
mock.module("@tauri-apps/plugin-log", () => ({
  debug: noop,
  error: noop,
  info: noop,
  trace: noop,
  warn: noop,
}));
mock.module("@/lib/api-client", () => ({
  BASE_URL: "http://test.local",
  getMod: (remoteId: string) => getModImpl(remoteId),
  getGameBananaFileservers: async () => [],
}));
mock.module("@/lib/plugins", () => ({ getPlugins: () => [] }));

const { ModStatus } = await import("@/types/mods");
const { usePersistedStore } = await import("..");

const profileId = (id: string) => id as unknown as ProfileId;

const makeMod = (remoteId: string, overrides: Partial<LocalMod> = {}) =>
  ({
    id: `mod_${remoteId}`,
    remoteId,
    name: `Mod ${remoteId}`,
    status: ModStatus.Installed,
    installedVpks: ["pak01_dir.vpk"],
    installOrder: 3,
    downloadedAt: "2026-01-01T00:00:00.000Z",
    installedFileTree: {
      files: [
        {
          name: "a.vpk",
          path: "a.vpk",
          size: 1,
          is_selected: true,
          archive_name: "a.zip",
        },
      ],
      total_files: 1,
      has_multiple_files: false,
    },
    detectedHero: "abrams",
    ...overrides,
  }) as LocalMod;

const makeProfile = (id: string, mods: LocalMod[]): ModProfile => ({
  id: profileId(id),
  name: id,
  createdAt: new Date(0).toISOString(),
  enabledMods: {},
  isDefault: id === "default",
  folderName: id === "default" ? null : `folder_${id}`,
  mods,
});

const seed = (
  activeProfileId: string,
  profiles: Record<string, LocalMod[]>,
) => {
  usePersistedStore.setState({
    activeProfileId: profileId(activeProfileId),
    localMods: [...profiles[activeProfileId]],
    profiles: Object.fromEntries(
      Object.entries(profiles).map(([id, mods]) => [
        profileId(id),
        makeProfile(id, mods),
      ]),
    ),
  });
};

const defaultMods = () =>
  usePersistedStore.getState().profiles[profileId("default")].mods;

describe("applyImportInstalledModsToProfile", () => {
  it("prefers the fetched dto for remote fields and the stale copy for install state", () => {
    seed("default", {
      default: [
        makeMod("shared", {
          name: "Stale name",
          author: "Stale author",
          likes: 1,
          selectedDownloads: [
            { url: "https://example.test/a.zip", name: "a.zip", size: 1 },
          ],
          heroOverride: "bebop",
        }),
      ],
    });

    usePersistedStore.getState().applyImportInstalledModsToProfile(
      profileId("default"),
      [
        {
          modId: "shared",
          modName: "Fresh name",
          installedVpks: ["pak04_dir.vpk"],
        },
      ],
      new Map([
        [
          "shared",
          {
            id: "mod_shared",
            remoteId: "shared",
            name: "Fresh name",
            author: "Fresh author",
            likes: 99,
          } as ModDto,
        ],
      ]),
    );

    const mod = defaultMods()[0];
    expect(mod.name).toBe("Fresh name");
    expect(mod.author).toBe("Fresh author");
    expect(mod.likes).toBe(99);

    expect(mod.status).toBe(ModStatus.Installed);
    expect(mod.installedVpks).toEqual(["pak04_dir.vpk"]);
    expect(mod.installOrder).toBe(3);
    expect(mod.downloadedAt).toBe("2026-01-01T00:00:00.000Z");
    expect(mod.selectedDownloads?.[0].name).toBe("a.zip");
    expect(mod.heroOverride).toBe("bebop");
    expect(usePersistedStore.getState().localMods[0]).toEqual(mod);
  });
});

describe("deleteProfile", () => {
  beforeEach(() => {
    invokeImpl = async () => undefined;
  });

  it("merges mods no other profile knows about into the fallback, stripped of install state", async () => {
    seed("custom", {
      default: [makeMod("shared")],
      custom: [makeMod("shared"), makeMod("only-here")],
    });

    const deleted = await usePersistedStore
      .getState()
      .deleteProfile(profileId("custom"));

    expect(deleted).toBe(true);
    expect(usePersistedStore.getState().activeProfileId).toBe(
      profileId("default"),
    );
    expect(defaultMods().map((mod) => mod.remoteId)).toEqual([
      "shared",
      "only-here",
    ]);

    const merged = defaultMods()[1];
    expect(merged.status).toBe(ModStatus.Downloaded);
    expect(merged.installedVpks).toEqual([]);
    expect(merged.installOrder).toBeUndefined();
    expect(merged.downloadedAt).toBe("2026-01-01T00:00:00.000Z");
    expect(merged.installedFileTree?.files[0].name).toBe("a.vpk");
    expect(merged.detectedHero).toBe("abrams");
  });

  it("keeps localMods mirroring the fallback profile after the merge", async () => {
    seed("custom", {
      default: [],
      custom: [makeMod("only-here")],
    });

    await usePersistedStore.getState().deleteProfile(profileId("custom"));

    expect(usePersistedStore.getState().localMods).toEqual(defaultMods());
  });

  it("mirrors the merge into localMods when the fallback is already active", async () => {
    seed("default", {
      default: [makeMod("shared")],
      custom: [makeMod("shared"), makeMod("only-here")],
    });

    await usePersistedStore.getState().deleteProfile(profileId("custom"));

    expect(usePersistedStore.getState().activeProfileId).toBe(
      profileId("default"),
    );
    expect(usePersistedStore.getState().localMods).toEqual(defaultMods());
    expect(defaultMods().map((mod) => mod.remoteId)).toEqual([
      "shared",
      "only-here",
    ]);
  });

  it("restores localMods from the current fallback state when deletion fails", async () => {
    seed("custom", {
      default: [makeMod("in-default")],
      custom: [makeMod("only-here")],
    });

    invokeImpl = async (name: string) => {
      if (name === "delete_profile_folder") {
        throw new Error("folder busy");
      }
      return undefined;
    };

    const deleted = await usePersistedStore
      .getState()
      .deleteProfile(profileId("custom"));

    expect(deleted).toBe(false);
    expect(usePersistedStore.getState().activeProfileId).toBe(
      profileId("default"),
    );
    expect(
      usePersistedStore.getState().localMods.map((mod) => mod.remoteId),
    ).toEqual(["in-default"]);
    expect(
      usePersistedStore.getState().profiles[profileId("custom")],
    ).toBeDefined();
  });

  it("refuses to delete the default profile", async () => {
    seed("default", { default: [makeMod("shared")] });

    const deleted = await usePersistedStore
      .getState()
      .deleteProfile(profileId("default"));

    expect(deleted).toBe(false);
    expect(defaultMods()).toHaveLength(1);
  });
});

describe("restoreModsFromManifest", () => {
  beforeEach(() => {
    getModImpl = async (remoteId: string) => ({
      id: `mod_${remoteId}`,
      remoteId,
      name: `Mod ${remoteId}`,
    });
    invokeImpl = async (name: string) =>
      name === "get_profile_vpk_manifest"
        ? {
            version: 1,
            mods: {
              a: { enabled: true, order: null, currentVpks: ["pak01_dir.vpk"] },
              b: { enabled: false, order: null, currentVpks: [] },
              c: { enabled: true, order: null, currentVpks: ["pak02_dir.vpk"] },
            },
          }
        : undefined;
  });

  it("falls back to a dense order over the enabled mods only", async () => {
    seed("default", { default: [] });

    await usePersistedStore.getState().restoreModsFromManifest();

    const orders = Object.fromEntries(
      usePersistedStore
        .getState()
        .localMods.map((mod) => [mod.remoteId, mod.installOrder]),
    );
    expect(orders).toEqual({ a: 0, b: undefined, c: 1 });
  });
});
