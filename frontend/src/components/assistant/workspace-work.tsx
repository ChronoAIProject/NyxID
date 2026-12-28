import { Button } from "@/components/ui/button";
import { useAppForm } from "@/components/ui/form";
import { Input } from "@/components/ui/input";
import { useUiTranslation } from "@/i18n/use-ui-translation";
import type { Item } from "@/schemas/assistant_workspaces";
import { spend } from "./workspace-activity/format";

export function WorkSearch({ value, search }: { value: string; search: (q: string) => void }) {
  const { t } = useUiTranslation();
  const form = useAppForm({ defaultValues: { q: value } });
  return <form role="search" className="flex flex-wrap items-center gap-2"
    onSubmit={form.handleSubmit(({ q }) => search(q.trim()))}>
    <Input className="min-w-40 flex-1" type="search" maxLength={200} aria-label={t("Search by title or key")}
      placeholder={t("Search by title or key")} {...form.register("q", {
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
  function amount(value: NonNullable<Item["cost"]>["item"]) {
    if (value.status === "hidden") return t("Not visible to you");
    if (value.status === "unknown" || value.spend_micros == null) return t("Unknown");
    return spend(value.spend_micros, unit);
  }
  return <div className="type-secondary text-text-secondary">
    <p>{t("This item · {{amount}}", { amount: amount(cost.item) })}</p>
    {cost.parts && <p>{t("All parts · {{amount}}", { amount: amount(cost.parts) })}</p>}
    {[cost.item, cost.parts].some(v => v?.status === "incomplete") &&
      <p className="text-warning">{t("Some runs have no reported cost. The total may be higher.")}</p>}
  </div>;
}
