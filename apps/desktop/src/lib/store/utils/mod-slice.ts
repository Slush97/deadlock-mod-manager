import logger from "@/lib/logger";
import type { LocalMod } from "@/types/mods";
import type { State } from "..";

export type ModSliceState = Pick<
  State,
  "localMods" | "profiles" | "activeProfileId"
>;

export const applyToModsAndActiveProfile = (
  state: ModSliceState,
  updateMods: (mods: LocalMod[]) => LocalMod[],
) => {
  const activeProfile = state.profiles[state.activeProfileId];

  return {
    localMods: updateMods(state.localMods),
    profiles: activeProfile
      ? {
          ...state.profiles,
          [state.activeProfileId]: {
            ...activeProfile,
            mods: updateMods(activeProfile.mods),
          },
        }
      : state.profiles,
  };
};

export const applyToModsAndAllProfiles = (
  state: ModSliceState,
  updateMods: (mods: LocalMod[]) => LocalMod[],
) => {
  return {
    localMods: updateMods(state.localMods),
    profiles: Object.fromEntries(
      Object.entries(state.profiles).map(([profileId, profile]) => [
        profileId,
        {
          ...profile,
          mods: updateMods(profile.mods),
        },
      ]),
    ),
  };
};

let lastCheckedLocalMods: LocalMod[] | null = null;
let lastCheckedProfileMods: LocalMod[] | null = null;

// Dev-only tripwire for the dual-copy discipline: the active profile's `mods`
// is supposed to be a mirror of `localMods`, and every drift between them has
// so far shown up as ghost entries after a profile switch. Memoising on the two
// array references keeps repeat calls free, so the structural compare only runs
// when one of the arrays was actually rewritten.
export const checkActiveProfileMirror = (
  state: ModSliceState,
  action: string,
): void => {
  const activeProfile = state.profiles[state.activeProfileId];
  if (!activeProfile) {
    return;
  }

  if (
    state.localMods === lastCheckedLocalMods &&
    activeProfile.mods === lastCheckedProfileMods
  ) {
    return;
  }

  lastCheckedLocalMods = state.localMods;
  lastCheckedProfileMods = activeProfile.mods;

  if (JSON.stringify(state.localMods) === JSON.stringify(activeProfile.mods)) {
    return;
  }

  logger
    .withMetadata({
      action,
      activeProfileId: state.activeProfileId,
      localModCount: state.localMods.length,
      profileModCount: activeProfile.mods.length,
    })
    .error("localMods diverged from the active profile's mods");
};
