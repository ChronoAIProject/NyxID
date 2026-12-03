import { z } from "zod";
import { agentSkillSchema, attachedSkillsetSchema, skillAuthorSchema, skillOutlineSchema, skillPreviewSchema } from "./agent-skills";

export const skillsetReferenceSchema = attachedSkillsetSchema.extend({
  skillset_id: z.string().uuid(), digest: z.string().regex(/^[0-9a-f]{64}$/), instructions_sha256: z.string().regex(/^[0-9a-f]{64}$/),
});
export type SkillsetReference = z.infer<typeof skillsetReferenceSchema>;
const launchSchema = z.object({ conversation_id: z.string().regex(/^nyxa-[0-9a-f]{32}$/), state: z.enum(["queued", "running", "settled", "cancelled", "unavailable"]) });
const common = { binding_revision: z.number().int().positive().nullish(), template: z.object({ slug: z.string(), title: z.string() }), launch: launchSchema.nullish() };
export const skillsetOverviewSchema = z.object({
  ...common, kind: z.literal("skillset"), reference: skillsetReferenceSchema,
  description: z.string(), author: skillAuthorSchema.nullish().catch(null),
  instructions: z.string(), outline: skillOutlineSchema.nullable(), details: z.string(),
  members: z.array(z.object({ skill_id: z.string(), name: z.string(), version: z.string(), description: z.string().nullable() })),
  transitive_count: z.number().int().nonnegative(),
  attachment: z.object({ state: z.enum(["not_attached", "attached", "different_pin", "capacity_full"]), agent_id: z.string().nullable() }),
});
export const templateOverviewSchema = z.discriminatedUnion("kind", [
  skillsetOverviewSchema,
  skillPreviewSchema.extend({ ...common, kind: z.literal("skill"), reference: agentSkillSchema }),
]);
export type TemplateOverview = z.infer<typeof templateOverviewSchema>;
export type SkillsetOverviewData = z.infer<typeof skillsetOverviewSchema>;
