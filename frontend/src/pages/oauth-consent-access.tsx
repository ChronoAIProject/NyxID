import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { useState } from "react";
import { Search } from "lucide-react";
import { Input } from "@/components/ui/input";
import {
  rowLevel,
  type AccessLevel,
  type AccessServiceRow,
} from "@/lib/agent-grant";
import { cn } from "@/lib/utils";
import type { ServiceConsentDisclosure } from "@/schemas/oauth-consent";
import { ConsentSelectionLabel, ConsentUnavailableService, ServiceConsentDetails, type ConsentInventoryState, type ConsentProvenance } from "./oauth-consent-disclosure";

const LEVEL_OPTIONS: readonly { value: AccessLevel; label: string }[] = [
  { value: "off", get label() { return translateUi("Off"); } },
  { value: "allow", get label() { return translateUi("Allow"); } },
];

function LevelControl({
  label,
  value,
  onChange,
  offDisabled = false,
  describedBy,
}: {
  readonly label: string;
  readonly value: AccessLevel;
  readonly onChange: (level: AccessLevel) => void;
  readonly offDisabled?: boolean;
  readonly describedBy?: string;
}) {
  useUiTranslation();
  return (
    <div
      role="radiogroup"
      aria-label={label}
      aria-describedby={describedBy}
      className="flex shrink-0 gap-0.5 rounded-lg border border-hairline p-0.5"
      onKeyDown={(event) => {
        const forward = event.key === "ArrowRight" || event.key === "ArrowDown";
        const backward = event.key === "ArrowLeft" || event.key === "ArrowUp";
        if (
          !forward &&
          !backward &&
          event.key !== "Home" &&
          event.key !== "End"
        )
          return;
        event.preventDefault();
        const options = LEVEL_OPTIONS.filter(
          (option) => !offDisabled || option.value !== "off",
        );
        const current = options.findIndex((option) => option.value === value);
        const next =
          event.key === "Home"
            ? 0
            : event.key === "End"
              ? options.length - 1
              : (current + (forward ? 1 : -1) + options.length) %
                options.length;
        const option = options[next];
        if (!option) return;
        onChange(option.value);
        const buttons = event.currentTarget.querySelectorAll<HTMLButtonElement>(
          "button:not(:disabled)",
        );
        buttons[next]?.focus();
      }}
    >
      {LEVEL_OPTIONS.map((option) => {
        const disabled = offDisabled && option.value === "off";
        return (
          <button
            key={option.value}
            type="button"
            role="radio"
            aria-checked={value === option.value}
            tabIndex={value === option.value ? 0 : -1}
            disabled={disabled}
            onClick={() => onChange(option.value)}
            className={cn(
              "h-6 whitespace-nowrap rounded-md px-2 type-button transition-colors focus-visible:outline-2 focus-visible:outline-ring",
              value === option.value
                ? "bg-overlay-strong text-foreground"
                : "text-muted-foreground hover:text-foreground",
              disabled &&
                "cursor-not-allowed opacity-40 hover:text-muted-foreground",
            )}
          >
            {option.label}
          </button>
        );
      })}
    </div>
  );
}

export function UnmatchedDefaults({ names }: { readonly names: readonly string[] }) {
  if (names.length === 0) return null;
  return (
    <div className="mt-3 space-y-1.5 text-14 text-muted-foreground">
      <p>{translateUi("These services requested by the app are not connected or unavailable for your account.")}</p>
      <ul className="list-disc pl-5 text-foreground">
        {names.map((name, index) => (
          <li key={index} className="break-words">{name}</li>
        ))}
      </ul>
      <p>{translateUi("In AI Services, connect any available services you want to use. Then sign in again from the app to review them.")}</p>
    </div>
  );
}

export interface ServiceAccessTableProps {
  readonly clientName: string;
  readonly unmatchedDefaults: readonly string[];
  readonly rows: readonly AccessServiceRow[];
  readonly inventoryState: ConsentInventoryState;
  readonly defaultLevel: AccessLevel;
  readonly onDefaultLevelChange: (level: AccessLevel) => void;
  readonly overrides: Readonly<Record<string, AccessLevel>>;
  readonly onLevelChange: (id: string, level: AccessLevel) => void;
  readonly disclosures: ReadonlyMap<string, ServiceConsentDisclosure>;
  readonly provenance: (id: string) => readonly ConsentProvenance[];
  readonly className?: string;
}

