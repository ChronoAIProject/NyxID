import { z } from "zod";

export const templateSlugSchema = z.string().regex(/^[a-z0-9][a-z0-9-]{1,63}$/);
const category = z.enum([
  "research",
  "communications",
  "operations",
  "engineering",
]);
const publicText = z.object({ title: z.string(), summary: z.string() });
const cardText = publicText.extend({
  inputs: z.array(z.object({ label: z.string(), help: z.string() })).max(6),
  output: z.string(),
});
export const publicSkillTemplateSchema = z.object({
  slug: templateSlugSchema,
  kind: z.enum(["skill", "skillset"]),
  category,
  featured: z.boolean(),
  rank: z.number().int(),
  locales: z
    .record(z.string(), publicText)
    .refine((locales) => Boolean(locales.en)),
});
export const skillTemplateSchema = publicSkillTemplateSchema.extend({
  binding_revision: z.number().int().positive(),
  freshness: z.enum(["fresh", "stale"]),
  projection: z.object({
    name: z.string(),
    description: z.string(),
    outline_available: z.boolean(),
    overview: z.string().nullable(),
    needs: z.string().nullable(),
    produces: z.string().nullable(),
    member_count: z.number().int().nonnegative(),
    transitive_count: z.number().int().nonnegative(),
  }),
  locales: z
    .record(z.string(), cardText)
    .refine((locales) => Boolean(locales.en)),
});
export const publicSkillTemplatesSchema = z
  .array(publicSkillTemplateSchema)
  .max(64);
export const skillTemplatesSchema = z.array(skillTemplateSchema).max(64);
export type PublicSkillTemplate = z.infer<typeof publicSkillTemplateSchema>;
export type SkillTemplateCardData = z.infer<typeof skillTemplateSchema>;

const sourceSchema = z.discriminatedUnion("kind", [
  z.object({
    kind: z.literal("skill"),
    skill_id: z.string().uuid(),
    name: z.string(),
    version: z.string(),
    sha256: z.string(),
  }),
  z.object({
    kind: z.literal("skillset"),
    skillset_id: z.string().uuid(),
    name: z.string(),
    version: z.string(),
    digest: z.string(),
    instructions_sha256: z.string(),
    direct_member_ids: z.array(z.string()),
  }),
]);
const adminText = z.object({
  title: z.string(),
  summary: z.string().nullable(),
  inputs: z.array(z.object({ label: z.string(), help: z.string() })).nullable(),
  output: z.string().nullable(),
  override_reason: z.string().nullable(),
});
const curatedSchema = z.object({
  category,
  featured: z.boolean(),
  rank: z.number().int(),
  locales: z.record(z.string(), adminText),
});
const projectionSchema = z.object({
  name: z.string(),
  description: z.string(),
  source_origin: z.string(),
  source_digest: z.string(),
  publisher: z.object({ kind: z.string(), label: z.string().nullable() }),
  overview: z.string().nullable(),
  approach_steps: z.array(
    z.object({
      title: z.string(),
      text: z.string(),
      uses: z.string().nullable(),
      asks_you: z.boolean(),
    }),
  ),
  needs: z.string().nullable(),
  produces: z.string().nullable(),
  members: z.array(
    z.object({ skill_id: z.string(), name: z.string(), version: z.string() }),
  ),
  compatibility_issues: z.array(
    z.object({ code: z.string(), skill_id: z.string() }),
  ),
  advisory_tools: z.array(z.object({ tool: z.string(), skill_id: z.string() })),
  latest_version: z.string().nullable(),
  meta_hash: z.string(),
  verified_at: z.string(),
});
const reconcileSchema = z.object({
  mechanical: z.object({ state: z.string(), reason: z.string().optional() }),
  editorial: z.object({
    state: z.string(),
    parts: z.array(z.string()).optional(),
  }),
  drift_signals: z.array(z.record(z.string(), z.unknown())),
  last_error_code: z.string().nullable(),
  last_success_at: z.string().nullable(),
});
const revisionFields = {
  source: sourceSchema.nullable(),
  projection: projectionSchema.nullable(),
  curated: curatedSchema,
  review: z.object({ person_publisher_attested: z.boolean() }).nullish(),
  reconcile: reconcileSchema,
};
export const adminSkillTemplateSchema = z.object({
  ...revisionFields,
  id: z.string().uuid(),
  slug: templateSlugSchema,
  revision: z.number().int(),
  binding_revision: z.number().int(),
  status: z.enum(["draft", "published", "retired"]),
  staged: z.object(revisionFields).nullable(),
});
export const adminSkillTemplatesSchema = z.object({
  items: z.array(adminSkillTemplateSchema).max(64),
});
export const catalogSourcePreviewSchema = z.object({
  source: sourceSchema,
  projection: projectionSchema,
  field_diff: z.array(z.string()),
});
export type AdminSkillTemplate = z.infer<typeof adminSkillTemplateSchema>;
export type CatalogSourcePreview = z.infer<typeof catalogSourcePreviewSchema>;
export type CatalogCurated = z.infer<typeof curatedSchema>;
