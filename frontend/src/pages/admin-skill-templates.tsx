import { useState } from "react";
import { z } from "zod";
import { zodResolver } from "@hookform/resolvers/zod";
import { PageHeader } from "@/components/shared/page-header";
import { ErrorBanner } from "@/components/shared/error-banner";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Form, FormSubmitErrors, useAppForm } from "@/components/ui/form";
import {
  useAdminSkillTemplates,
  useCatalogSourcePreview,
  useCatalogWrite,
} from "@/hooks/use-admin-skill-templates";
import {
  templateSlugSchema,
  type AdminSkillTemplate,
  type CatalogCurated,
  type CatalogSourcePreview,
} from "@/schemas/skill-template-catalog";
import { useUiTranslation } from "@/i18n/use-ui-translation";

const locales = ["en", "zh-CN", "zh-TW"] as const;
const localeEdit = z.object({
  title: z.string().max(80),
  summary: z.string().max(400),
  inputs: z.string(),
  output: z.string().max(200),
  override_reason: z.string().max(200),
});
const editSchema = z.object({
  slug: templateSlugSchema,
  kind: z.enum(["skill", "skillset"]),
  id: z.string(),
  version: z.string(),
  clearSource: z.boolean(),
  category: z.enum(["research", "communications", "operations", "engineering"]),
  rank: z.number().int(),
  featured: z.boolean(),
  locales: z.object({
    en: localeEdit,
    "zh-CN": localeEdit,
    "zh-TW": localeEdit,
  }),
  review: z.boolean(),
  sourceReview: z.boolean(),
  metaReview: z.boolean(),
  curatedReview: z.boolean(),
  cnReview: z.boolean(),
  twReview: z.boolean(),
  attested: z.boolean(),
  note: z.string().max(500),
});
type Edit = z.infer<typeof editSchema>;
const areaClass =
  "min-h-20 w-full rounded-lg border border-input bg-background px-3 py-2 type-body";

export function AdminSkillTemplatesPage() {
  const { t } = useUiTranslation();
  const current = useAdminSkillTemplates();
  const reconcile = useCatalogWrite();
  const [selected, setSelected] = useState<string>();
  const row = current.data?.items.find((entry) => entry.slug === selected);
  return (
    <div className="space-y-6">
      <PageHeader
        title={t("Learn catalog")}
        description={t(
          "Bind each template to a public Ornn skill or skillset, review its promises, then publish.",
        )}
      />
      <div className="flex flex-wrap gap-3">
        <Button onClick={() => setSelected(undefined)}>
          {t("New template")}
        </Button>
        <Button
          variant="outline"
          disabled={reconcile.isPending}
          onClick={() =>
            reconcile.mutate({ action: "reconcile", body: { slug: null } })
          }
        >
          {t("Reconcile all")}
        </Button>
      </div>
      {current.isPending ? (
        <p role="status">{t("Loading templates…")}</p>
      ) : current.error ? (
        <ErrorBanner
          message={current.error.message}
          onRetry={() => void current.refetch()}
        />
      ) : (
        <>
          <ul className="grid gap-2 sm:grid-cols-2 lg:grid-cols-3">
            {current.data?.items.map((entry) => (
              <li key={entry.slug}>
                <button
                  type="button"
                  aria-pressed={selected === entry.slug}
                  className="w-full space-y-1 rounded-lg border border-hairline p-3 text-left hover:bg-overlay"
                  onClick={() => setSelected(entry.slug)}
                >
                  <span className="block type-row-title">
                    {entry.curated.locales.en?.title ?? entry.slug}
                  </span>
                  <span className="block break-all type-secondary text-muted-foreground">
                    {entry.slug}
                  </span>
                  <span className="block type-secondary text-text-tertiary">
                    {entry.status} · {entry.reconcile.mechanical.state} ·{" "}
                    {entry.reconcile.editorial.state}
                    {entry.staged ? ` · ${t("Staged changes")}` : ""}
                  </span>
                </button>
              </li>
            ))}
          </ul>
          <CatalogEditor
            key={`${row?.slug ?? "new"}:${row?.revision ?? 0}`}
            entry={row}
            reload={() => void current.refetch()}
          />
        </>
      )}
      {reconcile.error && <ErrorBanner message={reconcile.error.message} />}
    </div>
  );
}

