import { toast } from "sonner";
import { translateUi } from "@/i18n/use-ui-translation";
import type { skillUpdateSchema } from "@/schemas/agent-skills";
import type { z } from "zod";

export function showPreloadDrops(result: z.infer<typeof skillUpdateSchema>) {
  for (const drop of result.preload_drops ?? []) {
    const reason = drop.reason === "missing_file"
      ? translateUi("These files are missing from the new version and will no longer preload.")
      : drop.reason === "byte_limit"
        ? translateUi("Preloading is off for this skill because the files would exceed the agent’s 64 KiB limit.")
        : drop.reason === "missing_skill_md"
          ? translateUi("Preloading is off for this skill because SKILL.md is missing.")
          : translateUi("Preloading is off for this skill because the selected files could not be read as text.");
    toast.info(reason, { description: drop.paths.join(", "), duration: 10000 });
  }
}
