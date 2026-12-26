import { appIssuerHint, tokenIssuerHint } from "@/lib/token-issuer";
import { useId } from "react";
import { Label } from "@/components/ui/label";
import {
  Select, SelectContent, SelectItem, SelectTrigger, SelectValue,
} from "@/components/ui/select";
import { translateUi, useUiTranslation } from "@/i18n/use-ui-translation";

/** Radix has no empty item value. An issuer is always a URL, so this never clashes. */
const FOLLOW = "follow";

interface TokenIssuerSelectProps {
  /** Apps follow the address they use unless a fixed issuer is chosen. */
  readonly followsAddress?: boolean;
  readonly recommended?: string;
  readonly issuers?: readonly string[];
  readonly value?: string | null;
  readonly disabled?: boolean;
  readonly onChange: (value: string | null) => void;
}

export function TokenIssuerSelect({
  followsAddress = false, issuers, recommended, value, disabled, onChange,
}: TokenIssuerSelectProps) {
  useUiTranslation();
  const id = useId();
  if (!issuers || issuers.length < 2) return null;
  const choices = followsAddress
    ? [FOLLOW, ...issuers]
    : recommended && issuers.includes(recommended)
      ? [recommended, ...issuers.filter((name) => name !== recommended)]
      : issuers;
  const unset = followsAddress ? FOLLOW : issuers[0];
  const selected = value && issuers.includes(value) ? value : unset;
  const label = (issuer: string) => {
    if (issuer === FOLLOW) return translateUi("Follow the app's sign-in address (recommended)");
    return !followsAddress && issuer === recommended
      ? translateUi("{{issuer}} (recommended)", { issuer })
      : issuer;
  };
  return (
    <div className="min-w-0 space-y-1">
      <Label htmlFor={id}>{translateUi("Issuer in tokens")}</Label>
      <Select
        value={selected}
        disabled={disabled}
        onValueChange={(issuer) => onChange(issuer === unset ? null : issuer)}
      >
        <SelectTrigger id={id} aria-describedby={id + "-help"}>
          <SelectValue />
        </SelectTrigger>
        <SelectContent>
          {choices.map((issuer) => (
            <SelectItem key={issuer} value={issuer}>
              {label(issuer)}
            </SelectItem>
          ))}
        </SelectContent>
      </Select>
      <p id={id + "-help"} className="text-13 text-muted-foreground">
        {followsAddress ? appIssuerHint(recommended) : tokenIssuerHint()}
      </p>
    </div>
  );
}
