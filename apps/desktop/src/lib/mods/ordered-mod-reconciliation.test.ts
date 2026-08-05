import { describe, expect, it } from "bun:test";
import type { LocalMod } from "@/types/mods";
import { reconcileOrderedMods } from "./ordered-mod-reconciliation";

const mod = (remoteId: string, name = `Mod ${remoteId}`) =>
  ({ id: `mod_${remoteId}`, remoteId, name }) as LocalMod;

const ids = (mods: LocalMod[]) => mods.map((m) => m.remoteId);

describe("reconcileOrderedMods", () => {
  it("keeps a drag the user already made", () => {
    const dragged = [mod("3"), mod("1"), mod("2")];

    expect(
      ids(reconcileOrderedMods(dragged, [mod("1"), mod("2"), mod("3")])),
    ).toEqual(["3", "1", "2"]);
  });

  it("drops mods that are no longer installed", () => {
    const dragged = [mod("3"), mod("1"), mod("2")];

    expect(ids(reconcileOrderedMods(dragged, [mod("1"), mod("3")]))).toEqual([
      "3",
      "1",
    ]);
  });

  it("adds a newly installed mod at the position the store gives it", () => {
    const dragged = [mod("3"), mod("1")];

    expect(
      ids(reconcileOrderedMods(dragged, [mod("1"), mod("new"), mod("3")])),
    ).toEqual(["3", "new", "1"]);
  });

  it("appends a mod the store put last", () => {
    const dragged = [mod("2"), mod("1")];

    expect(
      ids(reconcileOrderedMods(dragged, [mod("1"), mod("2"), mod("3")])),
    ).toEqual(["2", "1", "3"]);
  });

  it("refreshes the entries it keeps", () => {
    const dragged = [mod("1", "stale")];

    expect(reconcileOrderedMods(dragged, [mod("1", "fresh")])[0].name).toBe(
      "fresh",
    );
  });

  it("takes the whole list when the dialog has nothing yet", () => {
    expect(ids(reconcileOrderedMods([], [mod("1"), mod("2")]))).toEqual([
      "1",
      "2",
    ]);
  });
});
