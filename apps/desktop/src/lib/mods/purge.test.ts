import { afterEach, beforeEach, describe, expect, it, mock } from "bun:test";
import type { LocalMod } from "@/types/mods";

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

type InvokeArgs = Record<string, unknown>;

let invokeImpl: (
  name: string,
  args: InvokeArgs,
) => Promise<unknown> = async () => undefined;
const invokeCalls: { name: string; args: InvokeArgs }[] = [];

const cancelledDownloads: string[] = [];
let cancelDownloadImpl: (modId: string) => Promise<void> = async () =>
  undefined;

mock.module("@/lib/logger", createLoggerMockExports);
mock.module(
  new URL("../logger.ts", import.meta.url).href,
  createLoggerMockExports,
);
mock.module("@tauri-apps/api/core", () => ({
  invoke: (name: string, args: InvokeArgs) => {
    invokeCalls.push({ name, args });
    return invokeImpl(name, args);
  },
  transformCallback: () => 0,
}));
mock.module("@deadlock-mods/ui/components/sonner", () => ({
  toast: { success: noop, error: noop, warning: noop, info: noop },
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
  getMod: async () => null,
  getGameBananaFileservers: async () => [],
}));
mock.module("@/lib/plugins", () => ({ getPlugins: () => [] }));

const { ModStatus } = await import("@/types/mods");
const { downloadManager } = await import("@/lib/download/manager");
const { usePersistedStore } = await import("@/lib/store");
const { compactProfileModOrder, isPurgeComplete, purgeMod, purgeMods } =
  await import("./purge");

const realCancelDownload = downloadManager.cancelDownload.bind(downloadManager);

const makeMod = (remoteId: string, overrides: Partial<LocalMod> = {}) =>
  ({
    id: `mod_${remoteId}`,
    remoteId,
    name: `Mod ${remoteId}`,
    status: ModStatus.Installed,
    installedVpks: ["pak01_dir.vpk"],
    ...overrides,
  }) as LocalMod;

const completeReport = () => ({
  removedVpks: ["pak01_dir.vpk"],
  missingVpks: [],
  failedVpks: [],
  manifestCleaned: true,
  fontCleanupFailed: false,
});

beforeEach(() => {
  invokeCalls.length = 0;
  cancelledDownloads.length = 0;
  invokeImpl = async () => completeReport();
  cancelDownloadImpl = async () => undefined;
  downloadManager.cancelDownload = async (modId: string) => {
    cancelledDownloads.push(modId);
    await cancelDownloadImpl(modId);
  };
});

afterEach(() => {
  downloadManager.cancelDownload = realCancelDownload;
});

describe("isPurgeComplete", () => {
  it("accepts a report whose only complaint is font cleanup", () => {
    expect(
      isPurgeComplete({ ...completeReport(), fontCleanupFailed: true }),
    ).toBe(true);
  });

  it("accepts a report that only found files already gone", () => {
    expect(
      isPurgeComplete({
        ...completeReport(),
        removedVpks: [],
        missingVpks: ["pak01_dir.vpk"],
      }),
    ).toBe(true);
  });

  it("rejects a report with surviving files or a dirty manifest", () => {
    expect(
      isPurgeComplete({ ...completeReport(), failedVpks: ["pak01_dir.vpk"] }),
    ).toBe(false);
    expect(
      isPurgeComplete({ ...completeReport(), manifestCleaned: false }),
    ).toBe(false);
  });
});

const seedStore = (mods: LocalMod[]) => {
  const { activeProfileId, profiles } = usePersistedStore.getState();
  usePersistedStore.setState({
    localMods: mods,
    profiles: {
      ...profiles,
      [activeProfileId]: { ...profiles[activeProfileId], mods },
    },
  });
};

const statusOf = (remoteId: string) =>
  usePersistedStore.getState().localMods.find((m) => m.remoteId === remoteId)
    ?.status;

describe("purgeMod", () => {
  it("sends the mod's known vpks and the profile folder", async () => {
    await purgeMod(makeMod("1", { installedVpks: ["pak02_dir.vpk"] }), "p1");

    expect(invokeCalls).toEqual([
      {
        name: "purge_mod",
        args: {
          modId: "1",
          vpks: ["pak02_dir.vpk"],
          profileFolder: "p1",
        },
      },
    ]);
    expect(cancelledDownloads).toEqual([]);
  });

  it("cancels an in-flight download before deleting its files", async () => {
    await purgeMod(makeMod("7", { status: ModStatus.Downloading }), null);

    expect(cancelledDownloads).toEqual(["7"]);
    expect(invokeCalls.map((call) => call.name)).toEqual(["purge_mod"]);
  });

  it("still purges when the download is already past cancelling", async () => {
    cancelDownloadImpl = async () => {
      throw new Error("No active download found");
    };

    const report = await purgeMod(
      makeMod("8", { status: ModStatus.Extracting }),
      null,
    );

    expect(cancelledDownloads).toEqual(["8"]);
    expect(report.manifestCleaned).toBe(true);
  });
});

