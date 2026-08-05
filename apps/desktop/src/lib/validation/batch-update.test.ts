import { describe, expect, it } from "bun:test";
import { parseBatchUpdateResult } from "./batch-update";

const envelope = (installedMods: unknown[]) => ({
  backupName: "addons-2026-01-01",
  succeeded: ["1", "2"],
  failed: [["3", "download timed out"]],
  installedMods,
});

const entry = (modId: string) => ({
  modId,
  modName: `Mod ${modId}`,
  installedVpks: [`pak0${modId}_dir.vpk`],
});

describe("parseBatchUpdateResult", () => {
  it("keeps the readable entries when one is malformed", () => {
    const result = parseBatchUpdateResult(
      envelope([entry("1"), { modId: "2" }, entry("3")]),
    );

    expect(result.installedMods.map((mod) => mod.modId)).toEqual(["1", "3"]);
    expect(result.malformedInstalledMods).toBe(1);
    expect(result.succeeded).toEqual(["1", "2"]);
    expect(result.failed).toEqual([["3", "download timed out"]]);
  });

  it("reports no malformed entries for a clean result", () => {
    const result = parseBatchUpdateResult(envelope([entry("1")]));

    expect(result.installedMods).toHaveLength(1);
    expect(result.malformedInstalledMods).toBe(0);
  });

  it("keeps an optional file tree", () => {
    const result = parseBatchUpdateResult(
      envelope([
        {
          ...entry("1"),
          fileTree: {
            files: [
              {
                name: "a.vpk",
                path: "a.vpk",
                size: 1,
                is_selected: true,
                archive_name: "a.zip",
              },
            ],
            total_files: 1,
            has_multiple_files: false,
          },
        },
      ]),
    );

    expect(result.installedMods[0].fileTree?.files[0].name).toBe("a.vpk");
  });

  it("still throws when the envelope itself is unusable", () => {
    expect(() => parseBatchUpdateResult({ succeeded: ["1"] })).toThrow();
  });
});
