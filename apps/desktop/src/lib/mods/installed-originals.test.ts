import { describe, expect, it, mock } from "bun:test";
import type { LocalMod, ModFile, ModFileTree } from "@/types/mods";
import { ModStatus } from "@/types/mods";
import type { VpkManifestEntry } from "@/types/profiles";

interface LoggerMock {
  withMetadata: () => LoggerMock;
  withError: () => LoggerMock;
  warn: () => void;
  error: () => void;
  info: () => void;
  debug: () => void;
}

const noop = () => {};
const loggerMock: LoggerMock = {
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

const { applyInstalledSelection, deriveInstalledOriginalNames } =
  await import("./installed-originals");

const file = (name: string, isSelected: boolean): ModFile => ({
  name,
  path: name,
  size: 1,
  is_selected: isSelected,
  archive_name: "mod.zip",
});

const fileTree = (files: ModFile[]): ModFileTree => ({
  files,
  total_files: files.length,
  has_multiple_files: files.length > 1,
});

const localMod = (overrides: Partial<LocalMod> = {}): LocalMod =>
  ({
    remoteId: "123",
    name: "Cool Mod",
    status: ModStatus.Installed,
    ...overrides,
  }) as LocalMod;

const manifestEntry = (
  overrides: Partial<VpkManifestEntry> = {},
): VpkManifestEntry => ({
  enabled: true,
  currentVpks: [],
  disabledVpks: [],
  originalVpkNames: [],
  ...overrides,
});

describe("deriveInstalledOriginalNames", () => {
  it("prefers the manifest's original names over anything the store holds", () => {
    const names = deriveInstalledOriginalNames(
      localMod({
        installedVpks: ["pak01_dir.vpk"],
        installedFileTree: fileTree([
          file("a.vpk", true),
          file("b.vpk", false),
        ]),
      }),
      manifestEntry({ originalVpkNames: ["b.vpk"] }),
    );

    expect(names).toEqual(["b.vpk"]);
  });

  it("falls back to the selected entries of the installed file tree", () => {
    const names = deriveInstalledOriginalNames(
      localMod({
        installedFileTree: fileTree([
          file("a.vpk", true),
          file("b.vpk", false),
          file("c.vpk", true),
        ]),
      }),
      manifestEntry(),
    );

    expect(names).toEqual(["a.vpk", "c.vpk"]);
  });

  it("selects the only file of a single-VPK archive", () => {
    const names = deriveInstalledOriginalNames(
      localMod({ installedFileTree: fileTree([file("only.vpk", false)]) }),
    );

    expect(names).toEqual(["only.vpk"]);
  });

  it("selects every file when nothing recorded a selection", () => {
    const names = deriveInstalledOriginalNames(
      localMod({
        installedFileTree: fileTree([
          file("a.vpk", false),
          file("b.vpk", false),
        ]),
      }),
    );

    expect(names).toEqual(["a.vpk", "b.vpk"]);
  });

  it("returns nothing when the mod has no file tree at all", () => {
    expect(deriveInstalledOriginalNames(localMod())).toEqual([]);
  });

  it("never derives names from enabled pak file names", () => {
    const names = deriveInstalledOriginalNames(
      localMod({
        installedVpks: ["pak01_dir.vpk", "pak02_dir.vpk"],
        installedFileTree: fileTree([
          file("a.vpk", true),
          file("b.vpk", false),
        ]),
      }),
    );

    expect(names).toEqual(["a.vpk"]);
  });
});

describe("applyInstalledSelection", () => {
  it("marks exactly the recorded names as selected", () => {
    const applied = applyInstalledSelection(
      fileTree([file("a.vpk", true), file("b.vpk", true)]),
      ["b.vpk"],
    );

    expect(applied.files.map((f) => f.is_selected)).toEqual([false, true]);
  });

  it("selects everything when the recorded names match no file in the tree", () => {
    const applied = applyInstalledSelection(
      fileTree([file("renamed_a.vpk", false), file("renamed_b.vpk", false)]),
      ["a.vpk"],
    );

    expect(applied.files.map((f) => f.is_selected)).toEqual([true, true]);
  });

  it("leaves the source tree untouched", () => {
    const source = fileTree([file("a.vpk", true)]);
    applyInstalledSelection(source, ["b.vpk"]);

    expect(source.files[0].is_selected).toBe(true);
  });
});
