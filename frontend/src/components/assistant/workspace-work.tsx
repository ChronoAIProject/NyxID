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
  function line(value: NonNullable<Item["cost"]>["item"], parts = false) {
    const visible = value.status !== "hidden";
    const note = credit && visible ? creditNote(value.runs_of_unknown_cost) : undefined;
    const amount = !visible ? t("Not visible to you")
      : value.spend_micros == null || (value.status === "unknown" && !note) ? t("Unknown")
      : spend(value.spend_micros, unit);
    return <p>
      {parts ? t("All parts · {{amount}}", { amount }) : t("This item · {{amount}}", { amount })}
      {credit && (note || value.status === "incomplete") &&
        <span className="block text-muted-foreground">{note ?? t("Some runs may not be counted")}</span>}
    </p>;
  }
  return <div className="type-secondary text-text-secondary">
    {line(cost.item)}
    {cost.parts && line(cost.parts, true)}
    {credit && [cost.item, cost.parts].some(v => v && v.status !== "hidden" && v.runs_of_unknown_cost && v.runs_of_unknown_cost !== "0") &&
      <p className="text-muted-foreground">{creditHelp()}</p>}
    {!credit && [cost.item, cost.parts].some(v => v?.status === "incomplete") &&
      <p className="text-warning">{t("Some runs have no reported cost. The total may be higher.")}</p>}
  </div>;
}