function CatalogEditor({
  entry,
  reload,
}: {
  readonly entry?: AdminSkillTemplate;
  readonly reload: () => void;
}) {
  const { t } = useUiTranslation();
  const working = entry?.staged ?? entry;
  const source = working?.source;
  const preview = useCatalogSourcePreview();
  const write = useCatalogWrite();
  const form = useAppForm<Edit>({
    resolver: zodResolver(editSchema),
    mode: "onChange",
    defaultValues: {
      slug: entry?.slug ?? "",
      kind: source?.kind ?? "skill",
      id: source
        ? source.kind === "skill"
          ? source.skill_id
          : source.skillset_id
        : "",
      version: source?.version ?? "",
      clearSource: false,
      category: working?.curated.category ?? "research",
      rank: working?.curated.rank ?? 0,
      featured: working?.curated.featured ?? false,
      locales: Object.fromEntries(
        locales.map((locale) => {
          const text = working?.curated.locales[locale];
          return [
            locale,
            {
              title: text?.title ?? "",
              summary: text?.summary ?? "",
              inputs:
                text?.inputs
                  ?.map(({ label, help }) => `${label} | ${help}`)
                  .join("\n") ?? "",
              output: text?.output ?? "",
              override_reason: text?.override_reason ?? "",
            },
          ];
        }),
      ) as Edit["locales"],
      review: false,
      sourceReview: false,
      metaReview: false,
      curatedReview: false,
      cnReview: false,
      twReview: false,
      attested: working?.review?.person_publisher_attested ?? false,
      note: "",
    },
  });
  const kind = form.watch("kind");
  const clearSource = form.watch("clearSource");
  const reviewing = form.watch("review");
  const conflict = (write.error as { status?: number } | null)?.status === 409;
  const matchingPreview =
    preview.variables?.slug === form.watch("slug") &&
    preview.variables?.kind === kind &&
    preview.variables?.id === form.watch("id") &&
    preview.variables?.version === form.watch("version")
      ? preview.data
      : undefined;
  const projection = matchingPreview?.projection ?? working?.projection;
  const save = (values: Edit) => {
    const text = Object.fromEntries(
      locales.flatMap((locale) => {
        const value = values.locales[locale];
        if (locale !== "en" && !value.title.trim()) return [];
        const useSource = locale === "en" && kind === "skillset";
        return [
          [
            locale,
            {
              title: value.title,
              summary: useSource ? null : value.summary || null,
              inputs:
                useSource || !value.inputs.trim()
                  ? null
                  : value.inputs
                      .split("\n")
                      .filter((line) => line.trim())
                      .map((line) => {
                        const separator = line.indexOf("|");
                        return {
                          label: (separator < 0
                            ? line
                            : line.slice(0, separator)
                          ).trim(),
                          help:
                            separator < 0
                              ? ""
                              : line.slice(separator + 1).trim(),
                        };
                      }),
              output: useSource ? null : value.output || null,
              override_reason: value.override_reason || null,
            },
          ],
        ];
      }),
    ) as CatalogCurated["locales"];
    const parts = [
      values.sourceReview && "source",
      values.metaReview && "meta",
      values.curatedReview && "curated",
      values.cnReview && "locale:zh-CN",
      values.twReview && "locale:zh-TW",
    ].filter(Boolean);
    write.mutate({
      slug: values.slug,
      action: "set",
      body: {
        expected_revision: entry?.revision ?? 0,
        ...(values.clearSource
          ? { source: null, unbound_reason: "planned_set_unpublished" }
          : values.id
            ? { source: { kind, id: values.id, version: values.version } }
            : {}),
        curated: {
          category: values.category,
          featured: values.featured,
          rank: values.rank,
          locales: text,
        },
        ...(values.review
          ? {
              review: {
                parts,
                suitability_note: values.note,
                person_publisher_attested: values.attested,
              },
            }
          : {}),
      },
    });
  };
  return (
    <Form {...form}>
      <form
        className="space-y-6 rounded-xl border border-hairline p-4 sm:p-6"
        onSubmit={form.handleSubmit(save)}
      >
        <div className="grid gap-6 lg:grid-cols-2">
          <div className="space-y-4">
            <h2 className="type-section-heading">{t("Source binding")}</h2>
            {entry?.staged && (
              <p role="status" className="type-body text-muted-foreground">
                {t("Staged changes are hidden until published.")}
              </p>
            )}
            <Label className="block space-y-1">
              {t("Slug")}
              <Input {...form.register("slug")} readOnly={Boolean(entry)} />
            </Label>
            <Label className="block space-y-1">
              {t("Kind")}
              <select
                className="min-h-control w-full rounded-lg border border-input bg-background px-3"
                {...form.register("kind")}
              >
                <option value="skill">{t("Skill")}</option>
                <option value="skillset">{t("Skillset")}</option>
              </select>
            </Label>
            <Label className="flex items-center gap-2">
              <input type="checkbox" {...form.register("clearSource")} />
              {t("Clear source binding")}
            </Label>
            <Label className="block space-y-1">
              {t("Ornn ID or skill name")}
              <Input {...form.register("id")} disabled={clearSource} />
            </Label>
            <Label className="block space-y-1">
              {t("Pinned version")}
              <Input {...form.register("version")} disabled={clearSource} />
            </Label>
            <Button
              type="button"
              variant="outline"
              disabled={
                preview.isPending ||
                clearSource ||
                !form.watch("id") ||
                !form.watch("version") ||
                !templateSlugSchema.safeParse(form.watch("slug")).success
              }
              onClick={() =>
                preview.mutate({
                  slug: form.getValues("slug"),
                  kind,
                  id: form.getValues("id"),
                  version: form.getValues("version"),
                })
              }
            >
              {t("Preview source")}
            </Button>
            {preview.error && <ErrorBanner message={preview.error.message} />}
            <Label className="block space-y-1">
              {t("Category")}
              <select
                className="min-h-control w-full rounded-lg border border-input bg-background px-3"
                {...form.register("category")}
              >
                <option value="research">{t("Research")}</option>
                <option value="communications">{t("Communications")}</option>
                <option value="operations">{t("Operations")}</option>
                <option value="engineering">{t("Engineering")}</option>
              </select>
            </Label>
            <Label className="block space-y-1">
              {t("Rank")}
              <Input
                type="number"
                {...form.register("rank", { valueAsNumber: true })}
              />
            </Label>
            <Label className="flex items-center gap-2">
              <input type="checkbox" {...form.register("featured")} />
              {t("Featured template")}
            </Label>
            {locales.map((locale) => (
              <fieldset
                key={locale}
                className="space-y-3 rounded-lg border border-hairline p-3"
              >
                <Label asChild className="px-1">
                  <legend>{locale}</legend>
                </Label>
                <Label className="block space-y-1">
                  {t("Title")}
                  <Input
                    maxLength={80}
                    {...form.register(`locales.${locale}.title`)}
                  />
                </Label>
                <Label className="block space-y-1">
                  {t("Summary override")}
                  <textarea
                    className={areaClass}
                    maxLength={400}
                    disabled={locale === "en" && kind === "skillset"}
                    {...form.register(`locales.${locale}.summary`)}
                  />
                </Label>
                <Label className="block space-y-1">
                  {t("Inputs: one label | help per line")}
                  <textarea
                    className={areaClass}
                    disabled={locale === "en" && kind === "skillset"}
                    {...form.register(`locales.${locale}.inputs`)}
                  />
                </Label>
                <Label className="block space-y-1">
                  {t("Output override")}
                  <Input
                    maxLength={200}
                    disabled={locale === "en" && kind === "skillset"}
                    {...form.register(`locales.${locale}.output`)}
                  />
                </Label>
                <Label className="block space-y-1">
                  {t("Override reason")}
                  <Input
                    maxLength={200}
                    {...form.register(`locales.${locale}.override_reason`)}
                  />
                </Label>
              </fieldset>
            ))}
          </div>
          <div className="min-w-0 space-y-4">
            <h2 className="type-section-heading">
              {t("Verified source and differences")}
            </h2>
            {projection ? (
              <SourceFacts projection={projection} />
            ) : (
              <p className="type-body text-muted-foreground">
                {t(
                  "Preview a source to compare its description and workflow with the card promises.",
                )}
              </p>
            )}
            {matchingPreview && (
              <p className="break-words type-body">
                {t("Changed fields")}:{" "}
                {matchingPreview.field_diff.join(", ") || t("None")}
              </p>
            )}
            {working && (
              <div className="space-y-2 type-secondary text-muted-foreground">
                <p>
                  {t("Mechanical state")}: {working.reconcile.mechanical.state}{" "}
                  {working.reconcile.mechanical.reason}
                </p>
                <p>
                  {t("Editorial state")}: {working.reconcile.editorial.state}{" "}
                  {working.reconcile.editorial.parts?.join(", ")}
                </p>
                <p>
                  {t("Drift signals")}:{" "}
                  {JSON.stringify(working.reconcile.drift_signals)}
                </p>
                <p>
                  {t("Last verified")}:{" "}
                  {working.reconcile.last_success_at ?? "—"}
                </p>
              </div>
            )}
          </div>
        </div>
        <fieldset className="space-y-3 rounded-lg border border-hairline p-4">
          <Label asChild className="px-1">
            <legend>{t("Editorial review")}</legend>
          </Label>
          <Label className="flex items-center gap-2">
            <input type="checkbox" {...form.register("review")} />
            {t("Record an explicit review")}
          </Label>
          {reviewing && (
            <>
              <div className="flex flex-wrap gap-4 type-body">
                {(
                  [
                    ["sourceReview", t("Source")],
                    ["metaReview", t("Metadata")],
                    ["curatedReview", t("Card promises")],
                    ["cnReview", "zh-CN"],
                    ["twReview", "zh-TW"],
                  ] as const
                ).map(([field, label]) => (
                  <Label key={field} className="flex items-center gap-2">
                    <input type="checkbox" {...form.register(field)} />
                    {label}
                  </Label>
                ))}
              </div>
              <Label className="block space-y-1">
                {t("Suitability note")}
                <textarea
                  maxLength={500}
                  className={areaClass}
                  {...form.register("note")}
                />
              </Label>
              <Label className="flex items-center gap-2">
                <input type="checkbox" {...form.register("attested")} />
                {t(
                  "I attest that this person or unknown publisher is suitable for this template.",
                )}
              </Label>
            </>
          )}
        </fieldset>
        <FormSubmitErrors />
        {write.error && <ErrorBanner message={write.error.message} />}
        {conflict && (
          <div role="alert" className="space-y-2 type-body">
            <p>{t("The catalog changed. Reload before editing again.")}</p>
            <Button type="button" variant="outline" onClick={reload}>
              {t("Reload")}
            </Button>
          </div>
        )}
        <div className="flex flex-wrap gap-3">
          <Button
            type="submit"
            variant="primary"
            disabled={write.isPending || conflict}
          >
            {t("Save draft")}
          </Button>
          {entry && (
            <>
              <Button
                type="button"
                disabled={write.isPending || form.formState.isDirty || conflict}
                onClick={() =>
                  write.mutate({
                    slug: entry.slug,
                    action: "publish",
                    body: { expected_revision: entry.revision },
                  })
                }
              >
                {t("Publish")}
              </Button>
              <Button
                type="button"
                variant="outline"
                disabled={write.isPending}
                onClick={() =>
                  write.mutate({
                    action: "reconcile",
                    body: { slug: entry.slug },
                  })
                }
              >
                {t("Reconcile now")}
              </Button>
              <Button
                type="button"
                variant="outline"
                disabled={write.isPending || form.formState.isDirty || conflict}
                onClick={() =>
                  write.mutate({
                    slug: entry.slug,
                    action: "set",
                    body: {
                      expected_revision: entry.revision,
                      status: "retired",
                    },
                  })
                }
              >
                {t("Retire")}
              </Button>
            </>
          )}
        </div>
      </form>
    </Form>
  );
}

