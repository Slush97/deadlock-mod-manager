import logger from "@/lib/logger";
import type { LocalMod } from "@/types/mods";
import type { ModProfile, ProfileId } from "@/types/profiles";
import type { State } from "..";

export type ModSliceState = Pick<
  State,
  "localMods" | "profiles" | "activeProfileId"
>;

// The writers map over the whole array but only ever rebuild the mods they
// touch, so an untouched array can keep its identity and spare every profile
// that doesn't hold the mod a needless rewrite (and its subscribers a render).
const mapMods = (
  mods: LocalMod[],
  updateMods: (mods: LocalMod[]) => LocalMod[],
): LocalMod[] => {
  const next = updateMods(mods);
  return next.length === mods.length &&
    next.every((mod, index) => mod === mods[index])
    ? mods
    : next;
};

export const applyToModsAndActiveProfile = (
  state: ModSliceState,
  updateMods: (mods: LocalMod[]) => LocalMod[],
) => {
  const localMods = mapMods(state.localMods, updateMods);
  const activeProfile = state.profiles[state.activeProfileId];
  if (!activeProfile) {
    return { localMods, profiles: state.profiles };
  }

  const mods = mapMods(activeProfile.mods, updateMods);
  return {
    localMods,
    profiles:
      mods === activeProfile.mods
        ? state.profiles
        : {
            ...state.profiles,
            [state.activeProfileId]: { ...activeProfile, mods },
          },
  };
};

export const applyToModsAndAllProfiles = (
  state: ModSliceState,
  updateMods: (mods: LocalMod[]) => LocalMod[],
) => {
  const profiles = {} as Record<ProfileId, ModProfile>;
  let anyProfileChanged = false;

  for (const [profileId, profile] of Object.entries(state.profiles) as [
    ProfileId,
    ModProfile,
  ][]) {
    const mods = mapMods(profile.mods, updateMods);
    if (mods === profile.mods) {
      profiles[profileId] = profile;
      continue;
    }
    anyProfileChanged = true;
    profiles[profileId] = { ...profile, mods };
  }

  return {
    localMods: mapMods(state.localMods, updateMods),
    profiles: anyProfileChanged ? profiles : state.profiles,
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
