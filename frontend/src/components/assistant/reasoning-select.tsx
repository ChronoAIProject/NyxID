import { translateUi, useUiTranslation } from "@/i18n/use-ui-translation";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { GroupedSelectTrigger } from "@/components/ui/grouped-list";
import type { reasoningOptions } from "./reasoning-options";

export function ReasoningSelect({ reasoning, grouped, disabled, onChange }: {
  readonly reasoning: NonNullable<ReturnType<typeof reasoningOptions>>;
  readonly grouped?: boolean;
  readonly disabled: boolean;
  readonly onChange: (effort: string | null) => void;
}) {
  useUiTranslation();
  if (reasoning.readOnly) return <span className="break-words">{reasoning.summary}</span>;
  const Trigger = grouped ? GroupedSelectTrigger : SelectTrigger;
  // Index values leave every upstream string available, including "default".
  const index = reasoning.options.findIndex(option => option.value === reasoning.choice);
  return (
    <Select disabled={disabled} value={String(index)}
      onValueChange={value => {
        const option = reasoning.options[Number(value)];
        if (option) onChange(option.value);
      }}>
      <Trigger aria-label={translateUi("Reasoning")}><SelectValue /></Trigger>
      <SelectContent>
        {reasoning.options.map(({ value, label }, i) => (
          <SelectItem key={value ?? ""} value={String(i)}>{label}</SelectItem>
        ))}
      </SelectContent>
    </Select>
  );
}
