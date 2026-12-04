import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { Button } from "@/components/ui/button";
import { Label } from "@/components/ui/label";
import { useDrawerSearchEntries } from "@/lib/drawer-search";
import { useState } from "react";
import { Link } from "@tanstack/react-router";
import { Check } from "lucide-react";
import {
  GroupedList,
  GroupedRow,
  GroupedInput,
} from "@/components/ui/grouped-list";
import { useNodes } from "@/hooks/use-nodes";
import { useSavedLogins } from "@/hooks/use-saved-logins";

export function useMachineGrantRows(
  kind: "machines" | "logins",
  value: readonly string[],
  org?: string,
  allowedIds?: readonly string[],
) {
  const nodes = useNodes({ enabled: kind === "machines" });
  const logins = useSavedLogins("all", kind === "logins");
  const rows =
    kind === "machines"
      ? (nodes.data ?? [])
          .filter(
            (node) =>
              (!org || node.owner?.id === org) &&
              node.machine &&
              (node.machine.shell ||
                node.machine.files ||
                node.machine.computer ||
                node.machine.browser),
          )
          .map((node) => ({ id: node.id, label: node.name, description: translateUi(node.is_connected ? "Connected" : "Disconnected") }))
      : (logins.data ?? []).filter((login) => !allowedIds || allowedIds.includes(login.id)).map((login) => ({
          id: login.id,
          label: login.label,
          description: [login.allowed_origins?.join(", "), login.username_hint, login.confirm_each_sign_in ? translateUi("Confirms each sign-in") : undefined].filter(Boolean).join(" · "),
        }));
  const inventory = kind === "machines" ? nodes : logins;
  const loading = inventory.isPending && !inventory.data;
  const error = inventory.error;
  const unknown = value
    .filter((id) => !rows.some((row) => row.id === id))
    .map((id) => kind === "logins" && allowedIds && !allowedIds.includes(id)
      ? { id, label: logins.data?.find(login => login.id === id)?.label ?? id, description: translateUi("No longer granted to this agent. Remove before saving.") }
      : { id, label: translateUi(loading ? "{{id}} (loading…)" : error ? "{{id}} (could not load)" : "{{id}} (unavailable)", { id }), description: undefined });
  const allRows = [...rows, ...unknown];
  return { rows: allRows, availableRows: rows, inventory, error, pending: loading };
}

export function MachineGrantPicker({
  kind,
  value,
  onChange,
  disabled,
  org,
  footer,
  allowedIds,
  title,
  idPrefix = kind,
  emptyHint,
  breadcrumb,
}: {
  readonly breadcrumb?: string;
  readonly emptyHint?: string;
  readonly allowedIds?: readonly string[];
  readonly title?: string;
  readonly idPrefix?: string;
  readonly org?: string;
  readonly footer?: React.ReactNode;
  readonly kind: "machines" | "logins";
  readonly value: readonly string[];
  readonly onChange: (ids: string[]) => void;
  readonly disabled?: boolean;
}) {
  useUiTranslation();
  const [search, setSearch] = useState("");
  const { rows: allRows, availableRows: rows, inventory, error, pending: loading } = useMachineGrantRows(kind, value, org, allowedIds);
  useDrawerSearchEntries(allRows.map((row) => ({
    id: `${idPrefix}-${row.id}`, title: row.label,
    breadcrumb: breadcrumb ?? `${translateUi("Access")} › ${translateUi(kind === "machines" ? "Machines" : "Saved logins")}`,
    keywords: `${translateUi(value.includes(row.id) ? "Granted" : "Available")} ${row.description ?? ""}`, reveal: () => setSearch(""),
  })));
  const filtered = allRows.filter((row) =>
    `${row.label} ${row.description ?? ""}`.toLowerCase().includes(search.toLowerCase()),
  );
  return (
    <div className="min-w-0">
      <GroupedList
        title={title ?? (kind === "machines" ? translateUi("Machines") : translateUi("Saved logins"))}
        footer={
          <>
            {footer}
            {error ? (
              <div className="space-y-2">
                <p role="alert" className="text-destructive">{translateUi(kind === "machines" ? "Machines could not be loaded. Your selections are kept." : "Saved logins could not be loaded. Your selections are kept.")}</p>
                <Button type="button" variant="outline" disabled={inventory.isFetching} onClick={() => void inventory.refetch()}>{translateUi("Retry")}</Button>
              </div>
            ) : null}
          </>
        }
      >
        <fieldset disabled={disabled} className="min-w-0">
          <Label asChild><legend className="sr-only">{title ?? (kind === "machines" ? translateUi("Machines") : translateUi("Saved logins"))}</legend></Label>
        {allRows.length > 8 ? (
          <GroupedRow>
            <GroupedInput
              aria-label={translateUi("Search {{value1}}", { value1: translateUi(kind === "machines" ? "Machines" : "Saved logins") })}
              placeholder={translateUi("Search")}
              value={search}
              onChange={(event) => setSearch(event.target.value)}
            />
          </GroupedRow>
        ) : null}
        <div
          className={
            allRows.length > 12
              ? "assistant-scrollbar max-h-80 overflow-y-auto"
              : undefined
          }
        >
          {filtered.map((row) => (
            <GroupedRow data-drawer-search-target={`${idPrefix}-${row.id}`} key={row.id} asChild interactive>
              <button
                type="button"
                role="checkbox"
                aria-checked={value.includes(row.id)}
                disabled={disabled}
                onClick={() =>
                  onChange(
                    value.includes(row.id)
                      ? value.filter((id) => id !== row.id)
                      : [...value, row.id],
                  )
                }
              >
                <span className="min-w-0 flex-1 break-words"><span className="block">{row.label}</span>{row.description ? <span className="block type-secondary text-text-tertiary">{row.description}</span> : null}</span>
                <Check
                  aria-hidden
                  className={
                    value.includes(row.id)
                      ? "size-[1.125em] shrink-0 text-current"
                      : "invisible size-[1.125em] shrink-0"
                  }
                />
              </button>
            </GroupedRow>
          ))}
          {loading ? <GroupedRow role="status" title={translateUi(kind === "machines" ? "Loading machines…" : "Loading saved logins…")} /> : !error && !filtered.length ? (
            <GroupedRow
              title={search ? translateUi("No matches") : translateUi("None available.")}
              description={
                search
                  ? undefined
                  : emptyHint ?? (kind === "machines"
                    ? translateUi("Pair a machine first, then grant it here.")
                    : translateUi("Save a login first, then grant it here."))
              }
            />
          ) : null}
        </div>
        </fieldset>
        {!loading && !error && !rows.length && !search && allowedIds === undefined ? <GroupedRow asChild interactive>{kind === "machines" ? <Link to="/assistant/machines/new">{translateUi("Pair a machine")}</Link> : <Link to="/assistant/machines" search={{ tab: "logins" }}>{translateUi("Manage saved logins")}</Link>}</GroupedRow> : null}
      </GroupedList>
    </div>
  );
}
