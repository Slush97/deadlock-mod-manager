import { beforeEach, describe, expect, it, mock } from "bun:test";
import type { ModDto } from "@deadlock-mods/shared";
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
    status: ModStatus.Downloaded,
    ...overrides,
  }) as LocalMod;

const makeDto = (remoteId: string, overrides: Partial<ModDto> = {}) =>
  ({
    id: `mod_${remoteId}`,
    remoteId,
    name: `Fresh ${remoteId}`,
    description: "fresh description",
    author: "fresh author",
    likes: 42,
    tags: ["fresh"],
    images: [],
    isNSFW: false,
    filesUpdatedAt: null,
    ...overrides,
  }) as ModDto;

const makeProfile = (id: string, mods: LocalMod[]): ModProfile => ({
  id: profileId(id),
  name: id,
  createdAt: new Date().toISOString(),
  enabledMods: Object.fromEntries(
    mods.map((mod) => [
      mod.remoteId,
      {
        remoteId: mod.remoteId,
        enabled: true,
        lastModified: new Date().toISOString(),
      },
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

const activeProfileMods = () => {
  const state = usePersistedStore.getState();
  return state.profiles[state.activeProfileId].mods;
};

const profileMods = (id: string) =>
  usePersistedStore.getState().profiles[profileId(id)].mods;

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
    seed([makeMod("1", { status: ModStatus.Downloaded })]);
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

describe("setInstalledFileTree", () => {
  beforeEach(() => {
    seed([
      makeMod("1", {
        status: ModStatus.Downloading,
        installedVpks: ["pak01_dir.vpk"],
        installedFileTree: fileTree("existing.vpk"),
      }),
    ]);
  });

  it("replaces only the file tree", () => {
    usePersistedStore.getState().setInstalledFileTree("1", fileTree("new.vpk"));

    const mod = usePersistedStore.getState().localMods[0];
    expect(mod.installedFileTree?.files[0].name).toBe("new.vpk");
    expect(mod.installedVpks).toEqual(["pak01_dir.vpk"]);
    expect(mod.status).toBe(ModStatus.Downloading);
  });

  it("mirrors into the active profile", () => {
    usePersistedStore.getState().setInstalledFileTree("1", fileTree("new.vpk"));

    expect(activeProfileMods()).toEqual(usePersistedStore.getState().localMods);
  });
});

describe("refreshModMetadata", () => {
  const filesUpdatedAt = new Date("2026-02-01T00:00:00.000Z");

  const installed = (overrides: Partial<LocalMod> = {}) =>
    makeMod("1", {
      name: "Stale 1",
      description: "stale description",
      author: "stale author",
      likes: 1,
      tags: ["stale"],
      status: ModStatus.Installed,
      installedVpks: ["pak01_dir.vpk"],
      installedFileTree: fileTree("a.vpk"),
      installOrder: 3,
      downloadedAt: "2026-01-01T00:00:00.000Z",
      selectedDownloads: [
        { url: "https://example.test/a.zip", name: "a.zip", size: 1 },
      ],
      activeVariantArchive: "a.zip",
      detectedHero: "abrams",
      usesCriticalPaths: true,
      heroOverride: "bebop",
      filesUpdatedAt,
      ...overrides,
    });

  it("refreshes remote fields and keeps local install state", () => {
    seed([installed()], { other: [installed()] });

    usePersistedStore
      .getState()
      .refreshModMetadata("1", makeDto("1", { filesUpdatedAt }));

    const mod = usePersistedStore.getState().localMods[0];
    expect(mod.name).toBe("Fresh 1");
    expect(mod.description).toBe("fresh description");
    expect(mod.author).toBe("fresh author");
    expect(mod.likes).toBe(42);
    expect(mod.tags).toEqual(["fresh"]);

    expect(mod.status).toBe(ModStatus.Installed);
    expect(mod.installedVpks).toEqual(["pak01_dir.vpk"]);
    expect(mod.installedFileTree?.files[0].name).toBe("a.vpk");
    expect(mod.installOrder).toBe(3);
    expect(mod.downloadedAt).toBe("2026-01-01T00:00:00.000Z");
    expect(mod.selectedDownloads?.[0].name).toBe("a.zip");
    expect(mod.activeVariantArchive).toBe("a.zip");
    expect(mod.heroOverride).toBe("bebop");
  });

  it("mirrors into every profile", () => {
    seed([installed()], { other: [installed()] });

    usePersistedStore
      .getState()
      .refreshModMetadata("1", makeDto("1", { filesUpdatedAt }));

    expect(activeProfileMods()).toEqual(usePersistedStore.getState().localMods);
    expect(profileMods("other")[0].name).toBe("Fresh 1");
  });

  it("does not erase fields the dto leaves out", () => {
    seed([installed({ audioUrl: "https://example.test/preview.mp3" })]);

    usePersistedStore
      .getState()
      .refreshModMetadata("1", makeDto("1", { filesUpdatedAt }));

    expect(usePersistedStore.getState().localMods[0].audioUrl).toBe(
      "https://example.test/preview.mp3",
    );
  });

  it("keeps the detected hero when the files did not change", () => {
    seed([installed()]);

    usePersistedStore.getState().refreshModMetadata(
      "1",
      makeDto("1", {
        filesUpdatedAt: new Date(filesUpdatedAt.toISOString()),
      }),
    );

    const mod = usePersistedStore.getState().localMods[0];
    expect(mod.detectedHero).toBe("abrams");
    expect(mod.usesCriticalPaths).toBe(true);
  });

  it("clears the detected hero when the files changed", () => {
    seed([installed()]);

    usePersistedStore.getState().refreshModMetadata(
      "1",
      makeDto("1", {
        filesUpdatedAt: new Date("2026-03-01T00:00:00.000Z"),
      }),
    );

    const mod = usePersistedStore.getState().localMods[0];
    expect(mod.detectedHero).toBeUndefined();
    expect(mod.usesCriticalPaths).toBeUndefined();
    expect(mod.heroOverride).toBe("bebop");
  });

  it("leaves profiles that do not hold the mod untouched", () => {
    seed([installed()], { other: [makeMod("2")] });
    const before = usePersistedStore.getState().profiles[profileId("other")];

    usePersistedStore
      .getState()
      .refreshModMetadata("1", makeDto("1", { filesUpdatedAt }));

    expect(usePersistedStore.getState().profiles[profileId("other")]).toBe(
      before,
    );
  });
});

const downloads = (name: string) => [
  { url: `https://example.test/${name}`, name, size: 1 },
];

describe("setModDownloadsBatch", () => {
  it("applies every entry in a single store write", () => {
    seed([makeMod("1"), makeMod("2"), makeMod("3")]);

    let writes = 0;
    const unsubscribe = usePersistedStore.subscribe(() => {
      writes += 1;
    });
    usePersistedStore.getState().setModDownloadsBatch([
      ["1", downloads("a.zip")],
      ["3", downloads("c.zip")],
    ]);
    unsubscribe();

    expect(writes).toBe(1);
    const mods = usePersistedStore.getState().localMods;
    expect(mods[0].downloads?.[0].name).toBe("a.zip");
    expect(mods[1].downloads).toBeUndefined();
    expect(mods[2].downloads?.[0].name).toBe("c.zip");
    expect(activeProfileMods()).toEqual(mods);
  });

  it("keeps the mods it does not name identical", () => {
    seed([makeMod("1"), makeMod("2")]);
    const untouched = usePersistedStore.getState().localMods[1];

    usePersistedStore
      .getState()
      .setModDownloadsBatch([["1", downloads("a.zip")]]);

    expect(usePersistedStore.getState().localMods[1]).toBe(untouched);
  });
});

describe("downloadedAt", () => {
  const stale = "2020-01-01T00:00:00.000Z";

  it("refreshes when the batch update writeback replays the install", () => {
    seed([
      makeMod("1", {
        status: ModStatus.Extracting,
        downloadedAt: stale,
        installedVpks: ["pak01_dir.vpk"],
      }),
    ]);

    const store = usePersistedStore.getState();
    store.setInstalledVpks("1", ["pak02_dir.vpk"], fileTree("fresh.vpk"));
    store.setSelectedDownloads("1", []);
    store.setModStatus("1", ModStatus.Installed);
    store.refreshDownloadedAt("1");

    const mod = usePersistedStore.getState().localMods[0];
    expect(mod.status).toBe(ModStatus.Installed);
    expect(Date.parse(mod.downloadedAt ?? "")).toBeGreaterThan(
      Date.parse(stale),
    );
    expect(activeProfileMods()).toEqual(usePersistedStore.getState().localMods);
  });

  it("stamps when a download finishes", () => {
    seed([makeMod("1", { status: ModStatus.Extracting })]);

    usePersistedStore.getState().setModStatus("1", ModStatus.Downloaded);

    expect(
      Number.isNaN(
        Date.parse(
          usePersistedStore.getState().localMods[0].downloadedAt ?? "",
        ),
      ),
    ).toBe(false);
  });

  it("stamps a value that survives the JSON round-trip unchanged", () => {
    seed([makeMod("1", { status: ModStatus.Extracting })]);

    usePersistedStore.getState().setModStatus("1", ModStatus.Downloaded);

    const mod = usePersistedStore.getState().localMods[0];
    const rehydrated = JSON.parse(JSON.stringify(mod)) as LocalMod;
    expect(rehydrated.downloadedAt).toBe(mod.downloadedAt);
  });

  it("does not move when an installed mod is disabled", () => {
    seed([makeMod("1", { status: ModStatus.Installed, downloadedAt: stale })]);

    usePersistedStore.getState().setModStatus("1", ModStatus.Downloaded);

    expect(usePersistedStore.getState().localMods[0].downloadedAt).toEqual(
      stale,
    );
  });
});

describe("dual writes to the active profile", () => {
  beforeEach(() => {
    seed(
      [
        makeMod("1", { status: ModStatus.Installed, installOrder: 0 }),
        makeMod("2", { status: ModStatus.Downloaded, installOrder: 1 }),
      ],
      { other: [makeMod("1", { status: ModStatus.Downloaded })] },
    );
  });

  it("setModStatus mirrors into the active profile", () => {
    usePersistedStore.getState().setModStatus("2", ModStatus.Installing);

    expect(usePersistedStore.getState().localMods[1].status).toBe(
      ModStatus.Installing,
    );
    expect(activeProfileMods()).toEqual(usePersistedStore.getState().localMods);
    expect(profileMods("other")[0].status).toBe(ModStatus.Downloaded);
  });

  it("setModStatus writes the same downloadedAt to both copies", () => {
    usePersistedStore.getState().setModStatus("2", ModStatus.Installing);
    usePersistedStore.getState().setModStatus("2", ModStatus.Installed);

    const local = usePersistedStore.getState().localMods[1];
    expect(Number.isNaN(Date.parse(local.downloadedAt ?? ""))).toBe(false);
    expect(activeProfileMods()[1].downloadedAt).toEqual(local.downloadedAt);
  });

  it("setInstalledVpks mirrors into the active profile", () => {
    usePersistedStore
      .getState()
      .setInstalledVpks("1", ["pak01_dir.vpk"], fileTree("a.vpk"));

    expect(activeProfileMods()).toEqual(usePersistedStore.getState().localMods);
    expect(activeProfileMods()[0].installedVpks).toEqual(["pak01_dir.vpk"]);
  });

  it("setSelectedDownloads mirrors into the active profile", () => {
    const downloads = [
      { url: "https://example.test/a.zip", name: "a.zip", size: 1 },
    ];
    usePersistedStore.getState().setSelectedDownloads("1", downloads);

    expect(activeProfileMods()[0].selectedDownloads).toEqual(downloads);
    expect(activeProfileMods()).toEqual(usePersistedStore.getState().localMods);
  });

  it("setModDownloads mirrors into the active profile", () => {
    const downloads = [
      { url: "https://example.test/b.zip", name: "b.zip", size: 2 },
    ];
    usePersistedStore.getState().setModDownloads("1", downloads);

    expect(activeProfileMods()[0].downloads).toEqual(downloads);
    expect(activeProfileMods()).toEqual(usePersistedStore.getState().localMods);
  });

  it("setActiveVariantArchive mirrors into the active profile", () => {
    usePersistedStore.getState().setActiveVariantArchive("1", "variant.zip");

    expect(activeProfileMods()[0].activeVariantArchive).toBe("variant.zip");
    expect(activeProfileMods()).toEqual(usePersistedStore.getState().localMods);
  });

  it("reorderMods mirrors into the active profile", () => {
    seed([
      makeMod("1", {
        status: ModStatus.Installed,
        installedVpks: ["pak01_dir.vpk"],
        installOrder: 0,
      }),
      makeMod("2", {
        status: ModStatus.Installed,
        installedVpks: ["pak02_dir.vpk"],
        installOrder: 1,
      }),
    ]);

    usePersistedStore.getState().reorderMods(["2", "1"]);

    expect(activeProfileMods()[0].installOrder).toBe(1);
    expect(activeProfileMods()[1].installOrder).toBe(0);
    expect(activeProfileMods()).toEqual(usePersistedStore.getState().localMods);
  });
});

describe("reorderMods", () => {
  const installed = (remoteId: string, installOrder?: number) =>
    makeMod(remoteId, {
      status: ModStatus.Installed,
      installedVpks: [`pak0${remoteId}_dir.vpk`],
      installOrder,
    });

  it("clears the order of mods that are not installed", () => {
    seed([
      installed("1", 0),
      makeMod("2", { status: ModStatus.Downloaded, installOrder: 1 }),
      makeMod("3", {
        status: ModStatus.Installed,
        installedVpks: [],
        installOrder: 2,
      }),
    ]);

    usePersistedStore.getState().reorderMods(["1"]);

    const mods = usePersistedStore.getState().localMods;
    expect(mods[0].installOrder).toBe(0);
    expect(mods[1].installOrder).toBeUndefined();
    expect(mods[2].installOrder).toBeUndefined();
  });

  it("renumbers installed mods densely from zero", () => {
    seed([installed("1", 4), installed("2", 9), installed("3", 12)]);

    usePersistedStore.getState().reorderMods(["3", "1", "2"]);

    const orders = Object.fromEntries(
      usePersistedStore
        .getState()
        .localMods.map((m) => [m.remoteId, m.installOrder]),
    );
    expect(orders).toEqual({ "1": 1, "2": 2, "3": 0 });
  });

  it("appends installed mods the caller did not name", () => {
    seed([installed("1", 0), installed("2", 1), installed("3", 2)]);

    usePersistedStore.getState().reorderMods(["3"]);

    const orders = Object.fromEntries(
      usePersistedStore
        .getState()
        .localMods.map((m) => [m.remoteId, m.installOrder]),
    );
    expect(orders).toEqual({ "1": 1, "2": 2, "3": 0 });
  });
});

describe("getOrderedMods", () => {
  it("puts mods without an order last, oldest download first", () => {
    seed([
      makeMod("ordered", {
        status: ModStatus.Installed,
        installedVpks: ["pak02_dir.vpk"],
        installOrder: 1,
      }),
      makeMod("new", {
        status: ModStatus.Installed,
        installedVpks: ["pak04_dir.vpk"],
        downloadedAt: "2026-02-01T00:00:00.000Z",
      }),
      makeMod("old", {
        status: ModStatus.Installed,
        installedVpks: ["pak03_dir.vpk"],
        downloadedAt: "2026-01-01T00:00:00.000Z",
      }),
      makeMod("downloaded", { status: ModStatus.Downloaded, installOrder: 0 }),
    ]);

    expect(
      usePersistedStore
        .getState()
        .getOrderedMods()
        .map((m) => m.remoteId),
    ).toEqual(["ordered", "old", "new"]);
  });
});

describe("removeMod", () => {
  beforeEach(() => {
    seed([makeMod("1"), makeMod("2")], {
      other: [makeMod("1"), makeMod("3")],
    });
    usePersistedStore.setState({
      favorites: ["1", "2"],
      perItemNSFWOverrides: { "1": true, "2": false },
      modProgress: { "1": { percentage: 50 } },
    });
  });

  it("removes the mod from every profile's mods and enabledMods", () => {
    usePersistedStore.getState().removeMod("1");

    expect(
      usePersistedStore.getState().localMods.map((m) => m.remoteId),
    ).toEqual(["2"]);
    expect(activeProfileMods().map((m) => m.remoteId)).toEqual(["2"]);
    expect(profileMods("other").map((m) => m.remoteId)).toEqual(["3"]);

    const profiles = usePersistedStore.getState().profiles;
    expect(profiles[profileId("default")].enabledMods["1"]).toBeUndefined();
    expect(profiles[profileId("other")].enabledMods["1"]).toBeUndefined();
    expect(profiles[profileId("other")].enabledMods["3"]).toBeDefined();
  });

  it("removes the satellite state keyed by the mod", () => {
    usePersistedStore.getState().removeMod("1");

    const state = usePersistedStore.getState();
    expect(state.favorites).toEqual(["2"]);
    expect(state.perItemNSFWOverrides).toEqual({ "2": false });
    expect(state.modProgress["1"]).toBeUndefined();
  });
});

describe("addLocalMod", () => {
  it("dedupes on remoteId, not on the local id", () => {
    seed([makeMod("1", { id: "mod_1" })]);

    usePersistedStore.getState().addLocalMod({
      id: "different_local_id",
      remoteId: "1",
      name: "Mod 1",
    } as never);

    expect(usePersistedStore.getState().localMods).toHaveLength(1);
    expect(activeProfileMods()).toHaveLength(1);
  });

  it("still adds a mod with an unknown remoteId", () => {
    seed([makeMod("1")]);

    usePersistedStore
      .getState()
      .addLocalMod({ id: "mod_2", remoteId: "2", name: "Mod 2" } as never);

    expect(
      usePersistedStore.getState().localMods.map((m) => m.remoteId),
    ).toEqual(["1", "2"]);
    expect(activeProfileMods()).toEqual(usePersistedStore.getState().localMods);
  });

  it("assigns no install order at download time", () => {
    seed([
      makeMod("1", {
        status: ModStatus.Installed,
        installedVpks: ["pak01_dir.vpk"],
        installOrder: 0,
      }),
    ]);

    usePersistedStore
      .getState()
      .addLocalMod({ id: "mod_2", remoteId: "2", name: "Mod 2" } as never);

    expect(
      usePersistedStore.getState().localMods[1].installOrder,
    ).toBeUndefined();
  });
});

describe("clearMods", () => {
  it("clears mods, enabledMods and favorites across every profile", () => {
    seed([makeMod("1"), makeMod("2")], { other: [makeMod("3")] });
    usePersistedStore.setState({ favorites: ["1", "3"] });

    usePersistedStore.getState().clearMods();

    const state = usePersistedStore.getState();
    expect(state.localMods).toEqual([]);
    expect(state.favorites).toEqual([]);
    expect(state.modProgress).toEqual({});
    for (const profile of Object.values(state.profiles)) {
      expect(profile.mods).toEqual([]);
      expect(profile.enabledMods).toEqual({});
    }
  });
});
