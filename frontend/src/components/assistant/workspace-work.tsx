import { Button } from "@/components/ui/button";
import { useAppForm } from "@/components/ui/form";
import { Input } from "@/components/ui/input";
import { useUiTranslation } from "@/i18n/use-ui-translation";
import type { Item } from "@/schemas/assistant_workspaces";
import { creditHelp, creditNote, spend } from "./workspace-activity/format";

export function WorkSearch({ value, search, comments }: { value: string; search: (q: string) => void; comments?: boolean }) {
  const { t } = useUiTranslation();
  const label = comments ? t("Search comments") : t("Search by title or key");
  const form = useAppForm({ defaultValues: { q: value } });
  return <form role="search" className={`flex flex-wrap items-center gap-2 ${comments ? "" : "lg:max-w-[46rem]"}`}
    onSubmit={form.handleSubmit(({ q }) => search(q.trim()))}>
    <Input className="min-w-40 flex-1" type="search" maxLength={200} aria-label={label}
      placeholder={label} {...form.register("q", {
        onChange: event => { if (value && !event.target.value) search(""); },
      })} />
    <Button type="submit" size="sm">{t("Search")}</Button>
    {value && <Button type="button" size="sm" variant="ghost" onClick={() => { form.reset({ q: "" }); search(""); }}>
      {t("Clear search")}
    </Button>}
  </form>;
}

export function WorkCost({ cost, unit }: { cost: Item["cost"]; unit?: string | null }) {
  const { t } = useUiTranslation();
  if (!cost) return null;
  const credit = unit === "credit";
  function row(label: string, value: NonNullable<Item["cost"]>["item"]) {
    const visible = value.status !== "hidden";
    const note = credit && visible ? creditNote(value.runs_of_unknown_cost) : undefined;
    const amount = !visible ? t("Not visible to you")
      : value.spend_micros == null || (value.status === "unknown" && !note) ? t("Unknown")
      : spend(value.spend_micros, unit);
    return <div className="flex items-baseline justify-between gap-4 px-3 py-2">
      <dt className="text-text-secondary">{label}</dt>
      <dd className="text-right">
        <span className="type-secondary-emphasis">{amount}</span>
        {credit && (note || value.status === "incomplete") &&
          <span className="block text-muted-foreground">{note ?? t("Some runs may not be counted")}</span>}
      </dd>
    </div>;
  }
  return <div className="max-w-md space-y-2 type-secondary">
    <dl className="divide-y divide-hairline rounded-lg border border-hairline">
      {row(t("This item"), cost.item)}
      {cost.parts && row(t("Its parts"), cost.parts)}
    </dl>
    {credit && [cost.item, cost.parts].some(v => v && v.status !== "hidden" && v.runs_of_unknown_cost && v.runs_of_unknown_cost !== "0") &&
      <p className="text-muted-foreground">{creditHelp()}</p>}
    {!credit && [cost.item, cost.parts].some(v => v?.status === "incomplete") &&
      <p className="text-warning">{t("Some runs have no reported cost. The total may be higher.")}</p>}
  </div>;
}
