import { beforeEach, describe, expect, it, mock } from "bun:test";

type BackingStore = {
  get: (key: string) => Promise<string | undefined>;
  set: (key: string, value: string) => Promise<void>;
  delete: (key: string) => Promise<void>;
};

const memory = new Map<string, string>();
const memoryStore = (): BackingStore => ({
  get: async (k) => memory.get(k),
  set: async (k, v) => {
    memory.set(k, v);
  },
  delete: async (k) => {
    memory.delete(k);
  },
});
let getStoreImpl: () => Promise<BackingStore | null> = async () =>
  memoryStore();

// getItem only accepts blobs zustand can actually migrate, so fixtures have to
// carry a numeric version.
const blobAt = (version: number): string =>
  JSON.stringify({ state: { gamePath: `/games/v${version}` }, version });

mock.module("@tauri-apps/plugin-store", () => ({
  getStore: () => getStoreImpl(),
}));

type InvokeCall = { cmd: string; args?: Record<string, unknown> };
const invoked: InvokeCall[] = [];
let invokeImpl: (call: InvokeCall) => Promise<void> = async () => {};

mock.module("@tauri-apps/api/core", () => ({
  invoke: (cmd: string, args?: Record<string, unknown>) => {
    invoked.push({ cmd, args });
    return invokeImpl({ cmd, args });
  },
}));

mock.module("@/lib/logger", () => {
  const noop = () => undefined;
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
});

const storageModule = await import("./storage");
const storage = storageModule.default;
const { LATEST_VERSION } = await import("./migrate");

