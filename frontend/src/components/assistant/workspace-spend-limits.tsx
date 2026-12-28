import { useId } from "react";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { translateUi as t } from "@/i18n/use-ui-translation";
import { creditsFromMicros, highestMicros, type spendChanges, type SpendFields } from "@/lib/assistant/workspace-spend";

export function WorkspaceSpendLimits({ values, change, checks, seconds = 86400, maximum, disabled }: {
  values: SpendFields; change: (values: SpendFields) => void; checks: ReturnType<typeof spendChanges>;
  seconds?: number | null; maximum?: bigint; disabled?: boolean;
}) {
  const help = useId();
  const cap = useId();
  const field = (key: keyof SpendFields, title: string, invalid: boolean) =>
    <Label className="block min-w-0 space-y-2">
      <span>{title}</span>
      <Input inputMode="decimal" autoComplete="off" value={values[key]} readOnly={disabled}
        aria-invalid={invalid} aria-describedby={key === "period" ? help + " " + cap : help}
        onChange={e => change({ ...values, [key]: e.target.value })} />
    </Label>;
  return <div className="space-y-2">
    <div className="grid gap-3 sm:grid-cols-2">
      {field("goal", t("Credits per goal"), checks.invalidGoal)}
      {field("period", !seconds || seconds === 86400 ? t("Credits in 24 hours")
        : t("Credits in {{seconds}} seconds", { seconds }), checks.invalidPeriod || checks.over)}
    </div>
    <p id={help} className="type-secondary text-muted-foreground">{t("Use up to six decimal places. A goal includes all its parts. Zero pauses new starts.")}</p>
    <p id={cap} className="type-secondary text-muted-foreground">{maximum == null
      ? t("The workspace service may set a lower daily cap.")
      : t("Maximum for this period is {{amount}} credits.", { amount: creditsFromMicros(maximum) })}</p>
    {checks.invalid && <p role="alert" className="type-secondary text-destructive">
      {checks.over ? t("Lower the spending limit to the maximum for this period or less.")
        : t("Enter a number from 0 to {{amount}} with up to six decimal places.", { amount: creditsFromMicros(highestMicros) })}
    </p>}
  </div>;
}
