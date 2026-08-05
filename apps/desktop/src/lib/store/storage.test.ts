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

mock.module("@tauri-apps/plugin-store", () => ({
  getStore: () => getStoreImpl(),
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

describe("storage write gate", () => {
  beforeEach(() => {
    memory.clear();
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
    memory.set("local-config", "v1");
    await storage.getItem("local-config");
    await storage.setItem("local-config", "v2");
    expect(memory.get("local-config")).toBe("v2");
  });

  it("storageReady resolves with ok=true after a successful read", async () => {
    memory.set("local-config", "v1");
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
        get: async () => "v-from-retry",
        set: async () => {},
        delete: async () => {},
      };
    };

    const result = await storage.getItem("local-config");
    expect(result).toBe("v-from-retry");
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
