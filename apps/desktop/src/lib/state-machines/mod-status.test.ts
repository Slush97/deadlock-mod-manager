import { describe, expect, it, mock } from "bun:test";

const noop = () => {};
const loggerMock: Record<string, unknown> = {
  withMetadata: () => loggerMock,
  withError: () => loggerMock,
  warn: noop,
  error: noop,
  info: noop,
  debug: noop,
};

mock.module("@/lib/logger", () => ({
  createLogger: () => loggerMock,
  default: loggerMock,
}));
mock.module(new URL("../logger.ts", import.meta.url).href, () => ({
  createLogger: () => loggerMock,
  default: loggerMock,
}));

const { ModStatus } = await import("../../types/mods");
const { ModStatusStateMachine } = await import("./mod-status");

describe("ModStatusStateMachine", () => {
  it("allows the batch update sequence installed -> extracting -> installed", () => {
    expect(
      ModStatusStateMachine.validateTransition(
        ModStatus.Installed,
        ModStatus.Extracting,
      ).isOk(),
    ).toBe(true);
    expect(
      ModStatusStateMachine.validateTransition(
        ModStatus.Extracting,
        ModStatus.Installed,
      ).isOk(),
    ).toBe(true);
  });

  it("allows downloading -> installed", () => {
    expect(
      ModStatusStateMachine.validateTransition(
        ModStatus.Downloading,
        ModStatus.Installed,
      ).isOk(),
    ).toBe(true);
  });

  it("keeps rejecting transitions that were never valid", () => {
    const result = ModStatusStateMachine.validateTransition(
      ModStatus.Error,
      ModStatus.Installed,
    );
    expect(result.isErr()).toBe(true);
    if (result.isErr()) {
      expect(result.error.currentStatus).toBe(ModStatus.Error);
      expect(result.error.targetStatus).toBe(ModStatus.Installed);
    }
  });

  it("allows a transition from a status that is not in the table", () => {
    const legacyStatus = "legacyStatus" as ModStatus;
    expect(
      ModStatusStateMachine.validateTransition(
        legacyStatus,
        ModStatus.Downloaded,
      ).isOk(),
    ).toBe(true);
  });

  it("returns an empty transition list for an unknown status", () => {
    expect(
      ModStatusStateMachine.getValidTransitions("legacyStatus" as ModStatus),
    ).toEqual([]);
  });

  it("treats a no-op transition as valid", () => {
    expect(
      ModStatusStateMachine.validateTransition(
        ModStatus.Installed,
        ModStatus.Installed,
      ).isOk(),
    ).toBe(true);
  });
});
