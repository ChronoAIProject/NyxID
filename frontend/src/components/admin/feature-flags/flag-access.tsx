import { useEffect, useState } from "react";
import { Flag, Search, SlidersHorizontal } from "lucide-react";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { useFeatureAccess } from "@/hooks/use-admin-feature-flags";
import { translateUi, useUiTranslation } from "@/i18n/use-ui-translation";
import { FilterSelect } from "./flag-browser-controls";

export function FlagAccess({ actor }: { actor: string }) {
  useUiTranslation();
  const [mine, setMine] = useState(true);
  const [search, setSearch] = useState("");
  const [debounced, setDebounced] = useState("");
  const [flag, setFlag] = useState("");
  const [status, setStatus] = useState("");
  const [cursors, setCursors] = useState<string[]>([]);
  const term = search.trim();
  useEffect(() => {
    const timer = setTimeout(() => setDebounced(term), 250);
    return () => clearTimeout(timer);
  }, [term]);

  function changePeople(self: boolean, value = "") {
    setCursors([]);
    setMine(self);
    setSearch(value);
    if (!value) setDebounced("");
  }

  const pending = term !== debounced;
  const query = useFeatureAccess(
    actor,
    mine,
    debounced,
    cursors.at(-1),
    !pending,
  );
  const page = !pending && !query.error ? query.data : undefined;
  const keys = page?.flag_keys ?? [];
  const matches = (page?.people ?? []).flatMap((person) => {
    const enabled = new Set(person.enabled_features);
    const flags = keys.filter(
      (key) =>
        (!flag || flag === key) &&
        (!status || enabled.has(key) === (status === "enabled")),
    );
    return flags.length ? [{ person, flags, enabled }] : [];
  });

  return (
    <section
      aria-label={translateUi("Feature access")}
      className="overflow-hidden rounded-xl border border-border/60 bg-card"
    >
      <div className="space-y-3 border-b border-border/60 p-3">
        <div className="flex flex-wrap gap-2">
          <Button
            size="sm"
            variant={mine ? "default" : "ghost"}
            aria-pressed={mine}
            onClick={() => changePeople(true)}
          >
            {translateUi("My access")}
          </Button>
          <Button
            size="sm"
            variant={!mine ? "default" : "ghost"}
            aria-pressed={!mine}
            onClick={() => changePeople(false)}
          >
            {translateUi("All people")}
          </Button>
        </div>
        <div className="flex flex-col gap-2 lg:flex-row">
          <div className="relative min-w-0 flex-1">
            <Search
              className="pointer-events-none absolute left-3 top-1/2 size-4 -translate-y-1/2 text-text-tertiary"
              aria-hidden
            />
            <Input
              type="search"
              className="h-8 pl-9"
              value={search}
              placeholder={translateUi("Search by name, email or user ID")}
              aria-label={translateUi("Search by name, email or user ID")}
              onChange={(event) => changePeople(false, event.target.value)}
            />
          </div>
          <div className="flex flex-wrap items-center gap-2">
            <FilterSelect
              icon={<Flag className="size-3.5 shrink-0" aria-hidden />}
              label={translateUi("Filter by flag")}
              value={flag}
              onChange={setFlag}
            >
              <option value="">{translateUi("All flags")}</option>
              {flag && !keys.includes(flag) && (
                <option value={flag}>{flag}</option>
              )}
              {keys.map((key) => (
                <option key={key} value={key}>
                  {key}
                </option>
              ))}
            </FilterSelect>
            <FilterSelect
              icon={
                <SlidersHorizontal className="size-3.5 shrink-0" aria-hidden />
              }
              label={translateUi("Filter by flag status")}
              value={status}
              onChange={setStatus}
            >
              <option value="">{translateUi("All statuses")}</option>
              <option value="enabled">{translateUi("Enabled")}</option>
              <option value="disabled">{translateUi("Disabled")}</option>
            </FilterSelect>
            {(search || flag || status) && (
              <Button
                size="sm"
                variant="ghost"
                onClick={() => {
                  changePeople(mine);
                  setFlag("");
                  setStatus("");
                }}
              >
                {translateUi("Clear filters")}
              </Button>
            )}
          </div>
        </div>
        {flag && <p className="break-all font-mono text-13">{flag}</p>}
      </div>
      {pending || query.isLoading ? (
        <p role="status" className="p-4 text-14">
          {translateUi("Searching…")}
        </p>
      ) : query.error ? (
        <div role="alert" className="flex items-center gap-3 p-4 text-14">
          {translateUi("Could not load feature access.")}
          <Button size="sm" onClick={() => void query.refetch()}>
            {translateUi("Retry")}
          </Button>
        </div>
      ) : matches.length === 0 ? (
        <p role="status" className="p-4 text-14 text-muted-foreground">
          {translateUi("No matches on this page.")}
        </p>
      ) : (
        <div className="divide-y divide-border/60">
          {matches.map(({ person, flags, enabled }) => {
            const identity = (
              <span className="min-w-0 [overflow-wrap:anywhere]">
                <span className="type-row-title">
                  {person.display_name || person.email}
                </span>
                {person.id === actor && (
                  <span className="ml-2 text-12 text-primary-text">
                    {translateUi("You")}
                  </span>
                )}
                {person.display_name && (
                  <span className="block text-13 text-muted-foreground">
                    {person.email}
                  </span>
                )}
              </span>
            );
            function badge(key: string) {
              return enabled.has(key) ? (
                <Badge variant="success">{translateUi("Enabled")}</Badge>
              ) : (
                <Badge variant="secondary">{translateUi("Disabled")}</Badge>
              );
            }
            if (flag)
              return (
                <div
                  key={person.id}
                  className="flex items-center justify-between gap-3 px-3 py-2.5"
                >
                  {identity}
                  {badge(flag)}
                </div>
              );
            return (
              <details key={person.id} open={matches.length === 1}>
                <summary className="cursor-pointer px-3 py-2.5 text-14 hover:bg-overlay">
                  <span className="inline-flex w-[calc(100%-1.5rem)] items-center justify-between gap-2 align-middle">
                    {identity}
                    <span className="shrink-0 text-13 text-muted-foreground">
                      {translateUi("{{enabled}} of {{total}} enabled", {
                        enabled: enabled.size,
                        total: keys.length,
                      })}
                    </span>
                  </span>
                </summary>
                <ul className="divide-y divide-border/50 bg-background/40">
                  {flags.map((key) => (
                    <li
                      key={key}
                      className="flex items-center justify-between gap-3 px-4 py-2"
                    >
                      <button
                        type="button"
                        onClick={() => {
                          setFlag(key);
                          setStatus("");
                          changePeople(false);
                        }}
                        className="min-w-0 text-left font-mono text-13 [overflow-wrap:anywhere] hover:underline"
                        title={translateUi("Show everyone for this flag")}
                      >
                        {key}
                      </button>
                      {badge(key)}
                    </li>
                  ))}
                </ul>
              </details>
            );
          })}
        </div>
      )}
      {page && (cursors.length > 0 || page.next_cursor) && (
        <div className="flex flex-wrap items-center justify-between gap-2 border-t border-border/60 p-3">
          <span className="text-13 text-muted-foreground">
            {translateUi("Page {{page}} · Flag filters apply to this page", {
              page: cursors.length + 1,
            })}
          </span>
          <div className="flex gap-2">
            <Button
              size="sm"
              disabled={!cursors.length}
              onClick={() => setCursors(cursors.slice(0, -1))}
            >
              {translateUi("Previous")}
            </Button>
            <Button
              size="sm"
              disabled={!page.next_cursor}
              onClick={() =>
                page.next_cursor && setCursors([...cursors, page.next_cursor])
              }
            >
              {translateUi("Next")}
            </Button>
          </div>
        </div>
      )}
    </section>
  );
}
