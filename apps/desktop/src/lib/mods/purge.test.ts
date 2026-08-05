import { beforeEach, describe, expect, it, mock } from "bun:test";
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

mock.module("@/lib/logger", createLoggerMockExports);
mock.module("@tauri-apps/api/core", () => ({
  invoke: (name: string, args: InvokeArgs) => {
    invokeCalls.push({ name, args });
    return invokeImpl(name, args);
  },
}));

const { ModStatus } = await import("@/types/mods");
const { isPurgeComplete, purgeMod, purgeMods } = await import("./purge");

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
  invokeImpl = async () => completeReport();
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
