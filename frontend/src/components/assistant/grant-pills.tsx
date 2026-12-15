import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { useId, useState, type ReactNode } from "react";
import { Check } from "lucide-react";
import { AssistantButton } from "@/components/assistant/ui/button";
import { BrandIcon } from "./brand-icon";
import { cn } from "@/lib/utils";

export interface GrantPill {
  readonly id: string;
  readonly label: string;
  readonly description?: string;
  /** Catalog slug for the brand glyph; leave out for a text-only pill. */
  readonly iconSlug?: string;
  readonly iconUrl?: string;
  /** Why it cannot run right now; shown under the pills. */
  readonly unavailable?: string;
  readonly required?: boolean;
}

/** Pills shown before "More"; chosen pills always stay visible. */
const COLLAPSED = 8;

/** Shared text field look for the assistant's calm forms (DESIGN.md "New agent window"). */
export const ASSISTANT_FIELD =
  "block w-full rounded-[12px] border border-line-strong bg-field px-3 py-2.5 text-15 text-foreground outline-none transition-[border-color,box-shadow] duration-150 placeholder:text-faint focus:border-violet focus:shadow-[0_0_0_3px_color-mix(in_srgb,var(--color-violet)_22%,transparent)] aria-invalid:border-stop disabled:opacity-60";

/**
 * Tap-on pills for picking what an agent may use (the New agent window's
 * "Apps it can use"). Each pill is a checkbox. Long lists get a search field
 * and fold behind "More"; unavailable choices stay listed with the reason.
 */
export function GrantPills({
  label,
  rows,
  value,
  onChange,
  disabled,
  pending,
  pendingText,
  emptyText,
  failed,
  searchLabel,
  moreLabel,
  footer,
}: {
  readonly label: string;
  readonly rows: readonly GrantPill[];
  readonly value: readonly string[];
  readonly onChange: (ids: string[]) => void;
  readonly disabled?: boolean;
  readonly pending?: boolean;
  readonly pendingText: string;
  readonly emptyText: string;
  /** Loading failed: shown instead of the empty message, which would be untrue. */
  readonly failed?: boolean;
  readonly searchLabel: string;
  /** "More apps": the text before the hidden count. */
  readonly moreLabel: string;
  readonly footer?: ReactNode;
}) {
  useUiTranslation();
  const labelId = useId();
  const noteId = useId();
  const [search, setSearch] = useState("");
  const [expanded, setExpanded] = useState(false);
  const query = search.trim().toLowerCase();
  const matches = query
    ? rows.filter((row) => `${row.label} ${row.description ?? ""} ${row.id}`.toLowerCase().includes(query))
    : rows;
  const shown = query || expanded
    ? matches
    : matches.filter((row, index) => index < COLLAPSED || value.includes(row.id));
  const hidden = matches.length - shown.length;
  const unavailable = rows.filter((row) => row.unavailable);
  return (
    <div>
      <span id={labelId} className="mb-2 block type-assistant-row-title text-foreground">
        {label}
      </span>
      {pending ? (
        <p className="type-secondary text-muted-foreground">{pendingText}</p>
      ) : !rows.length && failed ? null : !rows.length ? (
        <p className="rounded-xl border border-dashed border-line-strong px-3.5 py-3 type-secondary text-muted-foreground">
          {emptyText}
        </p>
      ) : (
        <>
          {rows.length > COLLAPSED ? (
            <input
              type="search"
              aria-label={searchLabel}
              placeholder={searchLabel}
              value={search}
              onChange={(event) => setSearch(event.target.value)}
              className={cn(ASSISTANT_FIELD, "mb-2.5 py-2")}
            />
          ) : null}
          <div role="group" aria-labelledby={labelId} className="flex flex-wrap gap-2">
            {shown.map((row) => {
              const on = value.includes(row.id);
              const icon = row.iconSlug || row.iconUrl;
              return (
                <button
                  key={row.id}
                  type="button"
                  role="checkbox"
                  aria-checked={on}
                  aria-describedby={row.unavailable ? noteId : undefined}
                  disabled={disabled || row.required}
                  title={[row.label, row.description, row.unavailable].filter(Boolean).join(": ")}
                  onClick={() =>
                    onChange(on ? value.filter((id) => id !== row.id) : [...value, row.id])
                  }
                  className={cn(
                    "assistant-ui inline-flex h-[38px] max-w-full cursor-pointer items-center gap-2 rounded-full border pr-3.5 transition-[background-color,border-color,color,transform,translate,scale] duration-150 ease-out-strong active:scale-[0.97] active:duration-100 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-violet-deep disabled:cursor-not-allowed disabled:opacity-35 motion-reduce:active:scale-100",
                    icon ? "pl-2.5" : "pl-3.5",
                    row.description && "h-auto min-h-[38px] rounded-2xl py-2",
                    on
                      ? "border-transparent bg-lilac-soft type-row-title text-violet-deep"
                      : "border-line-strong bg-surface type-body text-foreground hover:bg-overlay-strong",
                  )}
                >
                  {icon ? (
                    <BrandIcon slug={row.iconSlug} iconUrl={row.iconUrl} size="xs" />
                  ) : null}
                  <span className="min-w-0 text-left">
                    <span className="block truncate">{row.label}</span>
                    {row.description ? <span className="block break-words type-secondary text-muted-foreground">{row.description}</span> : null}
                  </span>
                  {row.unavailable ? (
                    <span aria-hidden className="size-1.5 shrink-0 rounded-full bg-ask-dot" />
                  ) : null}
                  {on ? <Check aria-hidden className="size-4 shrink-0" /> : null}
                </button>
              );
            })}
          </div>
          {query && !matches.length ? (
            <p className="mt-2 type-secondary text-muted-foreground">{translateUi("No matches")}</p>
          ) : null}
          {hidden > 0 ? (
            <AssistantButton
              variant="text"
              className="-ml-[9px] mt-1.5 text-violet-deep"
              onClick={() => setExpanded(true)}
            >
              {moreLabel} ({hidden})
            </AssistantButton>
          ) : null}
          {unavailable.length ? (
            <div id={noteId} className="mt-2 space-y-0.5 type-secondary text-ask">
              {unavailable.map((row) => (
                <p key={row.id}>
                  {row.label}: {translateUi("Currently not executable (")}{row.unavailable}).
                </p>
              ))}
            </div>
          ) : null}
        </>
      )}
      {footer}
    </div>
  );
}
