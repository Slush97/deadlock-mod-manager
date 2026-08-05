import { beforeEach, describe, expect, it, mock } from "bun:test";
import type { LocalMod, ModFileTree } from "@/types/mods";
import type { ModProfile, ProfileId } from "@/types/profiles";

const noop = () => undefined;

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
mock.module("@tauri-apps/api/core", () => ({ invoke: async () => undefined }));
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
  getMod: async () => null,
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
    status: ModStatus.Downloaded,
    ...overrides,
  }) as LocalMod;

const makeProfile = (id: string, mods: LocalMod[]): ModProfile => ({
  id: profileId(id),
  name: id,
  createdAt: new Date(),
  enabledMods: Object.fromEntries(
    mods.map((mod) => [
      mod.remoteId,
      { remoteId: mod.remoteId, enabled: true, lastModified: new Date() },
    ]),
  ),
  isDefault: id === "default",
  folderName: id === "default" ? null : `folder_${id}`,
  mods,
});

const fileTree = (name: string): ModFileTree => ({
  files: [
    {
      name,
      path: name,
      size: 1,
      is_selected: true,
      archive_name: "archive.zip",
    },
  ],
  total_files: 1,
  has_multiple_files: false,
});

const seed = (
  mods: LocalMod[],
  extraProfiles: Record<string, LocalMod[]> = {},
) => {
  usePersistedStore.setState({
    localMods: mods,
    modProgress: {},
    favorites: [],
    perItemNSFWOverrides: {},
    activeProfileId: profileId("default"),
    profiles: {
      [profileId("default")]: makeProfile("default", mods),
      ...Object.fromEntries(
        Object.entries(extraProfiles).map(([id, profileMods]) => [
          profileId(id),
          makeProfile(id, profileMods),
        ]),
      ),
    },
  });
};

describe("setInstalledVpks", () => {
  beforeEach(() => {
    seed([
      makeMod("1", {
        status: ModStatus.Installed,
        installedFileTree: fileTree("existing.vpk"),
      }),
    ]);
  });

  it("does not change the mod status", () => {
    usePersistedStore.setState({
      localMods: [makeMod("1", { status: ModStatus.Downloaded })],
    });
    usePersistedStore.getState().setInstalledVpks("1", ["pak01_dir.vpk"]);

    expect(usePersistedStore.getState().localMods[0].status).toBe(
      ModStatus.Downloaded,
    );
  });

  it("keeps the existing file tree when none is supplied", () => {
    usePersistedStore.getState().setInstalledVpks("1", ["pak01_dir.vpk"]);

    const mod = usePersistedStore.getState().localMods[0];
    expect(mod.installedVpks).toEqual(["pak01_dir.vpk"]);
    expect(mod.installedFileTree?.files[0].name).toBe("existing.vpk");
  });

  it("replaces the file tree when one is supplied", () => {
    usePersistedStore
      .getState()
      .setInstalledVpks("1", ["pak01_dir.vpk"], fileTree("fresh.vpk"));

    expect(
      usePersistedStore.getState().localMods[0].installedFileTree?.files[0]
        .name,
    ).toBe("fresh.vpk");
  });
});
