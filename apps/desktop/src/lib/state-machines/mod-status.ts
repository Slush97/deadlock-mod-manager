import type { Result } from "neverthrow";
import { err, ok } from "neverthrow";
import { ModStatus } from "../../types/mods";
import logger from "../logger";

type StateTransitionError = {
  message: string;
  currentStatus: ModStatus;
  targetStatus: ModStatus;
};

// Deleting a mod is offered from every card regardless of what the mod is
// doing, so `Removing` has to be reachable from every state — including the
// terminal-looking failures, whose leftover files are exactly what the purge is
// there to clear.
const VALID_TRANSITIONS: Record<ModStatus, ModStatus[]> = {
  [ModStatus.Downloading]: [
    ModStatus.Extracting,
    ModStatus.Downloaded,
    ModStatus.Installed,
    ModStatus.FailedToDownload,
    ModStatus.Paused,
    ModStatus.Removing,
  ],
  [ModStatus.Extracting]: [
    ModStatus.Downloaded,
    ModStatus.Installed,
    ModStatus.FailedToDownload,
    ModStatus.Removing,
  ],
  [ModStatus.Paused]: [
    ModStatus.Downloading,
    ModStatus.FailedToDownload,
    ModStatus.Removing,
  ],
  [ModStatus.Downloaded]: [
    ModStatus.Installing,
    ModStatus.Removing,
    ModStatus.Installed,
  ],
  [ModStatus.Installing]: [
    ModStatus.Installed,
    ModStatus.FailedToInstall,
    ModStatus.Downloaded,
    ModStatus.Removing,
  ],
  [ModStatus.Installed]: [
    ModStatus.Downloading,
    ModStatus.Extracting,
    ModStatus.Removing,
    ModStatus.Downloaded,
  ],
  [ModStatus.Removing]: [ModStatus.Removed, ModStatus.FailedToRemove],
  [ModStatus.Removed]: [ModStatus.Error],
  [ModStatus.FailedToInstall]: [
    ModStatus.Downloaded,
    ModStatus.Removing,
    ModStatus.Error,
  ],
  [ModStatus.FailedToDownload]: [
    ModStatus.Error,
    ModStatus.Downloading,
    ModStatus.Removing,
  ],
  [ModStatus.FailedToRemove]: [
    ModStatus.Installed,
    ModStatus.Downloaded,
    ModStatus.Removing,
    ModStatus.Error,
  ],
  [ModStatus.Error]: [ModStatus.Removing],
};

/**
 * Document Status State Machine - manages valid transitions between document statuses
 */
export class ModStatusStateMachine {
  /**
   * Validates if a transition from the current status to the target status is allowed
   *
   * @param currentStatus - The current status of the document
   * @param targetStatus - The desired target status
   * @returns Result containing success or error with details
   */
  static validateTransition(
    currentStatus: ModStatus,
    targetStatus: ModStatus,
  ): Result<true, StateTransitionError> {
    // If status is not changing, it's always valid
    if (currentStatus === targetStatus) {
      logger
        .withMetadata({ currentStatus, targetStatus })
        .debug("Status is not changing");
      return ok(true);
    }

    // Persisted state can carry a status written by an older build that is no
    // longer in the enum, so the lookup can miss. Allow the transition instead
    // of throwing on `undefined.includes`, which would strand the mod forever.
    const allowedTransitions = VALID_TRANSITIONS[currentStatus] as
      | ModStatus[]
      | undefined;

    if (!allowedTransitions) {
      logger
        .withMetadata({ currentStatus, targetStatus })
        .warn("Unknown current status, allowing transition");
      return ok(true);
    }

    if (!allowedTransitions.includes(targetStatus)) {
      logger
        .withMetadata({ currentStatus, targetStatus })
        .debug("Transition is not allowed");
      return err({
        message: `Cannot transition from ${currentStatus} to ${targetStatus}`,
        currentStatus,
        targetStatus,
      });
    }

    logger
      .withMetadata({ currentStatus, targetStatus })
      .debug("Transition is allowed");
    return ok(true);
  }

  /**
   * Get all valid target statuses for a given current status
   *
   * @param currentStatus - The current status of the document
   * @returns Array of valid target statuses
   */
  static getValidTransitions(currentStatus: ModStatus): ModStatus[] {
    return (VALID_TRANSITIONS[currentStatus] as ModStatus[] | undefined) ?? [];
  }
}
