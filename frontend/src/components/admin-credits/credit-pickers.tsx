import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { Label, FieldHelp } from "@/components/ui/label";
import { Button } from "@/components/ui/button";
import { useDeferredValue, useEffect, useMemo, useState } from "react";
import { Search } from "lucide-react";
import { useGroups } from "@/hooks/use-rbac";
import { useAdminUsers } from "@/hooks/use-admin";
import { resolveServiceBillingMetric } from "@/lib/billing-units";
import type { AdminUser } from "@/types/admin";
import type { DownstreamService } from "@/types/api";
import { Badge } from "@/components/ui/badge";
import { Checkbox } from "@/components/ui/checkbox";
import { Input } from "@/components/ui/input";

export function UserPicker({
  selected,
  onChange,
  onBlockedChange,
}: {
  readonly onBlockedChange?: (blocked: boolean) => void;
  readonly selected: readonly string[];
  readonly onChange: (ids: string[]) => void;
}) {
  useUiTranslation();
  const [search, setSearch] = useState("");
  const deferredSearch = useDeferredValue(search.trim());
  const peopleQuery = useAdminUsers(
    1,
    100,
    deferredSearch || undefined,
    "person",
  );
  const organizationsQuery = useAdminUsers(
    1,
    100,
    deferredSearch || undefined,
    "org",
  );
  const users = useMemo(() => {
    const byId = new Map<string, AdminUser>();
    for (const user of [
      ...(peopleQuery.data?.users ?? []),
      ...(organizationsQuery.data?.users ?? []),
    ]) {
      if (user.is_active) byId.set(user.id, user);
    }
    return [...byId.values()];
  }, [organizationsQuery.data?.users, peopleQuery.data?.users]);
  const filtered = useMemo(() => {
    const needle = search.trim().toLowerCase();
    return needle
      ? users.filter((user) =>
          `${user.display_name ?? ""} ${user.email} ${user.slug ?? ""}`
            .toLowerCase()
            .includes(needle),
        )
      : users;
  }, [search, users]);
  const loading = peopleQuery.isFetching || organizationsQuery.isFetching;
  const failed = peopleQuery.isError || organizationsQuery.isError;
  useEffect(() => {
    onBlockedChange?.(failed || loading);
  }, [onBlockedChange, failed, loading]);

  return (
    <div className="flex min-h-0 flex-col overflow-hidden rounded-lg border border-border">
      <div className="relative shrink-0 border-b border-border">
        <Search className="absolute left-3 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-muted-foreground" />
        <Input
          value={search}
          onChange={(event) => setSearch(event.target.value)}
          placeholder={translateUi("Search owners")}
          className="border-0 pl-9 focus-visible:ring-0"
        />
      </div>
      <div className="min-h-0 max-h-48 flex-1 overflow-y-auto overscroll-contain p-1">
        {selected
          .filter((id) => !filtered.some((user) => user.id === id))
          .map((id) => (
            <Label
              key={id}
              className="flex items-center gap-3 px-2 py-2"
            >
              <Checkbox
                checked
                onCheckedChange={() =>
                  onChange(selected.filter((value) => value !== id))
                }
              />
              <span>{translateUi("Selected owner:")}{" "}
                {users.find((user) => user.id === id)?.display_name ||
                  users.find((user) => user.id === id)?.email ||
                  id}{" "}{translateUi("(outside current results)")}</span>
            </Label>
          ))}
        {filtered.map((user) => {
          const checked = selected.includes(user.id);
          return (
            <Label
              key={user.id}
              className="flex cursor-pointer items-center gap-3 rounded-md px-2 py-2 hover:bg-muted/50"
            >
              <Checkbox
                checked={checked}
                onCheckedChange={(value) =>
                  onChange(
                    value === true
                      ? [...selected, user.id]
                      : selected.filter((id) => id !== user.id),
                  )
                }
              />
              <span className="min-w-0 flex-1">
                <span className="block truncate">
                  {user.display_name || user.slug || user.email}
                </span>
                <FieldHelp className="block truncate text-muted-foreground">
                  {user.slug ? translateUi("Organization / {{value1}}", { value1: user.slug }) : user.email}
                </FieldHelp>
              </span>
            </Label>
          );
        })}
        {failed ? (
          <p role="alert" className="p-3 text-14 text-destructive">{translateUi("Owners could not be loaded.")}{" "}
            <Button
              type="button"
              variant="outline"
              size="sm"
              onClick={() => {
                void peopleQuery.refetch();
                void organizationsQuery.refetch();
              }}
            >{translateUi("Retry owners")}</Button>
          </p>
        ) : null}
        {filtered.length === 0 && !loading && !failed ? (
          <p className="px-3 py-6 text-center text-14 text-muted-foreground">{translateUi("No owners found.")}</p>
        ) : null}
        {loading ? (
          <p className="px-3 py-3 text-center text-13 text-muted-foreground">{translateUi("Searching...")}</p>
        ) : null}
      </div>
      <div className="shrink-0 border-t border-border px-3 py-1.5 text-13 text-muted-foreground">
        {selected.length}{translateUi(" selected")}</div>
    </div>
  );
}

