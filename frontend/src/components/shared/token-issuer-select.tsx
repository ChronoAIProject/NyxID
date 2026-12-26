import { tokenIssuerHint } from "@/lib/token-issuer";
import { useId } from "react";
import { Label } from "@/components/ui/label";
import {
  Select, SelectContent, SelectItem, SelectTrigger, SelectValue,
} from "@/components/ui/select";
import { translateUi, useUiTranslation } from "@/i18n/use-ui-translation";

interface TokenIssuerSelectProps {
  readonly recommended?: string;
  readonly issuers?: readonly string[];
  readonly value?: string | null;
  readonly disabled?: boolean;
  readonly onChange: (value: string | null) => void;
}

export function TokenIssuerSelect({
  issuers, recommended, value, disabled, onChange,
}: TokenIssuerSelectProps) {
  useUiTranslation();
  const id = useId();
  if (!issuers || issuers.length < 2) return null;
  const choices = recommended && issuers.includes(recommended)
    ? [recommended, ...issuers.filter((name) => name !== recommended)]
    : issuers;
  const selected = value && issuers.includes(value) ? value : issuers[0];
  return (
    <div className="min-w-0 space-y-1">
      <Label htmlFor={id}>{translateUi("Issuer in tokens")}</Label>
      <Select
        value={selected}
        disabled={disabled}
        onValueChange={(issuer) => onChange(issuer === issuers[0] ? null : issuer)}
      >
        <SelectTrigger id={id} aria-describedby={id + "-help"}>
          <SelectValue />
        </SelectTrigger>
        <SelectContent>
          {choices.map((issuer) => (
            <SelectItem key={issuer} value={issuer}>
              {issuer === recommended ? translateUi("{{issuer}} (recommended)", { issuer }) : issuer}
            </SelectItem>
          ))}
        </SelectContent>
      </Select>
      <p id={id + "-help"} className="text-13 text-muted-foreground">
        {tokenIssuerHint()}
      </p>
    </div>
  );
}
