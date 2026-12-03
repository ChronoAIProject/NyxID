import type {
  PublicSkillTemplate,
  SkillTemplateCardData,
} from "@/schemas/skill-template-catalog";

/** Slugs are UI keys. Only server catalog eligibility authorizes a first Start. */
export function skillTemplateSlug(value: unknown): string | undefined {
  return typeof value === "string" && /^[a-z0-9][a-z0-9-]{1,63}$/.test(value)
    ? value
    : undefined;
}

export interface SkillTemplate {
  readonly slug: string;
  readonly kind: "skill" | "skillset";
  readonly category: PublicSkillTemplate["category"];
  readonly featured: boolean;
  readonly rank: number;
  readonly bindingRevision?: number;
  readonly freshness?: "fresh" | "stale";
  readonly title: () => string;
  readonly description: () => string;
  readonly inputs: () => readonly (readonly [string, string])[];
  readonly output: () => string;
}
export type SkillTemplateIdentity = Pick<SkillTemplate, "slug" | "title">;

export function localizeSkillTemplate(
  card: PublicSkillTemplate | SkillTemplateCardData,
  language?: string,
): SkillTemplate {
  const locale =
    language === "zh-TW" || language === "zh-HK"
      ? "zh-TW"
      : language?.startsWith("zh")
        ? "zh-CN"
        : "en";
  const text = (card.locales[locale] ?? card.locales.en)!;
  const promises =
    "binding_revision" in card
      ? (card.locales[locale] ?? card.locales.en)!
      : undefined;
  return {
    slug: card.slug,
    kind: card.kind,
    category: card.category,
    featured: card.featured,
    rank: card.rank,
    ...("binding_revision" in card
      ? { bindingRevision: card.binding_revision, freshness: card.freshness }
      : {}),
    title: () => text.title,
    description: () => text.summary,
    inputs: () =>
      promises?.inputs.map(({ label, help }) => [label, help] as const) ?? [],
    output: () => promises?.output ?? "",
  };
}
export function isSkillsetTemplate(
  template: SkillTemplate | undefined,
): boolean {
  return template?.kind === "skillset";
}
export function findSkillTemplate(
  templates: readonly SkillTemplate[] | undefined,
  slug: unknown,
): SkillTemplate | undefined {
  return templates?.find((template) => template.slug === slug);
}
export function parseSkillGallerySearch(search: Record<string, unknown>): {
  skill?: string;
  code?: string;
} {
  const skill = skillTemplateSlug(search.skill);
  const code = search.code;
  return {
    ...(skill ? { skill } : {}),
    ...(typeof code === "string" && code.length > 0 && code.length <= 64
      ? { code }
      : {}),
  };
}