export function ServicePicker({
  services,
  selected,
  onChange,
  multiple = false,
}: {
  readonly services: readonly DownstreamService[];
  readonly selected: readonly string[];
  readonly onChange: (ids: string[]) => void;
  readonly multiple?: boolean;
}) {
  useUiTranslation();
  const [search, setSearch] = useState("");
  const filtered = useMemo(() => {
    const needle = search.trim().toLowerCase();
    return services.filter(
      (service) =>
        service.is_active &&
        (!needle ||
          `${service.name} ${service.slug}`.toLowerCase().includes(needle)),
    );
  }, [search, services]);

  return (
    <div className="flex min-h-0 flex-col overflow-hidden rounded-lg border border-border">
      <div className="relative shrink-0 border-b border-border">
        <Search className="absolute left-3 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-muted-foreground" />
        <Input
          value={search}
          onChange={(event) => setSearch(event.target.value)}
          placeholder={translateUi("Search services")}
          className="border-0 pl-9 focus-visible:ring-0"
        />
      </div>
      <div className="min-h-0 max-h-44 flex-1 overflow-y-auto overscroll-contain p-1">
        {selected
          .filter((id) => !filtered.some((service) => service.id === id))
          .map((id) => (
            <Label
              key={id}
              className="flex items-center gap-3 px-2 py-2"
            >
              <Checkbox
                checked
                onCheckedChange={() =>
                  onChange(selected.filter((value) => value !== id))
                }
              />
              <span>{translateUi("Selected service:")}{" "}
                {services.find((service) => service.id === id)?.name ?? id}{" "}{translateUi("(outside current results)")}</span>
            </Label>
          ))}
        {filtered.map((service) => {
          const checked = selected.includes(service.id);
          const metric = resolveServiceBillingMetric(service);
          return (
            <Label
              key={service.id}
              className="flex cursor-pointer items-center gap-3 rounded-md px-2 py-2 hover:bg-muted/50"
            >
              <Checkbox
                checked={checked}
                onCheckedChange={(value) =>
                  onChange(
                    value === true
                      ? multiple
                        ? [...selected, service.id]
                        : [service.id]
                      : selected.filter((id) => id !== service.id),
                  )
                }
              />
              <span className="min-w-0 flex-1">
                <span className="block truncate">
                  {service.name}
                </span>
                <FieldHelp className="block truncate text-muted-foreground">
                  {service.slug}
                </FieldHelp>
              </span>
              <Badge variant="secondary" className="shrink-0">
                {metric}
              </Badge>
            </Label>
          );
        })}
        {filtered.length === 0 ? (
          <p className="px-3 py-6 text-center text-14 text-muted-foreground">{translateUi("No services found.")}</p>
        ) : null}
      </div>
    </div>
  );
}

type MemberPickerProps = {
  readonly onBlockedChange?: (blocked: boolean) => void;
  readonly selected: readonly string[];
  readonly onChange: (ids: string[]) => void;
};

export function OrgPicker(props: MemberPickerProps) {
  useUiTranslation();
  const [search, setSearch] = useState("");
  const deferredSearch = useDeferredValue(search.trim());
  const query = useAdminUsers(1, 100, deferredSearch || undefined, "org");
  const items = (query.data?.users ?? [])
    .filter((user) => user.is_active)
    .map((user) => ({
      id: user.id,
      name: user.display_name || user.slug || user.email,
      detail: user.slug ?? user.email,
    }));
  return (
    <MemberPicker
      {...props}
      kind="organization"
      items={items}
      search={search}
      onSearch={setSearch}
      loading={query.isFetching}
      error={query.isError}
      retry={() => void query.refetch()}
    />
  );
}

