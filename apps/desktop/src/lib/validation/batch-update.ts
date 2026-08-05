import { z } from "zod";
import { profileModFileTreeSchema } from "@deadlock-mods/shared";

const InstalledModInfoSchema = z.object({
  modId: z.string(),
  modName: z.string(),
  installedVpks: z.array(z.string()),
  fileTree: profileModFileTreeSchema.optional(),
});

const BatchUpdateEnvelopeSchema = z.object({
  backupName: z.string(),
  succeeded: z.array(z.string()),
  failed: z.array(z.tuple([z.string(), z.string()])),
  installedMods: z.array(z.unknown()),
});

export type InstalledModInfo = z.infer<typeof InstalledModInfoSchema>;

export type BatchUpdateResult = Omit<
  z.infer<typeof BatchUpdateEnvelopeSchema>,
  "installedMods"
> & {
  installedMods: InstalledModInfo[];
  malformedInstalledMods: number;
};

// Each entry is validated on its own so a single mod the backend described
// badly costs that mod its store writeback instead of discarding the whole
// batch, which would leave every updated mod claiming its old files.
export const parseBatchUpdateResult = (raw: unknown): BatchUpdateResult => {
  const { installedMods, ...envelope } = BatchUpdateEnvelopeSchema.parse(raw);

  const parsed: InstalledModInfo[] = [];
  let malformedInstalledMods = 0;

  for (const entry of installedMods) {
    const result = InstalledModInfoSchema.safeParse(entry);
    if (result.success) {
      parsed.push(result.data);
    } else {
      malformedInstalledMods += 1;
    }
  }

  return { ...envelope, installedMods: parsed, malformedInstalledMods };
};