/** Service choices map to the OAuth grant enforced by the server. */
export function ServiceAccessTable({
  clientName,
  unmatchedDefaults,
  rows,
  inventoryState,
  defaultLevel,
  onDefaultLevelChange,
  overrides,
  onLevelChange,
  disclosures,
  provenance,
  className,
}: ServiceAccessTableProps) {
  useUiTranslation();
  const [query, setQuery] = useState("");
  const allowsFutureServices =
    defaultLevel === "allow" &&
    rows.every((row) => rowLevel(row, defaultLevel, overrides) === "allow");
  const needle = query.trim().toLowerCase();
  const visibleRows = needle
    ? rows.filter((row) =>
        [row.name, row.secondary, row.orgName ?? ""].some((text) =>
          text.toLowerCase().includes(needle),
        ),
      )
    : rows;
  return (
    <section
      aria-labelledby="oauth-service-access"
      className={cn("border-t border-border py-5", className)}
    >
      <div className="flex items-baseline justify-between gap-3">
        <h2
          id="oauth-service-access"
          className="type-card-title text-foreground"
        >{translateUi("Service access")}</h2>
        <code className="text-14 text-muted-foreground">proxy</code>
      </div>
      <p className="mt-1 text-14 text-muted-foreground">{translateUi("Allow lets ")}{clientName}{translateUi(" read data and take actions, including creating, updating or deleting data, using that service. Approval prompts depend on your configured policies.")}</p>

      <UnmatchedDefaults names={unmatchedDefaults} />
      {rows.length > 0 && (
        <div className="relative mt-3">
          <Search
            className="pointer-events-none absolute left-2.5 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-text-tertiary"
            aria-hidden="true"
          />
          <Input
            type="search"
            value={query}
            onChange={(event) => setQuery(event.target.value)}
            placeholder={translateUi("Search {{value1}} services", { value1: rows.length })}
            aria-label={translateUi("Search services")}
            className="h-8 pl-8 text-14"
          />
        </div>
      )}

      <div className="mt-2 overflow-hidden rounded-lg border border-border/60">
        <div className="flex flex-wrap items-center justify-between gap-3 bg-overlay px-3 py-2">
          <div className="min-w-0">
            <p className="type-card-title text-foreground">{translateUi("All services")}</p>
            <p className="text-13 text-text-tertiary">
              {allowsFutureServices
                ? translateUi("Also applies to services you connect later")
                : translateUi("New services stay off unless all services are allowed")}
            </p>
          </div>
          <LevelControl
            label={translateUi("All services")}
            value={defaultLevel}
            onChange={onDefaultLevelChange}
          />
        </div>
        <div
          role="region"
          aria-label={translateUi("Service permissions")}
          tabIndex={0}
          className="h-75 max-h-[20dvh] min-h-25 divide-y divide-border/60 overflow-y-auto overscroll-contain border-t border-border/60 focus-visible:outline-2 focus-visible:outline-ring"
        >
          {inventoryState !== "ready" ? (
            <p className="px-3 py-2.5 text-14 text-muted-foreground">
              <ConsentUnavailableService state={inventoryState} />
            </p>
          ) : rows.length === 0 ? (
            <p className="px-3 py-2.5 text-14 text-muted-foreground">{translateUi("No services connected yet. New ones follow the setting above.")}</p>
          ) : visibleRows.length === 0 ? (
            <p className="px-3 py-2.5 text-14 text-muted-foreground">{translateUi("No services match “")}{query.trim()}&rdquo;.
            </p>
          ) : (
            visibleRows.map((row) => (
              <div
                key={row.id}
                className="flex flex-wrap items-start justify-between gap-3 px-3 py-2 sm:flex-nowrap"
              >
                <div className="min-w-0 grow">
                  <p
                    className="break-words text-15 text-foreground"
                  >
                    {row.name}
                  </p>
                  {row.secondary && (
                    <p className="break-words text-13 text-text-tertiary">{row.secondary}</p>
                  )}
                  {provenance(row.id).map((label) => (
                    <p key={label} className="text-13 text-foreground"><ConsentSelectionLabel provenance={label} /></p>
                  ))}
                  <ServiceConsentDetails
                    id={`oauth-service-permissions-${row.id}`}
                    disclosure={disclosures.get(row.id)}
                    orgName={row.orgName}
                  />
                </div>
                <LevelControl
                  label={row.name}
                  value={rowLevel(row, defaultLevel, overrides)}
                  onChange={(level) => onLevelChange(row.id, level)}
                  offDisabled={row.requiredByApp}
                  describedBy={`oauth-service-permissions-${row.id}`}
                />
              </div>
            ))
          )}
        </div>
      </div>

      <p className="mt-2 text-13 text-text-tertiary">
        {clientName}{translateUi(" can discover the services you allow. NyxID supplies credentials to those services without sharing them with ")}{clientName}.
      </p>
    </section>
  );
}
