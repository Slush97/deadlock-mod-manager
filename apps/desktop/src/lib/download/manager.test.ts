import { beforeEach, describe, expect, it, mock } from "bun:test";
import type { LocalMod, ModFileTree, Progress } from "@/types/mods";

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

type EventHandler = (event: { payload: Record<string, unknown> }) => void;

const handlers = new Map<string, EventHandler>();
let invokeImpl: (name: string) => Promise<unknown> = async () => undefined;

mock.module("@/lib/logger", createLoggerMockExports);
mock.module(
  new URL("../logger.ts", import.meta.url).href,
  createLoggerMockExports,
);
mock.module("@tauri-apps/api/core", () => ({
  invoke: (name: string) => invokeImpl(name),
  transformCallback: () => 0,
}));
mock.module("@tauri-apps/api/event", () => ({
  listen: async (name: string, handler: EventHandler) => {
    handlers.set(name, handler);
    return () => undefined;
  },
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
const { usePersistedStore } = await import("../store");
const { downloadManager } = await import("./manager");

const fileTree: ModFileTree = {
  files: [
    {
      name: "cool.vpk",
      path: "cool.vpk",
      size: 1,
      is_selected: true,
      archive_name: "cool.zip",
    },
  ],
  total_files: 1,
  has_multiple_files: false,
};

const makeMod = (remoteId: string, overrides: Partial<LocalMod> = {}) =>
  ({
    id: `mod_${remoteId}`,
    remoteId,
    name: `Mod ${remoteId}`,
    status: ModStatus.Downloading,
    installedVpks: [],
    ...overrides,
  }) as LocalMod;

const emit = (name: string, payload: Record<string, unknown>) => {
  const handler = handlers.get(name);
  if (!handler) {
    throw new Error(`no listener registered for ${name}`);
  }
  handler({ payload });
};

let completed: string[] = [];
let progressed: Progress[] = [];

const queue = (remoteId: string) => {
  const manager = downloadManager as unknown as {
    pendingDownloads: Map<string, unknown>;
  };
  manager.pendingDownloads.set(remoteId, {
    remoteId,
    name: `Mod ${remoteId}`,
    onStart: noop,
    onProgress: (progress: Progress) => progressed.push(progress),
    onComplete: (path: string) => completed.push(path),
    onError: noop,
  });
};

invokeImpl = async () => [];
await downloadManager.init();

beforeEach(() => {
  completed = [];
  progressed = [];
  usePersistedStore.setState({ localMods: [], modProgress: {} });
  (
    downloadManager as unknown as { pendingDownloads: Map<string, unknown> }
  ).pendingDownloads.clear();
});

describe("download events for mods that are still in the library", () => {
  it("forwards completion, progress and file trees", () => {
    usePersistedStore.setState({ localMods: [makeMod("1")] });
    queue("1");

    emit("download-progress", {
      modId: "1",
      progress: 1,
      progressTotal: 1,
      total: 2,
      transferSpeed: 3,
    });
    emit("download-file-tree", { modId: "1", fileTree });
    emit("download-completed", { modId: "1", path: "/mods/1" });

    expect(progressed).toHaveLength(1);
    expect(completed).toEqual(["/mods/1"]);
    expect(
      usePersistedStore.getState().localMods[0]?.installedFileTree,
    ).toEqual(fileTree);
  });
});

describe("download events for mods the user already deleted", () => {
  it("ignores completion, progress, file tree and extraction status", () => {
    queue("2");

    emit("download-progress", {
      modId: "2",
      progress: 1,
      progressTotal: 1,
      total: 2,
      transferSpeed: 3,
    });
    emit("download-file-tree", { modId: "2", fileTree });
    emit("download-extracting", { modId: "2" });
    emit("download-completed", { modId: "2", path: "/mods/2" });

    expect(progressed).toEqual([]);
    expect(completed).toEqual([]);
    expect(usePersistedStore.getState().localMods).toEqual([]);
  });
});

describe("cancelDownload", () => {
  it("drops the queue entry even when the backend has no such download", async () => {
    queue("3");
    invokeImpl = async () => {
      throw new Error("No active download found");
    };

    await expect(downloadManager.cancelDownload("3")).rejects.toThrow();
    expect(
      (
        downloadManager as unknown as { pendingDownloads: Map<string, unknown> }
      ).pendingDownloads.has("3"),
    ).toBe(false);
  });
});