describe("storage write gate", () => {
  beforeEach(() => {
    memory.clear();
    invoked.length = 0;
    invokeImpl = async () => {};
    storageModule.__resetForTests();
    // Reset the getStore mock to the in-memory backend.
    getStoreImpl = async () => memoryStore();
  });

  it("drops setItem before any getItem has completed", async () => {
    await storage.setItem("local-config", JSON.stringify({ ghost: true }));
    expect(memory.has("local-config")).toBe(false);
  });

  it("drops removeItem before any getItem has completed", async () => {
    memory.set("local-config", "preexisting");
    await storage.removeItem("local-config");
    expect(memory.get("local-config")).toBe("preexisting");
  });

  it("allows setItem after a successful getItem flips the gate", async () => {
    memory.set("local-config", blobAt(1));
    await storage.getItem("local-config");
    await storage.setItem("local-config", blobAt(2));
    expect(memory.get("local-config")).toBe(blobAt(2));
  });

  it("storageReady resolves with ok=true after a successful read", async () => {
    memory.set("local-config", blobAt(1));
    await storage.getItem("local-config");
    const status = await storageModule.storageReady();
    expect(status.ok).toBe(true);
  });

  it("markStorageReady flips the gate without a getItem call", async () => {
    storageModule.markStorageReady();
    await storage.setItem("local-config", "from-mark");
    expect(memory.get("local-config")).toBe("from-mark");
    const status = await storageModule.storageReady();
    expect(status.ok).toBe(true);
  });

  it("returns null and keeps gate closed when getItem fails permanently", async () => {
    let callCount = 0;
    getStoreImpl = async () => {
      callCount++;
      throw new Error("tauri plugin not ready");
    };

    const result = await storage.getItem("local-config");
    expect(result).toBe(null);
    // 1 initial + 3 retries = 4 attempts.
    expect(callCount).toBe(4);

    // Subsequent setItem must be dropped to avoid clobbering the on-disk state.
    memory.set("local-config", "preexisting");
    await storage.setItem("local-config", "should-be-dropped");
    expect(memory.get("local-config")).toBe("preexisting");

    const status = await storageModule.storageReady();
    expect(status.ok).toBe(false);
    expect(status.reason).toContain("tauri plugin not ready");
  });

  it("retries getItem and succeeds on the 3rd attempt", async () => {
    let callCount = 0;
    getStoreImpl = async () => {
      callCount++;
      if (callCount < 3) {
        throw new Error("transient");
      }
      return {
        get: async () => blobAt(3),
        set: async () => {},
        delete: async () => {},
      };
    };

    const result = await storage.getItem("local-config");
    expect(result).toBe(blobAt(3));
    expect(callCount).toBe(3);
    const status = await storageModule.storageReady();
    expect(status.ok).toBe(true);
  });

  it("keeps the gate closed across the whole app hydrate sequence", async () => {
    // Regression: app.tsx used to call markStorageReady() from a `finally`
    // around persist.rehydrate(), reopening the gate after a permanent read
    // failure so the next save overwrote the user's library with defaults.
    memory.set("local-config", "preexisting");
    getStoreImpl = async () => {
      throw new Error("store unavailable");
    };

    // zustand's rehydrate() reads through getItem, then app.tsx awaits the latch.
    await storage.getItem("local-config");
    const status = await storageModule.storageReady();
    expect(status.ok).toBe(false);

    // Even once the plugin recovers, writes stay dropped for the session.
    getStoreImpl = async () => memoryStore();
    await storage.setItem("local-config", JSON.stringify({ state: {} }));
    expect(memory.get("local-config")).toBe("preexisting");
  });

  it("treats a null store as an error, retries, then fails closed", async () => {
    let callCount = 0;
    getStoreImpl = async () => {
      callCount++;
      return null;
    };
    memory.set("local-config", "preexisting");

    const result = await storage.getItem("local-config");
    expect(result).toBe(null);
    // 1 initial + 3 retries; a null store must not short-circuit as "no data".
    expect(callCount).toBe(4);

    const status = await storageModule.storageReady();
    expect(status.ok).toBe(false);
    expect(status.reason).toContain("is not loaded");

    await storage.setItem("local-config", "should-be-dropped");
    expect(memory.get("local-config")).toBe("preexisting");
  });

  it("drops setItem when the store is not loaded even with the gate open", async () => {
    storageModule.markStorageReady();
    memory.set("local-config", "preexisting");
    getStoreImpl = async () => null;

    await storage.setItem("local-config", "should-not-be-written");
    expect(memory.get("local-config")).toBe("preexisting");
  });

  it("fails closed when the persisted blob has no numeric version", async () => {
    // zustand would skip migrate() and merge this raw state, then save the
    // unmigrated shape back over the user's data.
    const corrupt = JSON.stringify({ state: { gamePath: "/games" } });
    memory.set("local-config", corrupt);

    const result = await storage.getItem("local-config");
    expect(result).toBe(null);

    const status = await storageModule.storageReady();
    expect(status.ok).toBe(false);
    expect(status.kind).toBe("corrupt");
    expect(status.reason).toContain("expected a number");

    await storage.setItem("local-config", blobAt(24));
    expect(memory.get("local-config")).toBe(corrupt);
  });

  it("fails closed when the persisted blob is not valid JSON", async () => {
    memory.set("local-config", "{truncated");

    expect(await storage.getItem("local-config")).toBe(null);
    const status = await storageModule.storageReady();
    expect(status.ok).toBe(false);
    expect(status.kind).toBe("corrupt");

    await storage.setItem("local-config", blobAt(24));
    expect(memory.get("local-config")).toBe("{truncated");
  });

  it("treats a missing key as a clean first run, not corruption", async () => {
    expect(await storage.getItem("local-config")).toBe(null);
    const status = await storageModule.storageReady();
    expect(status.ok).toBe(true);
  });

  it("backs up the blob before an outdated version gets migrated", async () => {
    const outdated = blobAt(LATEST_VERSION - 1);
    memory.set("local-config", outdated);

    expect(await storage.getItem("local-config")).toBe(outdated);
    expect(invoked).toEqual([
      { cmd: "backup_local_config", args: { content: outdated } },
    ]);
  });

  it("prunes the backup when the blob is already at the current version", async () => {
    memory.set("local-config", blobAt(LATEST_VERSION));

    await storage.getItem("local-config");
    expect(invoked).toEqual([
      { cmd: "prune_local_config_backup", args: undefined },
    ]);
  });

  it("does not back up a corrupt or missing blob", async () => {
    memory.set("local-config", JSON.stringify({ state: {} }));
    await storage.getItem("local-config");

    storageModule.__resetForTests();
    memory.clear();
    await storage.getItem("local-config");

    expect(invoked).toEqual([]);
  });

  it("hydrates normally when the backup command fails", async () => {
    const outdated = blobAt(LATEST_VERSION - 1);
    memory.set("local-config", outdated);
    invokeImpl = async () => {
      throw new Error("disk full");
    };

    expect(await storage.getItem("local-config")).toBe(outdated);
    const status = await storageModule.storageReady();
    expect(status.ok).toBe(true);
  });

  it("propagates setItem failures to the logger but does not throw", async () => {
    storageModule.markStorageReady();
    getStoreImpl = async () => {
      throw new Error("write rejected");
    };
    await expect(
      storage.setItem("local-config", "data"),
    ).resolves.toBeUndefined();
  });
});
