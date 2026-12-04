/** TEST DATA ONLY: API catalog cards, deliberately unrelated to production seed pins. */
import type { SkillTemplateCardData } from "@/schemas/skill-template-catalog";
import { localizeSkillTemplate } from "@/lib/assistant/skill-templates";
export const catalogCards: SkillTemplateCardData[] = [
  {
    slug: "fixture-research-workflow",
    kind: "skill",
    category: "research",
    featured: true,
    rank: 0,
    binding_revision: 7,
    freshness: "fresh",
    projection: {
      name: "fixture-review",
      description: "A complete source description",
      outline_available: false,
      overview: null,
      needs: "Source",
      produces: "Review",
      member_count: 0,
      transitive_count: 0,
    },
    locales: {
      en: {
        title: "Fixture research task",
        summary: "A complete source description",
        inputs: [{ label: "Source", help: "Provide test material" }],
        output: "A fixture review",
      },
      "zh-CN": {
        title: "合成研究任务",
        summary: "完整的来源说明",
        inputs: [{ label: "来源", help: "提供测试材料" }],
        output: "合成评审",
      },
    },
  },
  {
    slug: "fixture-operations-workflow",
    kind: "skillset",
    category: "operations",
    featured: false,
    rank: 1,
    binding_revision: 3,
    freshness: "stale",
    projection: {
      name: "fixture-operations",
      description: "A second source description",
      outline_available: true,
      overview: "Fixture overview",
      needs: "Export",
      produces: "Plan",
      member_count: 2,
      transitive_count: 1,
    },
    locales: {
      en: {
        title: "Fixture operations task",
        summary: "A second source description",
        inputs: [{ label: "Export", help: "Provide a test export" }],
        output: "A fixture plan",
      },
    },
  },
];
export const catalogTemplates = catalogCards.map((card) =>
  localizeSkillTemplate(card, "en"),
);
