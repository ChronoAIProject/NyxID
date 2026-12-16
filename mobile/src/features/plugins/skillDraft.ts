import { z } from "zod";
import { skillPinSchema } from "./pluginSkillsTypes";

const draftBodySchema = z.object({
  schema_version: z.literal(1),
  kind: z.enum(["new", "improve", "none"]),
  name: z.string(),
  description: z.string(),
  skill_md: z.string(),
  files: z.array(z.object({ path: z.string(), content: z.string() })),
  base_skill: skillPinSchema.nullable(),
  rationale: z.string(),
  safety_notes: z.string(),
});
export const skillProposalSummarySchema = z.object({
  id: z.uuid(),
  agent_id: z.string(),
  status: z.string(),
  evidence_available: z.boolean().optional(),
  published_skill_id: z.string().nullish(),
  draft: z.object({ name: z.string(), kind: z.string().optional() }).nullish(),
});
export const skillProposalSchema = skillProposalSummarySchema.extend({
  revision: z.number().int().nonnegative(),
  draft: draftBodySchema.nullish(),
});
export const skillProposalsSchema = z.object({
  proposals: z.array(z.unknown()),
});
export const skillLearningAuthoritySchema = z.object({
  available: z.boolean(),
  can_maintain: z.boolean(),
  org_owned: z.boolean(),
});

export type SkillProposal = z.infer<typeof skillProposalSchema>;
export type SkillDraftBody = z.infer<typeof draftBodySchema>;
export type DraftBasePin = Pick<
  z.infer<typeof skillPinSchema>,
  "skill_id" | "version" | "sha256"
>;

export function sameDraftBase(
  pin: DraftBasePin,
  base: DraftBasePin | null | undefined,
) {
  return (
    pin.skill_id === base?.skill_id &&
    pin.version === base.version &&
    pin.sha256 === base.sha256
  );
}

export function canEditSkillDraft<
  T extends z.infer<typeof skillProposalSummarySchema>,
>(proposal: T): proposal is T & { draft: NonNullable<T["draft"]> } {
  return Boolean(
    proposal.draft &&
      proposal.draft.kind !== "none" &&
      proposal.evidence_available === true &&
      !proposal.published_skill_id &&
      (proposal.status === "pending" ||
        proposal.status === "publication_failed"),
  );
}

export const skillDraftDiagnosticSchema = z.object({
  field: z.string(),
  line: z.number().int().positive().optional(),
});

export function skillDraftFiles(draft: SkillDraftBody) {
  return [
    "SKILL.md",
    ...draft.files
      .map(({ path }) => path)
      .filter((path) => path !== "SKILL.md" && /\.(md|txt)$/.test(path)),
  ];
}

export function draftFileContent(
  draft: SkillDraftBody | null | undefined,
  path: string,
) {
  return path === "SKILL.md"
    ? draft?.skill_md
    : draft?.files.find((file) => file.path === path)?.content;
}

export function replaceDraftFile(
  draft: SkillDraftBody,
  path: string,
  content: string,
): SkillDraftBody {
  return path === "SKILL.md"
    ? { ...draft, skill_md: content }
    : {
        ...draft,
        files: draft.files.map((file) =>
          file.path === path ? { ...file, content } : file,
        ),
      };
}
