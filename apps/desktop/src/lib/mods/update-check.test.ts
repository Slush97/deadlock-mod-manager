import { describe, expect, it } from "bun:test";
import { type LocalMod, ModStatus } from "@/types/mods";
import { buildUpdateCheckPayload } from "./update-check";

const makeMod = (remoteId: string, overrides: Partial<LocalMod> = {}) =>
  ({
    id: `mod_${remoteId}`,
    remoteId,
    name: `Mod ${remoteId}`,
    status: ModStatus.Installed,
    downloadedAt: new Date("2026-01-01T00:00:00.000Z"),
    ...overrides,
  }) as LocalMod;

describe("buildUpdateCheckPayload", () => {
  it("skips mods added from disk", () => {
    const payload = buildUpdateCheckPayload([
      makeMod("local-4f9d"),
      makeMod("1234"),
    ]);

    expect(payload.map((entry) => entry.remoteId)).toEqual(["1234"]);
  });

  it("keeps mods whose remote url scheme looks local", () => {
    const payload = buildUpdateCheckPayload([
      makeMod("1234", { remoteUrl: "local://mods/1234" }),
    ]);

    expect(payload.map((entry) => entry.remoteId)).toEqual(["1234"]);
  });

  it("skips mods that are not installed", () => {
    const payload = buildUpdateCheckPayload([
      makeMod("1234", { status: ModStatus.Downloaded }),
    ]);

    expect(payload).toEqual([]);
  });

  it("sends the epoch when downloadedAt is unknown", () => {
    const payload = buildUpdateCheckPayload([
      makeMod("1234", {
        downloadedAt: undefined,
        createdAt: new Date("2026-05-05T00:00:00.000Z"),
      }),
    ]);

    expect(payload[0].installedAt).toBe("1970-01-01T00:00:00.000Z");
  });

  it("sends installedAt as an ISO string", () => {
    const payload = buildUpdateCheckPayload([makeMod("1234")]);

    expect(payload[0].installedAt).toBe("2026-01-01T00:00:00.000Z");
  });
});