describe("purgeMod status wiring", () => {
  it("marks the mod removing while the purge runs and removed once it is clean", async () => {
    const mod = makeMod("1");
    seedStore([mod]);

    const seen: (string | undefined)[] = [];
    invokeImpl = async () => {
      seen.push(statusOf("1"));
      return completeReport();
    };

    await purgeMod(mod, null);

    expect(seen).toEqual([ModStatus.Removing]);
    expect(statusOf("1")).toBe(ModStatus.Removed);
  });

  it("marks the mod failed to remove when files survive", async () => {
    const mod = makeMod("2");
    seedStore([mod]);
    invokeImpl = async () => ({
      ...completeReport(),
      failedVpks: ["pak01_dir.vpk"],
    });

    await purgeMod(mod, null);

    expect(statusOf("2")).toBe(ModStatus.FailedToRemove);
  });

  it("marks the mod failed to remove when the command rejects", async () => {
    const mod = makeMod("3");
    seedStore([mod]);
    invokeImpl = async () => {
      throw new Error("locked");
    };

    await expect(purgeMod(mod, null)).rejects.toThrow("locked");
    expect(statusOf("3")).toBe(ModStatus.FailedToRemove);
  });

  it("reaches removing from a mod stranded in the error state", async () => {
    const mod = makeMod("4", { status: ModStatus.Error });
    seedStore([mod]);

    const seen: (string | undefined)[] = [];
    invokeImpl = async () => {
      seen.push(statusOf("4"));
      return completeReport();
    };

    await purgeMod(mod, null);

    expect(seen).toEqual([ModStatus.Removing]);
    expect(statusOf("4")).toBe(ModStatus.Removed);
  });
});

describe("purgeMods", () => {
  it("keeps the mods whose purge failed and reports the ones that went", async () => {
    invokeImpl = async (_name, args) => {
      const modId = args.modId as string;
      if (modId === "2") {
        throw new Error("boom");
      }
      if (modId === "3") {
        return { ...completeReport(), failedVpks: ["pak03_dir.vpk"] };
      }
      return completeReport();
    };

    const purged: string[] = [];
    const retained = await purgeMods(
      [makeMod("1"), makeMod("2"), makeMod("3"), makeMod("4")],
      null,
      (mod) => purged.push(mod.remoteId),
    );

    expect(purged).toEqual(["1", "4"]);
    expect(retained.map((mod) => mod.remoteId)).toEqual(["2", "3"]);
  });

  it("deletes the files of a mod stuck in the error state", async () => {
    const purged: string[] = [];
    const retained = await purgeMods(
      [makeMod("9", { status: ModStatus.Error })],
      "p1",
      (mod) => purged.push(mod.remoteId),
    );

    expect(invokeCalls).toEqual([
      {
        name: "purge_mod",
        args: { modId: "9", vpks: ["pak01_dir.vpk"], profileFolder: "p1" },
      },
    ]);
    expect(purged).toEqual(["9"]);
    expect(retained).toEqual([]);
  });

  it("purges every mod even when the first one throws", async () => {
    invokeImpl = async (_name, args) => {
      if (args.modId === "1") {
        throw new Error("boom");
      }
      return completeReport();
    };

    const purged: string[] = [];
    await purgeMods([makeMod("1"), makeMod("2")], null, (mod) =>
      purged.push(mod.remoteId),
    );

    expect(invokeCalls.map((call) => call.args.modId)).toEqual(["1", "2"]);
    expect(purged).toEqual(["2"]);
  });
});

describe("compactProfileModOrder", () => {
  it("compacts the profile and refreshes the store projection", async () => {
    await compactProfileModOrder("p1");

    expect(invokeCalls.map((call) => call.name)).toContain(
      "compact_profile_mod_order",
    );
    expect(invokeCalls[0]?.args).toEqual({ profileFolder: "p1" });
  });

  it("does not throw when compaction fails", async () => {
    invokeImpl = async () => {
      throw new Error("locked");
    };

    await compactProfileModOrder(null);
  });
});