function SourceFacts({
  projection: p,
}: {
  readonly projection: CatalogSourcePreview["projection"];
}) {
  const { t } = useUiTranslation();
  return (
    <section className="space-y-4 rounded-lg border border-hairline bg-overlay p-4">
      <h3 className="type-card-title">{p.name}</h3>
      <p className="whitespace-pre-wrap type-body">{p.description}</p>
      <p className="break-all type-secondary text-muted-foreground">
        {p.source_origin} · {p.source_digest}
      </p>
      <p className="type-secondary">
        {p.publisher.kind}
        {p.publisher.label ? ` · ${p.publisher.label}` : ""}
      </p>
      {p.overview && (
        <div>
          <h4 className="type-row-title">{t("Overview")}</h4>
          <p className="whitespace-pre-wrap type-body">{p.overview}</p>
        </div>
      )}
      <ol className="space-y-2 type-body">
        {p.approach_steps.map((step, index) => (
          <li key={index}>
            <strong>{step.title}</strong>
            <p>{step.text}</p>
            {step.uses && <p>{step.uses}</p>}
          </li>
        ))}
      </ol>
      <dl className="space-y-2 type-body">
        <div>
          <dt className="type-row-title">{t("Needs")}</dt>
          <dd>{p.needs}</dd>
        </div>
        <div>
          <dt className="type-row-title">{t("Produces")}</dt>
          <dd>{p.produces}</dd>
        </div>
      </dl>
      <h4 className="type-row-title">{t("Members")}</h4>
      <ul className="space-y-1 type-body">
        {p.members.map((member) => (
          <li key={member.skill_id}>
            {member.name}@{member.version}
          </li>
        ))}
      </ul>
      <p className="type-body">
        {t("Compatibility issues")}:{" "}
        {p.compatibility_issues
          .map((issue) => `${issue.code}: ${issue.skill_id}`)
          .join(", ") || t("None")}
      </p>
      <p className="type-body">
        {t("Tool advisories")}:{" "}
        {p.advisory_tools.map((tool) => tool.tool).join(", ") || t("None")}
      </p>
      <p className="type-body">
        {t("Latest version")}: {p.latest_version ?? "—"}
      </p>
    </section>
  );
}
