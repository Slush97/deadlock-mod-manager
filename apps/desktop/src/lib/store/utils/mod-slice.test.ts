import { beforeEach, describe, expect, it, mock } from "bun:test";
import type { LocalMod } from "@/types/mods";
import { ModStatus } from "@/types/mods";
import type { ModProfile, ProfileId } from "@/types/profiles";

const errors: Record<string, unknown>[] = [];

const createLoggerMockExports = () => {
  const make = (
    metadata: Record<string, unknown>,
  ): Record<string, unknown> => ({
    withMetadata: (next: Record<string, unknown>) =>
      make({ ...metadata, ...next }),
    withError: () => make(metadata),
    warn: () => {},
    info: () => {},
    debug: () => {},
    trace: () => {},
    error: () => {
      errors.push(metadata);
    },
  });
  return { createLogger: () => make({}), default: make({}) };
};

mock.module("@/lib/logger", createLoggerMockExports);
mock.module(
  new URL("../../logger.ts", import.meta.url).href,
  createLoggerMockExports,
);

const { applyToModsAndActiveProfile, checkActiveProfileMirror } =
  await import("./mod-slice");

const profileId = (id: string) => id as unknown as ProfileId;

const makeMod = (remoteId: string, overrides: Partial<LocalMod> = {}) =>
  ({
    id: `mod_${remoteId}`,
    remoteId,
    name: `Mod ${remoteId}`,
    status: ModStatus.Downloaded,
    ...overrides,
  }) as LocalMod;

const makeState = (localMods: LocalMod[], profileMods: LocalMod[]) => ({
  localMods,
  activeProfileId: profileId("default"),
  profiles: {
    [profileId("default")]: {
      id: profileId("default"),
      name: "Default",
      createdAt: new Date(0).toISOString(),
      enabledMods: {},
      isDefault: true,
      folderName: null,
      mods: profileMods,
    } satisfies ModProfile,
  },
});

describe("checkActiveProfileMirror", () => {
  beforeEach(() => {
    errors.length = 0;
  });

  it("stays quiet when the active profile mirrors localMods", () => {
    const state = makeState([makeMod("1")], [makeMod("1")]);
    checkActiveProfileMirror(state, "test");
    expect(errors).toEqual([]);
  });

  it("reports drift between localMods and the active profile", () => {
    const state = makeState([makeMod("1")], [makeMod("1"), makeMod("2")]);
    checkActiveProfileMirror(state, "removeMod");

    expect(errors).toHaveLength(1);
    expect(errors[0].action).toBe("removeMod");
    expect(errors[0].localModCount).toBe(1);
    expect(errors[0].profileModCount).toBe(2);
  });

  it("stays quiet for state produced by applyToModsAndActiveProfile", () => {
    const state = makeState([makeMod("1")], [makeMod("1")]);
    const next = applyToModsAndActiveProfile(state, (mods) =>
      mods.map((mod) => ({ ...mod, status: ModStatus.Installed })),
    );

    checkActiveProfileMirror({ ...state, ...next }, "setModStatus");
    expect(errors).toEqual([]);
  });
});
