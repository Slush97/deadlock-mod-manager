import { invoke } from "@tauri-apps/api/core";
import { getStore, type Store } from "@tauri-apps/plugin-store";
import type { StateStorage } from "zustand/middleware";
import logger from "@/lib/logger";
import { STORE_NAME } from "../constants";
import { isPlainObject } from "./merge";
import { LATEST_VERSION } from "./migrate";

const RETRY_DELAYS_MS: readonly number[] = [50, 150, 400];

export type StorageFailureKind = "read" | "corrupt";

export type StorageReadyStatus = {
  ok: boolean;
  kind?: StorageFailureKind;
  reason?: string;
};

let firstReadDone = false;
let storageReadyResolve: (status: StorageReadyStatus) => void = () => {};
let storageReadyPromise: Promise<StorageReadyStatus> =
  new Promise<StorageReadyStatus>((resolve) => {
    storageReadyResolve = resolve;
  });

// Returns the promise that resolves once the very first getItem settles.
// `ok: true` means the persisted state was loaded (or was missing entirely);
// `ok: false` means the read failed permanently (`kind: "read"`) or came back
// unusable (`kind: "corrupt"`) and the write gate stayed closed for this
// session, so subsequent setItem calls will no-op rather than clobber the
// on-disk blob with default state.
//
// Exposed as a function so tests (and dynamic re-imports) can observe the
// current latch even after `__resetForTests()` swaps it.
export const storageReady = (): Promise<StorageReadyStatus> =>
  storageReadyPromise;

// Idempotent. Callable from bootstrap to flip the write gate manually.
export const markStorageReady = (): void => {
  if (firstReadDone) return;
  firstReadDone = true;
  storageReadyResolve({ ok: true });
};

const sleep = (ms: number): Promise<void> =>
  new Promise((resolve) => setTimeout(resolve, ms));

// `getStore` resolves to null when the plugin has not loaded state.json yet.
// Optional-chaining through that null would report "store loaded, key absent"
// for what is really "store not loaded", flipping the write gate open on an
// unread store so the next save clobbers the on-disk blob with defaults. Raise
// it instead: getItem retries it, setItem/removeItem log and drop it.
const requireStore = async (): Promise<Store> => {
  const store = await getStore(STORE_NAME);
  if (!store) {
    throw new Error(`Store "${STORE_NAME}" is not loaded`);
  }
  return store;
};

const tryRead = async (key: string): Promise<string | null> => {
  let lastError: unknown;
  for (let attempt = 0; attempt <= RETRY_DELAYS_MS.length; attempt++) {
    try {
      const store = await requireStore();
      return (await store.get<string>(key)) ?? null;
    } catch (error) {
      lastError = error;
      const isLast = attempt === RETRY_DELAYS_MS.length;
      logger
        .withError(error)
        .withMetadata({ key, attempt, isLast })
        .warn("Persist getItem attempt failed");
      if (isLast) break;
      await sleep(RETRY_DELAYS_MS[attempt]);
    }
  }
  throw lastError;
};

type BlobInspection =
  | { ok: true; version: number }
  | { ok: false; reason: string };

// zustand only takes its version-mismatch branch when `typeof version` is
// "number"; anything else skips migrate() entirely and merges the raw persisted
// object into live state. So an unparseable or version-less blob would be
// grafted on unmigrated and then saved back in that shape. Inspect the string
// before zustand ever sees it and fail closed instead — no merge, gate stays
// shut, no auto-repair, because the on-disk blob is the user's only copy.
const inspectBlob = (raw: string): BlobInspection => {
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch (error) {
    const detail =
      error instanceof Error ? error.message : String(error ?? "unknown");
    return { ok: false, reason: `not valid JSON (${detail})` };
  }
  if (!isPlainObject(parsed)) {
    return { ok: false, reason: `expected an object, got ${typeof parsed}` };
  }
  if (typeof parsed.version !== "number") {
    return {
      ok: false,
      reason: `version is ${JSON.stringify(parsed.version) ?? "undefined"}, expected a number`,
    };
  }
  return { ok: true, version: parsed.version };
};

// Migrations rewrite the blob in place, so keep the last pre-migration copy
// around until we boot cleanly at the current version. Only the `local-config`
// string is sent — Rust writes `auth_token` into state.json outside zustand's
// flow, so copying that file could capture a torn save and would duplicate the
// secret. Fire-and-forget: a failed backup must never block hydration.
const syncPreMigrationBackup = (blob: string, version: number): void => {
  const request =
    version < LATEST_VERSION
      ? invoke("backup_local_config", { content: blob })
      : invoke("prune_local_config_backup");

  request.catch((error: unknown) => {
    logger
      .withError(error)
      .withMetadata({ version, latestVersion: LATEST_VERSION })
      .warn("Persist local-config backup maintenance failed");
  });
};

const storage: StateStorage = {
  getItem: async (key: string): Promise<string | null> => {
    let value: string | null;
    try {
      value = await tryRead(key);
    } catch (error) {
      // Permanent read failure: do NOT flip the gate. Leaving it closed means
      // subsequent setItem calls drop instead of clobbering the on-disk state
      // with whatever defaults the store has fallen back to. The app remains
      // usable in-memory; surfacing the failure is the App's responsibility
      // via the `storageReady` promise.
      const reason =
        error instanceof Error ? error.message : String(error ?? "unknown");
      storageReadyResolve({ ok: false, kind: "read", reason });
      logger
        .withError(error)
        .withMetadata({ key })
        .error(
          "Persist getItem failed permanently; write gate stays closed for this session",
        );
      return null;
    }

    if (value !== null) {
      const blob = inspectBlob(value);
      if (!blob.ok) {
        storageReadyResolve({
          ok: false,
          kind: "corrupt",
          reason: blob.reason,
        });
        logger
          .withMetadata({ key, reason: blob.reason })
          .error(
            "Persist getItem read a corrupt blob; write gate stays closed for this session",
          );
        return null;
      }
      syncPreMigrationBackup(value, blob.version);
    }

    markStorageReady();
    return value;
  },

  setItem: async (key: string, value: string): Promise<void> => {
    if (!firstReadDone) {
      logger
        .withMetadata({ key })
        .warn(
          "Dropping persist setItem: write gate closed (first read not complete)",
        );
      return;
    }
    try {
      const store = await requireStore();
      await store.set(key, value);
      await store.save();
    } catch (error) {
      logger
        .withError(error)
        .withMetadata({ key })
        .error("Persist setItem failed");
    }
  },

  removeItem: async (key: string): Promise<void> => {
    if (!firstReadDone) {
      logger
        .withMetadata({ key })
        .warn(
          "Dropping persist removeItem: write gate closed (first read not complete)",
        );
      return;
    }
    try {
      const store = await requireStore();
      await store.delete(key);
      await store.save();
    } catch (error) {
      logger
        .withError(error)
        .withMetadata({ key })
        .error("Persist removeItem failed");
    }
  },
};

export default storage;

// Test-only escape hatch. Resets module state between test cases so each test
// can exercise the write gate from a clean slate. Not exported from index.
export const __resetForTests = (): void => {
  firstReadDone = false;
  storageReadyPromise = new Promise<StorageReadyStatus>((resolve) => {
    storageReadyResolve = resolve;
  });
};