export function PersonPicker(props: MemberPickerProps) {
  useUiTranslation();
  const [search, setSearch] = useState("");
  const deferredSearch = useDeferredValue(search.trim());
  const query = useAdminUsers(1, 100, deferredSearch || undefined, "person");
  return (
    <MemberPicker
      {...props}
      kind="person"
      items={(query.data?.users ?? [])
        .filter((user) => user.is_active)
        .map((user) => ({
          id: user.id,
          name: user.display_name || user.email,
          detail: user.email,
        }))}
      search={search}
      onSearch={setSearch}
      loading={query.isFetching}
      error={query.isError}
      retry={() => void query.refetch()}
    />
  );
}

export function GroupPicker(props: MemberPickerProps) {
  useUiTranslation();
  const [search, setSearch] = useState("");
  const query = useGroups();
  const items = (query.data?.groups ?? []).map((group) => ({
    id: group.id,
    name: group.name,
    detail: `${group.slug} · ${String(group.member_count)} members`,
  }));
  return (
    <MemberPicker
      {...props}
      kind="group"
      items={items}
      search={search}
      onSearch={setSearch}
      loading={query.isFetching}
      error={query.isError}
      retry={() => void query.refetch()}
    />
  );
}

function MemberPicker({
  selected,
  onChange,
  kind,
  items,
  search,
  onSearch,
  loading,
  error,
  retry,
  onBlockedChange,
}: MemberPickerProps & {
  readonly kind: "organization" | "group" | "person";
  readonly items: readonly { id: string; name: string; detail: string }[];
  readonly search: string;
  readonly onSearch: (value: string) => void;
  readonly loading: boolean;
  readonly error: boolean;
  readonly retry: () => void;
}) {
  useUiTranslation();
  useEffect(() => {
    onBlockedChange?.(error || loading);
  }, [onBlockedChange, error, loading]);
  const needle = search.trim().toLowerCase();
  const filtered = items.filter((item) =>
    `${item.name} ${item.detail}`.toLowerCase().includes(needle),
  );
  return (
    <div className="flex min-h-0 flex-col overflow-hidden rounded-lg border border-border">
      <div className="relative shrink-0 border-b border-border">
        <Search className="absolute left-3 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-muted-foreground" />
        <Input
          value={search}
          onChange={(event) => onSearch(event.target.value)}
          placeholder={
            kind === "organization"
              ? translateUi("Search organizations")
              : kind === "group"
                ? translateUi("Search groups")
                : translateUi("Search people")
          }
          className="border-0 pl-9 focus-visible:ring-0"
        />
      </div>
      <div className="min-h-0 max-h-48 flex-1 overflow-y-auto overscroll-contain p-1">
        {selected
          .filter((id) => !filtered.some((item) => item.id === id))
          .map((id) => (
            <Label
              key={id}
              className="flex items-center gap-3 px-2 py-2"
            >
              <Checkbox
                checked
                onCheckedChange={() =>
                  onChange(selected.filter((value) => value !== id))
                }
              />
              <span>{translateUi("Selected ")}{kind}:{" "}
                {items.find((item) => item.id === id)?.name ?? id}{translateUi(" (outside current results)")}</span>
            </Label>
          ))}
        {filtered.map((item) => (
          <Label
            key={item.id}
            className="flex cursor-pointer items-center gap-3 rounded-md px-2 py-2 hover:bg-muted/50"
          >
            <Checkbox
              checked={selected.includes(item.id)}
              onCheckedChange={(checked) =>
                onChange(
                  checked === true
                    ? [...selected, item.id]
                    : selected.filter((id) => id !== item.id),
                )
              }
            />
            <span className="min-w-0 flex-1">
              <span className="block truncate">
                {item.name}
              </span>
              <FieldHelp className="block truncate text-muted-foreground">
                {item.detail}
              </FieldHelp>
            </span>
          </Label>
        ))}
        {error ? (
          <p role="alert" className="px-3 py-3 text-14 text-destructive">{translateUi("Failed to load ")}{kind}s.{" "}
            <Button type="button" variant="outline" size="sm" onClick={retry}>{translateUi("Retry ")}{kind}s
            </Button>
          </p>
        ) : null}
        {!error && !loading && filtered.length === 0 ? (
          <p className="px-3 py-6 text-center text-14 text-muted-foreground">{translateUi("No ")}{kind}{translateUi("s found.")}</p>
        ) : null}
        {loading ? (
          <p className="px-3 py-3 text-center text-13 text-muted-foreground">{translateUi("Searching...")}</p>
        ) : null}
      </div>
      <div className="shrink-0 border-t border-border px-3 py-1.5 text-13 text-muted-foreground">
        {selected.length}{translateUi(" selected")}</div>
    </div>
  );
}
