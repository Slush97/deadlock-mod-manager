import { beforeEach, describe, expect, it, mock } from "bun:test";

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
mock.module("@/lib/plugins", () => ({
  getPlugins: () => [
    { manifest: { id: "themes" } },
    { manifest: { id: "background", disabledPlugins: ["themes"] } },
  ],
}));

const { usePersistedStore } = await import("..");

describe("plugin toggling", () => {
  beforeEach(() => {
    usePersistedStore.setState({ enabledPlugins: { themes: true } });
  });

  it("is exposed by a single action", () => {
    const state = usePersistedStore.getState() as Record<string, unknown>;
    expect(typeof state.setEnabledPlugin).toBe("function");
    expect(state.togglePlugin).toBeUndefined();
    expect(state.isPluginEnabled).toBeUndefined();
  });

  it("disables the plugins a newly enabled one declares incompatible", () => {
    usePersistedStore.getState().setEnabledPlugin("background", true);

    expect(usePersistedStore.getState().enabledPlugins).toEqual({
      themes: false,
      background: true,
    });
  });

  it("only clears the named plugin when disabling", () => {
    usePersistedStore.getState().setEnabledPlugin("themes", false);

    expect(usePersistedStore.getState().enabledPlugins).toEqual({
      themes: false,
    });
  });
});
