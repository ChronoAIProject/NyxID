import { Badge } from "@/components/ui/badge";
import { useUiTranslation } from "@/i18n/use-ui-translation";
import type { SkillTemplate } from "@/lib/assistant/skill-templates";
import type { TemplateOverview } from "@/schemas/skillset-templates";
import { SkillTemplateCard } from "./skill-template-card";

/** Live owner verification supplies the pin; catalog copy is presentation only. */
export function SkillTemplateOverview({
  data,
  card,
}: {
  readonly data: Extract<TemplateOverview, { kind: "skill" }>;
  readonly card?: SkillTemplate;
}) {
  const { t } = useUiTranslation();
  if (data.outline) {
    return (
      <div className="space-y-3">
        {data.description && (
          <p className="whitespace-pre-wrap type-body text-muted-foreground">
            {data.description}
          </p>
        )}
        <SkillTemplateCard
          name={data.template.title}
          version={data.reference.version}
          kind="skill"
          outline={data.outline}
          author={data.author}
          actions={false}
        />
      </div>
    );
  }
  return (
    <section
      aria-label={t("Skill overview")}
      className="max-w-2xl space-y-3 rounded-xl border border-hairline bg-card p-4 sm:p-5"
    >
      <div className="flex flex-wrap items-center justify-between gap-2">
        <h2 className="type-card-title">{data.template.title}</h2>
        <Badge variant="secondary">
          {t("Ornn skill · v{{version}}", { version: data.reference.version })}
        </Badge>
      </div>
      <p className="whitespace-pre-wrap type-body text-muted-foreground">
        {data.description}
      </p>
      {Boolean(card?.inputs().length) && (
        <div className="space-y-2">
          <h3 className="type-row-title">{t("Starting template")}</h3>
          <dl className="divide-y divide-hairline rounded-lg border border-hairline">
            {card?.inputs().map(([label, hint]) => (
              <div
                key={label}
                className="grid gap-x-4 gap-y-0.5 px-3 py-2 sm:grid-cols-[minmax(8rem,1fr)_3fr]"
              >
                <dt className="type-row-title">{label}</dt>
                <dd className="type-body text-muted-foreground">{hint}</dd>
              </div>
            ))}
          </dl>
        </div>
      )}
      {card?.output() && (
        <p className="type-body text-muted-foreground">
          <span className="mr-2 type-row-title text-foreground">
            {t("What you’ll get")}
          </span>
          {card.output()}
        </p>
      )}
      {data.author?.name && (
        <p className="type-secondary text-muted-foreground">
          {t("By {{name}}", { name: data.author.name })}
        </p>
      )}
    </section>
  );
}
