import { appIssuerHint, tokenIssuerHint } from "@/lib/token-issuer";
import { TokenIssuerSelect } from "@/components/shared/token-issuer-select";
import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { translateErrorMessage } from "@/lib/error-messages";
import { useCallback, useEffect, useRef, useState } from "react";
import { useNavigate, useSearch } from "@tanstack/react-router";
import {
  useAdminOAuthClients,
  useBrokerSettings,
  useUpdateAdminOAuthClient,
  useUpdateBrokerSettings,
} from "@/hooks/use-admin-oauth-clients";
import { ApiError } from "@/lib/api-client";
import { cn, formatDate } from "@/lib/utils";
import { canAdminWrite } from "@/types/api";
import type {
  AdminOAuthClient,
  AdminOAuthClientFilterKey,
  AdminOAuthClientFilterSelections,
  AdminOAuthClientListParams,
  AdminOAuthClientPerPage,
  AdminOAuthClientSearchFieldKey,
  AdminOAuthClientSearchState,
  AdminOAuthClientSort,
  BrokerSettingsResponse,
  BrokerPolicyField,
  UpdateAdminOAuthClientRequest,
  UpdateBrokerSettingsRequest,
} from "@/types/admin";
import type { DataTableSearchApplyMode } from "@/types/data-table";
import { useAuthStore } from "@/stores/auth-store";
import { PageHeader } from "@/components/shared/page-header";
import { Skeleton } from "@/components/ui/skeleton";
import { Button } from "@/components/ui/button";
import { Badge } from "@/components/ui/badge";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import {
  Popover,
  PopoverContent,
  PopoverTrigger,
} from "@/components/ui/popover";
import {
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
} from "@/components/ui/card";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { useAppForm } from "@/components/ui/form";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Switch } from "@/components/ui/switch";
import {
  Table,
  TableBody,
  TableCell,
  TableHeader,
  TableRow,
} from "@/components/ui/table";
import {
  AlertTriangle,
  ChevronLeft,
  ChevronRight,
  KeyRound,
  Loader2,
  RotateCcw,
} from "lucide-react";
import { toast } from "sonner";
import {
  ADMIN_OAUTH_CLIENT_DEFAULT_PER_PAGE,
  ADMIN_OAUTH_CLIENT_PER_PAGE_OPTIONS,
  adminOAuthClientCustomFilterPatch,
  adminOAuthClientFilterPatch,
  getAppliedAdminOAuthClientFilters,
  getAdminOAuthClientCustomValues,
  getAdminOAuthClientFilterFields,
  getAdminOAuthClientFilterValues,
  getAdminOAuthClientSearchFields,
  getAdminOAuthClientSearchFilters,
  isAdminOAuthClientDateFilterValid,
  normalizeAdminOAuthClientSearch,
  parseAdminOAuthClientSearchFilters,
  updateAdminOAuthClientSearchFilters,
} from "@/lib/admin-oauth-clients";
import {
  DataTableControls,
  DataTableFilterChips,
  DataTableFilterPopover,
  DataTableSearch,
} from "@/components/data-table/data-table-controls";
import {
  DATA_TABLE_CLASS_NAME,
  DataTableBadgeCell,
  DataTableCellShell,
  DataTableColumnHeader,
  nextDataTableSort,
  useDataTableColumns,
  type DataTableColumn,
} from "@/components/data-table/data-table-columns";

type ClientAction = {
  readonly client: AdminOAuthClient;
  readonly data: UpdateAdminOAuthClientRequest;
  readonly title: string;
  readonly description: string;
  readonly confirmLabel: string;
};

type BrokerSettingKey = keyof UpdateBrokerSettingsRequest;

type SettingAction = {
  readonly field: BrokerSettingKey;
  readonly value: boolean | null;
  readonly title: string;
  readonly description: string;
  readonly confirmLabel: string;
};

const SETTING_LABELS: Record<BrokerSettingKey, string> = {
  get broker_require_sender_constraint() { return translateUi("Require sender constraint"); },
  get broker_require_admin_capability() { return translateUi("Require admin broker capability"); },
};

const BROKER_BINDING_SCOPE = "urn:nyxid:scope:broker_binding";
const DEFAULT_SORT: AdminOAuthClientSort = "-created_at";

const FALLBACK_SORTS: readonly AdminOAuthClientSort[] = [
  "-created_at",
  "created_at",
  "client_name",
  "-client_name",
  "client_type",
  "-client_type",
  "created_by",
  "-created_by",
  "broker",
  "-broker",
  "allowed_scopes",
  "-allowed_scopes",
  "-is_active",
  "is_active",
];

type OAuthClientSortField =
  | "client_name"
  | "client_type"
  | "created_by"
  | "broker"
  | "is_active"
  | "allowed_scopes"
  | "created_at";

const OAUTH_CLIENT_COLUMNS: readonly DataTableColumn<OAuthClientSortField>[] = [
  {
    field: "client_name",
    get label() { return translateUi("Client"); },
    defaultWidth: 260,
  },
  {
    field: "client_type",
    get label() { return translateUi("Type"); },
    defaultWidth: 140,
  },
  {
    field: "created_by",
    get label() { return translateUi("Created By"); },
    defaultWidth: 200,
    cellClassName: "font-mono text-13 text-muted-foreground",
  },
  {
    field: "broker",
    get label() { return translateUi("Broker"); },
    defaultWidth: 280,
  },
  {
    field: "is_active",
    get label() { return translateUi("Status"); },
    defaultWidth: 170,
  },
  {
    field: "allowed_scopes",
    get label() { return translateUi("Allowed Scopes"); },
    defaultWidth: 320,
  },
  {
    field: "created_at",
    get label() { return translateUi("Created"); },
    defaultWidth: 190,
    cellClassName: "whitespace-nowrap text-14 text-muted-foreground",
  },
];

/** Bump the version suffix when a change makes stored layouts unreadable. */
const COLUMN_PREFERENCES_KEY = "nyxid.table.admin-oauth-clients.columns.v1";

const DEFAULT_COLUMN_SORT: Record<OAuthClientSortField, AdminOAuthClientSort> =
  {
    client_name: "client_name",
    client_type: "client_type",
    created_by: "created_by",
    broker: "-broker",
    is_active: "-is_active",
    allowed_scopes: "allowed_scopes",
    created_at: "-created_at",
  };

type OAuthClientSearchEditTarget =
  | { readonly kind: "all"; readonly value: string }
  | {
      readonly kind: "field";
      readonly field: AdminOAuthClientSearchFieldKey;
      readonly value: string;
    };

export function AdminOAuthClientsPage() {
  useUiTranslation();
  const navigate = useNavigate();
  const routeSearch = useSearch({
    strict: false,
  }) as AdminOAuthClientSearchState;
  const currentUser = useAuthStore((s) => s.user);
  const canWrite = canAdminWrite(currentUser);
  const {
    order: columnOrder,
    announcement: columnAnnouncement,
    resizingColumn,
    tableRef,
    tableStyle,
    columnStyle,
    isDefaultLayout: isDefaultColumnLayout,
    resetLayout: resetColumnLayout,
    headerProps: columnHeaderProps,
    cellProps: columnCellProps,
  } = useDataTableColumns(OAUTH_CLIENT_COLUMNS, COLUMN_PREFERENCES_KEY);
  const appliedSearch = routeSearch.search ?? "";
  const [searchDraft, setSearchDraft] = useState("");
  const [selectedSearchField, setSelectedSearchField] =
    useState<AdminOAuthClientSearchFieldKey | null>(null);
  const [editingSearch, setEditingSearch] =
    useState<OAuthClientSearchEditTarget | null>(null);
  const previousSearchRouteRef = useRef(
    `${routeSearch.search ?? ""}\u0000${routeSearch.search_filters ?? ""}`,
  );
  const [directoryClient, setDirectoryClient] = useState<AdminOAuthClient | null>(null);
  const [pendingClientAction, setPendingClientAction] =
    useState<ClientAction | null>(null);
  const [pendingSettingAction, setPendingSettingAction] =
    useState<SettingAction | null>(null);
  const [filterPopoverOpen, setFilterPopoverOpen] = useState(false);
  const [selectedFilterKey, setSelectedFilterKey] =
    useState<AdminOAuthClientFilterKey>("is_active");
  const searchInputRef = useRef<HTMLInputElement>(null);

  const listParams: AdminOAuthClientListParams = {
    page: routeSearch.page ?? 1,
    per_page: routeSearch.per_page ?? ADMIN_OAUTH_CLIENT_DEFAULT_PER_PAGE,
    search: routeSearch.search,
    search_filters: routeSearch.search_filters,
    custom_filters: routeSearch.custom_filters,
    client_type: routeSearch.client_type,
    creator_type: routeSearch.creator_type,
    broker: routeSearch.broker,
    is_active: routeSearch.is_active,
    scope: routeSearch.scope,
    created_dates: routeSearch.created_dates,
    created_from: routeSearch.created_from,
    created_to: routeSearch.created_to,
    sort: routeSearch.sort ?? DEFAULT_SORT,
  };

  const { data, isLoading, isFetching, isPlaceholderData, error, refetch } =
    useAdminOAuthClients(listParams);
  const {
    data: brokerSettings,
    isLoading: settingsLoading,
    error: settingsError,
  } = useBrokerSettings(canWrite);
  const updateClient = useUpdateAdminOAuthClient();
  const updateSettings = useUpdateBrokerSettings();

  const clients = data?.clients ?? [];
  const total = data?.total ?? 0;
  const totalPages = Math.max(1, Math.ceil(total / listParams.per_page));
  const displayedPage = data?.page ?? listParams.page;
  const displayedPerPage = data?.per_page ?? listParams.per_page;
  const displayedTotalPages = Math.max(1, Math.ceil(total / displayedPerPage));
  const filterOptions = data?.filter_options;
  const filterFields = getAdminOAuthClientFilterFields(filterOptions);
  const searchFields = getAdminOAuthClientSearchFields(filterOptions);
  const appliedSearchFilters = getAdminOAuthClientSearchFilters(listParams);
  const appliedStructuredFilters = getAppliedAdminOAuthClientFilters(
    filterFields,
    listParams,
  );
  const filterSelections: AdminOAuthClientFilterSelections = {};
  const customFilterSelections: AdminOAuthClientFilterSelections = {};
  for (const field of filterFields) {
    filterSelections[field.key] = getAdminOAuthClientFilterValues(
      listParams,
      field.key,
    );
    customFilterSelections[field.key] = getAdminOAuthClientCustomValues(
      listParams,
      field.key,
    );
  }
  const availableSorts = new Set(filterOptions?.sorts ?? FALLBACK_SORTS);
  const hasActiveFilters = Boolean(
    listParams.search ||
    appliedSearchFilters.length > 0 ||
    appliedStructuredFilters.length > 0,
  );

  const updateListSearch = useCallback(
    (patch: Partial<AdminOAuthClientSearchState>, replace = false) => {
      void navigate({
        to: "/admin/oauth-clients",
        search: (previous) =>
          normalizeAdminOAuthClientSearch({ ...previous, ...patch }),
        replace,
      });
    },
    [navigate],
  );

  useEffect(() => {
    if (!isPlaceholderData && total > 0 && listParams.page > totalPages) {
      updateListSearch({ page: totalPages }, true);
    }
  }, [isPlaceholderData, listParams.page, total, totalPages, updateListSearch]);

  useEffect(() => {
    const nextRoute = `${routeSearch.search ?? ""}\u0000${
      routeSearch.search_filters ?? ""
    }`;
    if (nextRoute === previousSearchRouteRef.current) return;
    previousSearchRouteRef.current = nextRoute;
    const resetTimer = window.setTimeout(() => {
      setSearchDraft("");
      setEditingSearch(null);
    }, 0);
    return () => window.clearTimeout(resetTimer);
  }, [routeSearch.search, routeSearch.search_filters]);

  function clearSearchAndFilters() {
    updateListSearch({
      page: undefined,
      search: undefined,
      search_filters: undefined,
      custom_filters: undefined,
      client_type: undefined,
      creator_type: undefined,
      broker: undefined,
      is_active: undefined,
      scope: undefined,
      created_dates: undefined,
      created_from: undefined,
      created_to: undefined,
    });
  }

  function focusSearchInput() {
    window.requestAnimationFrame(() => {
      searchInputRef.current?.focus();
      searchInputRef.current?.select();
    });
  }

  function cancelSearchDraft() {
    setSearchDraft("");
    setEditingSearch(null);
  }

  function removeScopedSearchValue(
    field: AdminOAuthClientSearchFieldKey,
    value: string,
    navigate = true,
  ): string | undefined {
    const current = parseAdminOAuthClientSearchFilters(
      listParams.search_filters,
    );
    const values =
      current
        ?.find((group) => group.field === field)
        ?.values.filter(
          (item) => item.toLocaleLowerCase() !== value.toLocaleLowerCase(),
        ) ?? [];
    const next = updateAdminOAuthClientSearchFilters(
      listParams.search_filters,
      field,
      values.length > 0 ? values : undefined,
    );
    if (navigate) {
      updateListSearch({ page: undefined, search_filters: next });
      if (
        editingSearch?.kind === "field" &&
        editingSearch.field === field &&
        editingSearch.value.toLocaleLowerCase() === value.toLocaleLowerCase()
      ) {
        cancelSearchDraft();
      }
    }
    return next;
  }

  function applySearchDraft(mode: DataTableSearchApplyMode) {
    const term = searchDraft.trim();
    if (!term) return;

    let nextLegacySearch = listParams.search;
    let nextScopedSearch = listParams.search_filters;
    if (editingSearch?.kind === "all") {
      nextLegacySearch = undefined;
    } else if (editingSearch?.kind === "field") {
      const current = parseAdminOAuthClientSearchFilters(nextScopedSearch);
      const remaining =
        current
          ?.find((group) => group.field === editingSearch.field)
          ?.values.filter(
            (value) =>
              value.toLocaleLowerCase() !==
              editingSearch.value.toLocaleLowerCase(),
          ) ?? [];
      nextScopedSearch = updateAdminOAuthClientSearchFilters(
        nextScopedSearch,
        editingSearch.field,
        remaining.length > 0 ? remaining : undefined,
      );
    }

    if (selectedSearchField === null) {
      nextLegacySearch = term;
    } else {
      const current =
        parseAdminOAuthClientSearchFilters(nextScopedSearch) ?? [];
      const values =
        current.find((group) => group.field === selectedSearchField)?.values ??
        [];
      const duplicate = values.some(
        (value) => value.toLocaleLowerCase() === term.toLocaleLowerCase(),
      );
      const nextValues = duplicate ? values : [...values, term];
      const encoded = updateAdminOAuthClientSearchFilters(
        nextScopedSearch,
        selectedSearchField,
        nextValues,
      );
      if (!encoded) {
        toast.error(translateErrorMessage("Search supports up to 8 values per field and 32 overall"));
        return;
      }
      nextScopedSearch = encoded;
    }

    updateListSearch({
      page: undefined,
      search: nextLegacySearch,
      search_filters: nextScopedSearch,
    });
    cancelSearchDraft();
    if (mode === "submit") {
      setSelectedSearchField(null);
      focusSearchInput();
    }
  }

  function editLegacySearch() {
    setSelectedSearchField(null);
    setSearchDraft(appliedSearch);
    setEditingSearch({ kind: "all", value: appliedSearch });
    focusSearchInput();
  }

  function editScopedSearchValue(
    field: AdminOAuthClientSearchFieldKey,
    value: string,
  ) {
    setSelectedSearchField(field);
    setSearchDraft(value);
    setEditingSearch({ kind: "field", field, value });
    focusSearchInput();
  }

  function applyStructuredFilters(
    selections: AdminOAuthClientFilterSelections,
    customSelections: AdminOAuthClientFilterSelections,
  ) {
    const patch: Partial<AdminOAuthClientSearchState> = { page: undefined };
    for (const field of filterFields) {
      const fieldPatch = adminOAuthClientFilterPatch(
        field.key,
        selections[field.key],
      );
      if (!fieldPatch) return;
      Object.assign(patch, fieldPatch);
    }
    Object.assign(patch, adminOAuthClientCustomFilterPatch(customSelections));
    updateListSearch(patch);
  }

  function removeStructuredFilter(
    key: AdminOAuthClientFilterKey,
    custom: boolean,
  ) {
    if (custom) {
      const remaining = { ...customFilterSelections, [key]: undefined };
      updateListSearch({
        page: undefined,
        ...adminOAuthClientCustomFilterPatch(remaining),
      });
      return;
    }
    const patch = adminOAuthClientFilterPatch(key, undefined);
    if (patch) updateListSearch({ page: undefined, ...patch });
  }

  function editStructuredFilter(key: AdminOAuthClientFilterKey) {
    setSelectedFilterKey(key);
    setFilterPopoverOpen(true);
  }

  function updateSort(sort: AdminOAuthClientSort) {
    updateListSearch({
      page: undefined,
      sort: sort === DEFAULT_SORT ? undefined : sort,
    });
  }

  function canSortColumn(field: OAuthClientSortField) {
    return (
      availableSorts.has(field as AdminOAuthClientSort) &&
      availableSorts.has(`-${field}` as AdminOAuthClientSort)
    );
  }

  function stageBrokerCapability(client: AdminOAuthClient, enabled: boolean) {
    const removingLegacyScope =
      !enabled &&
      client.allowed_scopes.split(/\s+/).includes(BROKER_BINDING_SCOPE);
    const data: UpdateAdminOAuthClientRequest = enabled
      ? { broker_capability_enabled: true }
      : {
          broker_capability_enabled: false,
          allowed_scopes: removeBrokerBindingScope(client.allowed_scopes),
        };

    setPendingClientAction({
      client,
      data,
      title: enabled ? "Enable broker capability" : "Disable broker capability",
      description: enabled
        ? "This grants this app durable act-as-user broker capability. Only enable it for a reviewed OAuth client."
        : removingLegacyScope
          ? "This clears the admin broker flag and removes the legacy broker-binding scope so this app no longer remains broker-capable through scope-triggered compatibility."
          : "This removes durable act-as-user broker capability from this OAuth client.",
      confirmLabel: enabled ? "Enable capability" : "Disable capability",
    });
  }

  function stageActive(client: AdminOAuthClient, isActive: boolean) {
    setPendingClientAction({
      client,
      data: { is_active: isActive },
      title: isActive ? "Activate OAuth client" : "Deactivate OAuth client",
      description: isActive
        ? "This allows the OAuth client to participate in new authorization and token flows."
        : "This deactivates the OAuth client and clears its existing consents, refresh tokens, and pending authorization codes.",
      confirmLabel: isActive ? "Activate client" : "Deactivate client",
    });
  }

  async function confirmClientAction() {
    if (!pendingClientAction) return;
    try {
      await updateClient.mutateAsync({
        clientId: pendingClientAction.client.id,
        data: pendingClientAction.data,
      });
      toast.success(translateUi("OAuth client updated"));
      setPendingClientAction(null);
    } catch (err) {
      toast.error(
        translateErrorMessage(err instanceof ApiError ? err.message : "Failed to update OAuth client"),
      );
    }
  }

  function stageSetting(field: BrokerSettingKey, value: boolean | null) {
    const label = SETTING_LABELS[field];
    const isReset = value === null;
    const enabled = value === true;
    const description =
      field === "broker_require_sender_constraint"
        ? settingSenderConstraintCopy(value)
        : settingAdminCapabilityCopy(value);

    setPendingSettingAction({
      field,
      value,
      title: isReset
        ? `Reset ${label}`
        : `${enabled ? "Enable" : "Disable"} ${label}`,
      description,
      confirmLabel: isReset
        ? "Reset to env default"
        : enabled
          ? "Enable setting"
          : "Disable setting",
    });
  }

  async function confirmSettingAction() {
    if (!pendingSettingAction) return;
    try {
      await updateSettings.mutateAsync({
        [pendingSettingAction.field]: pendingSettingAction.value,
      });
      toast.success(translateUi("Broker settings updated"));
      setPendingSettingAction(null);
    } catch (err) {
      toast.error(
        translateErrorMessage(err instanceof ApiError
          ? err.message
          : "Failed to update broker settings"),
      );
    }
  }

  function renderOAuthClientCell(
    client: AdminOAuthClient,
    field: OAuthClientSortField,
  ): React.ReactNode {
    switch (field) {
      case "client_name":
        return (
          <div className="min-w-0 space-y-1">
            <p
              className="line-clamp-2 break-words type-row-title text-foreground"
              title={client.client_name}
            >
              {client.client_name}
            </p>
            <p
              className="line-clamp-2 break-all font-mono text-13 text-muted-foreground"
              title={client.id}
            >
              {client.id}
            </p>
            {canWrite && (
              <Button
                type="button"
                variant="outline"
                size="sm"
                onClick={() => setDirectoryClient(client)}
              >
                {translateUi("Directory and events")}
              </Button>
            )}
            {canWrite && (
              <TokenIssuerSelect
                followsAddress
                issuers={client.available_issuers}
                recommended={client.recommended_issuer}
                value={client.token_issuer}
                disabled={isFetching || updateClient.isPending}
                onChange={(issuer) => setPendingClientAction({
                  client,
                  data: { token_issuer: issuer },
                  title: translateUi("Issuer in tokens"),
                  description: issuer
                    ? `${issuer} ${tokenIssuerHint()}`
                    : appIssuerHint(client.recommended_issuer),
                  confirmLabel: translateUi("Save"),
                })}
              />
            )}
          </div>
        );
      case "client_type":
        return (
          <DataTableBadgeCell>
            <Badge variant="secondary">{client.client_type}</Badge>
          </DataTableBadgeCell>
        );
      case "created_by":
        return (
          <span
            className="line-clamp-2 break-all"
            title={client.created_by ?? translateUi("ownerless")}
          >
            {client.created_by ?? translateUi("ownerless")}
          </span>
        );
      case "broker":
        return canWrite ? (
          <div className="flex items-center gap-2.5">
            <Switch
              aria-label={translateUi("Toggle broker capability for {{value1}} ({{value2}})", { value1: client.client_name, value2: client.id })}
              checked={client.broker_capability_effective}
              disabled={
                isFetching ||
                (updateClient.isPending &&
                  updateClient.variables?.clientId === client.id)
              }
              onCheckedChange={(checked) =>
                stageBrokerCapability(client, checked)
              }
            />
            <span className="whitespace-nowrap type-secondary-emphasis text-foreground">
              {client.broker_capability_effective
                ? translateUi("Broker enabled")
                : translateUi("No broker")}
            </span>
            <BrokerSourceBadge source={client.broker_capability_source} />
          </div>
        ) : (
          <div className="flex items-center gap-2">
            <ClientStateBadge
              active={client.broker_capability_effective}
              activeLabel={translateUi("Broker enabled")}
              inactiveLabel={translateUi("No broker")}
            />
            <BrokerSourceBadge source={client.broker_capability_source} />
          </div>
        );
      case "is_active":
        return canWrite ? (
          <div className="flex items-center gap-2.5">
            <Switch
              aria-label={translateUi("Toggle active status for {{value1}} ({{value2}})", { value1: client.client_name, value2: client.id })}
              checked={client.is_active}
              disabled={
                isFetching ||
                (updateClient.isPending &&
                  updateClient.variables?.clientId === client.id)
              }
              onCheckedChange={(checked) => stageActive(client, checked)}
            />
            <span className="whitespace-nowrap type-secondary-emphasis text-foreground">
              {client.is_active ? translateUi("Active") : translateUi("Inactive")}
            </span>
          </div>
        ) : (
          <ClientStateBadge
            active={client.is_active}
            activeLabel={translateUi("Active")}
            inactiveLabel={translateUi("Inactive")}
          />
        );
      case "allowed_scopes":
        return <ScopeList scopes={client.allowed_scopes} />;
      case "created_at":
        return formatDate(client.created_at);
    }
  }

  return (
    <div className="space-y-8">
      <PageHeader
        title={translateUi("OAuth Clients")}
        description={translateUi("Manage platform OAuth clients, including dynamic registrations used by broker-capable apps.")}
      />

      {canWrite && (
        <BrokerSettingsSection
          settings={brokerSettings}
          isLoading={settingsLoading}
          error={settingsError}
          onStage={stageSetting}
          disabled={updateSettings.isPending}
        />
      )}

      <section
        className="m-0 overflow-hidden rounded-lg border border-border/60 bg-card"
        aria-label={translateUi("OAuth clients")}
      >
        <DataTableControls
          search={
            <DataTableSearch
              fields={searchFields}
              value={searchDraft}
              selectedField={selectedSearchField}
              inputRef={searchInputRef}
              ariaLabel={translateUi("Search OAuth clients")}
              onValueChange={setSearchDraft}
              onFieldChange={setSelectedSearchField}
              onApply={applySearchDraft}
              onCancel={cancelSearchDraft}
            />
          }
          filter={
            <DataTableFilterPopover
              fields={filterFields}
              values={filterSelections}
              customValues={customFilterSelections}
              open={filterPopoverOpen}
              selectedKey={selectedFilterKey}
              activeCount={
                appliedStructuredFilters.length +
                appliedSearchFilters.length +
                (appliedSearch ? 1 : 0)
              }
              validateValues={(field, values) =>
                field.value_type !== "date" ||
                isAdminOAuthClientDateFilterValid(values)
              }
              onOpenChange={setFilterPopoverOpen}
              onSelectField={setSelectedFilterKey}
              onApply={applyStructuredFilters}
            />
          }
          status={
            isFetching && !isLoading ? (
              <div
                role="status"
                aria-live="polite"
                className="flex items-center gap-1.5 text-13 text-muted-foreground"
              >
                <Loader2
                  className="h-3.5 w-3.5 animate-spin"
                  aria-hidden="true"
                />
                <span>{translateUi("Updating results")}</span>
              </div>
            ) : null
          }
          chips={
            <DataTableFilterChips
              search={appliedSearch}
              searchFields={searchFields}
              searchFilters={appliedSearchFilters}
              filters={appliedStructuredFilters}
              onEditSearch={editLegacySearch}
              onRemoveSearch={() =>
                updateListSearch({ page: undefined, search: undefined })
              }
              onEditSearchValue={editScopedSearchValue}
              onRemoveSearchValue={removeScopedSearchValue}
              onEdit={editStructuredFilter}
              onRemove={removeStructuredFilter}
              onClear={clearSearchAndFilters}
            />
          }
        />

        {error && data && (
          <div
            role="alert"
            className="flex flex-col gap-3 border-b border-destructive/25 bg-destructive/5 px-3 py-2.5 text-14 sm:flex-row sm:items-center sm:justify-between"
          >
            <div className="flex items-center gap-2 text-destructive">
              <AlertTriangle className="h-4 w-4 shrink-0" aria-hidden="true" />
              <span>{translateUi("Results may be out of date because the refresh failed.")}</span>
            </div>
            <Button
              type="button"
              variant="outline"
              size="sm"
              disabled={isFetching}
              onClick={() => void refetch()}
            >{translateUi("Retry")}</Button>
          </div>
        )}

        {isLoading || (isPlaceholderData && clients.length === 0) ? (
          <div
            className="space-y-2 p-3"
            role="status"
            aria-live="polite"
            aria-label={
              isLoading ? translateUi("Loading OAuth clients") : translateUi("Updating OAuth clients")
            }
          >
            {Array.from({ length: 5 }).map((_, i) => (
              <Skeleton
                key={`oauth-client-skel-${String(i)}`}
                className="h-12 w-full"
              />
            ))}
          </div>
        ) : error && !data ? (
          <div
            role="alert"
            className="flex min-h-56 flex-col items-center justify-center gap-2 bg-destructive/5 px-4 py-12 text-center"
          >
            <AlertTriangle
              className="h-8 w-8 text-destructive"
              aria-hidden="true"
            />
            <p className="type-row-title text-destructive">{translateUi("Failed to load OAuth clients")}</p>
            <Button
              type="button"
              variant="outline"
              size="sm"
              onClick={() => void refetch()}
            >{translateUi("Retry")}</Button>
          </div>
        ) : clients.length === 0 ? (
          <div className="flex min-h-56 flex-col items-center justify-center gap-3 px-4 py-14 text-center">
            <KeyRound className="h-10 w-10 text-muted-foreground" />
            <div>
              <p className="type-row-title text-foreground">
                {hasActiveFilters
                  ? translateUi("No clients match these filters")
                  : translateUi("No OAuth clients")}
              </p>
              <p className="text-13 text-muted-foreground">
                {hasActiveFilters
                  ? translateUi("Adjust or clear the current filters.")
                  : translateUi("Registered clients will appear here.")}
              </p>
              {hasActiveFilters && (
                <Button
                  type="button"
                  variant="outline"
                  size="sm"
                  className="mt-3"
                  onClick={clearSearchAndFilters}
                >{translateUi("Clear search and filters")}</Button>
              )}
            </div>
          </div>
        ) : (
          <>
            <div
              className={cn(
                "relative transition-opacity motion-reduce:transition-none",
                isPlaceholderData && "pointer-events-none opacity-60",
                // Hold the resize cursor for the whole drag, wherever it lands.
                resizingColumn && "cursor-col-resize select-none",
              )}
              aria-busy={isFetching}
            >
              <p className="sr-only" aria-live="polite" aria-atomic="true">
                {columnAnnouncement}
              </p>
              {isPlaceholderData && (
                <div
                  data-testid="oauth-clients-refetch-overlay"
                  className="pointer-events-none absolute inset-0 z-30 flex items-start justify-center pt-16 motion-reduce:pt-8"
                  aria-hidden="true"
                >
                  <div className="rounded-full border border-border bg-background/90 p-2.5 shadow-md backdrop-blur-sm">
                    <Loader2 className="h-5 w-5 animate-spin text-muted-foreground" />
                  </div>
                </div>
              )}
              <Table
                ref={tableRef}
                containerClassName="overscroll-x-none"
                className={DATA_TABLE_CLASS_NAME}
                style={tableStyle}
              >
                <colgroup>
                  {columnOrder.map((field) => (
                    <col key={field} style={columnStyle(field)} />
                  ))}
                </colgroup>
                <TableHeader>
                  <TableRow>
                    {columnOrder.map((field) => (
                      <DataTableColumnHeader
                        key={field}
                        {...columnHeaderProps(field)}
                        sort={listParams.sort}
                        nextSort={nextDataTableSort(
                          listParams.sort,
                          field,
                          DEFAULT_COLUMN_SORT,
                        )}
                        disabled={!canSortColumn(field)}
                        onSort={updateSort}
                      />
                    ))}
                  </TableRow>
                </TableHeader>
                <TableBody>
                  {clients.map((client) => (
                    <TableRow
                      key={client.id}
                      className="group/row hover:bg-muted/45"
                    >
                      {columnOrder.map((field) => (
                        <TableCell key={field} {...columnCellProps(field)}>
                          <DataTableCellShell>
                            {renderOAuthClientCell(client, field)}
                          </DataTableCellShell>
                        </TableCell>
                      ))}
                    </TableRow>
                  ))}
                </TableBody>
              </Table>
            </div>

            <div className="flex flex-col gap-3 border-t border-border/60 px-3 py-3 sm:flex-row sm:items-center sm:justify-between">
              <p className="text-13 text-text-tertiary">{translateUi("Showing ")}{String((displayedPage - 1) * displayedPerPage + 1)}-
                {String(Math.min(displayedPage * displayedPerPage, total))}{translateUi(" of")}{" "}
                {String(total)}{translateUi(" clients")}</p>
              <div className="flex flex-wrap items-center gap-2">
                {!isDefaultColumnLayout && (
                  <Button
                    type="button"
                    variant="ghost"
                    size="sm"
                    onClick={resetColumnLayout}
                  >
                    <RotateCcw
                      className="mr-2 h-3.5 w-3.5"
                      aria-hidden="true"
                    />{translateUi("Reset columns")}</Button>
                )}
                <Select
                  value={String(listParams.per_page)}
                  disabled={isFetching}
                  onValueChange={(value) => {
                    const rows = Number(value) as AdminOAuthClientPerPage;
                    updateListSearch({
                      page: undefined,
                      per_page:
                        rows === ADMIN_OAUTH_CLIENT_DEFAULT_PER_PAGE
                          ? undefined
                          : rows,
                    });
                  }}
                >
                  <SelectTrigger
                    aria-label={translateUi("Rows per page")}
                    className="w-[112px]"
                  >
                    <SelectValue />
                  </SelectTrigger>
                  <SelectContent>
                    {ADMIN_OAUTH_CLIENT_PER_PAGE_OPTIONS.map((rows) => (
                      <SelectItem key={rows} value={String(rows)}>
                        {String(rows)}{translateUi(" rows")}</SelectItem>
                    ))}
                  </SelectContent>
                </Select>
                <Button
                  type="button"
                  variant="outline"
                  size="icon"
                  className="h-11 w-11 md:h-8 md:w-8"
                  disabled={listParams.page <= 1 || isFetching}
                  onClick={() =>
                    updateListSearch({ page: Math.max(1, listParams.page - 1) })
                  }
                  aria-label={translateUi("Previous page")}
                >
                  <ChevronLeft />
                </Button>
                <span className="min-w-[84px] text-center text-13 text-text-tertiary">{translateUi("Page ")}{String(displayedPage)}{translateUi(" of ")}{String(displayedTotalPages)}
                </span>
                <Button
                  type="button"
                  variant="outline"
                  size="icon"
                  className="h-11 w-11 md:h-8 md:w-8"
                  disabled={listParams.page >= totalPages || isFetching}
                  onClick={() =>
                    updateListSearch({ page: listParams.page + 1 })
                  }
                  aria-label={translateUi("Next page")}
                >
                  <ChevronRight />
                </Button>
              </div>
            </div>
          </>
        )}
      </section>

      {canWrite && directoryClient && (
        <DirectoryDialog client={directoryClient} onClose={() => setDirectoryClient(null)} />
      )}
      <Dialog
        open={canWrite && pendingClientAction !== null}
        onOpenChange={(open) => {
          if (!open) setPendingClientAction(null);
        }}
      >
        <DialogContent>
          <DialogHeader>
            <DialogTitle>{pendingClientAction?.title}</DialogTitle>
            <DialogDescription>
              {pendingClientAction?.description}
            </DialogDescription>
          </DialogHeader>
          {pendingClientAction && (
            <div className="rounded-lg bg-muted/50 p-3">
              <p className="type-row-title">
                {pendingClientAction.client.client_name}
              </p>
              <p className="mt-1 font-mono text-13 text-muted-foreground">
                {pendingClientAction.client.id}
              </p>
            </div>
          )}
          <DialogFooter>
            <Button
              type="button"
              variant="outline"
              onClick={() => setPendingClientAction(null)}
            >{translateUi("Cancel")}</Button>
            <Button
              type="button"
              onClick={() => void confirmClientAction()}
              disabled={updateClient.isPending}
            >
              {pendingClientAction?.confirmLabel ?? translateUi("Confirm")}
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>

      <Dialog
        open={canWrite && pendingSettingAction !== null}
        onOpenChange={(open) => {
          if (!open) setPendingSettingAction(null);
        }}
      >
        <DialogContent>
          <DialogHeader>
            <DialogTitle>{pendingSettingAction?.title}</DialogTitle>
            <DialogDescription>
              {pendingSettingAction?.description}
            </DialogDescription>
          </DialogHeader>
          <DialogFooter>
            <Button
              type="button"
              variant="outline"
              onClick={() => setPendingSettingAction(null)}
            >{translateUi("Cancel")}</Button>
            <Button
              type="button"
              onClick={() => void confirmSettingAction()}
              disabled={updateSettings.isPending}
            >
              {pendingSettingAction?.confirmLabel ?? translateUi("Confirm")}
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </div>
  );
}

function BrokerSettingsSection({
  settings,
  isLoading,
  error,
  onStage,
  disabled,
}: {
  readonly settings: BrokerSettingsResponse | undefined;
  readonly isLoading: boolean;
  readonly error: unknown;
  readonly onStage: (field: BrokerSettingKey, value: boolean | null) => void;
  readonly disabled: boolean;
}) {
  useUiTranslation();
  return (
    <Card>
      <CardHeader>
        <CardTitle>{translateUi("Broker Rollout Policy")}</CardTitle>
        <CardDescription>{translateUi("Runtime overrides are applied immediately and fall back to env defaults when reset.")}</CardDescription>
      </CardHeader>
      <CardContent>
        {isLoading ? (
          <div className="space-y-2">
            <Skeleton className="h-14 w-full" />
            <Skeleton className="h-14 w-full" />
          </div>
        ) : error ? (
          <div className="flex items-center gap-2 rounded-lg border border-destructive/30 bg-destructive/5 p-3 text-14 text-destructive">
            <AlertTriangle className="h-4 w-4" />{translateUi("Failed to load broker settings")}</div>
        ) : settings ? (
          <div className="divide-y divide-border/60">
            <BrokerPolicyRow
              label={translateUi("Require sender constraint")}
              setting={settings.broker_require_sender_constraint}
              disabled={disabled}
              onToggle={(checked) =>
                onStage("broker_require_sender_constraint", checked)
              }
              onReset={() => onStage("broker_require_sender_constraint", null)}
            />
            <BrokerPolicyRow
              label={translateUi("Require admin broker capability")}
              setting={settings.broker_require_admin_capability}
              disabled={disabled}
              onToggle={(checked) =>
                onStage("broker_require_admin_capability", checked)
              }
              onReset={() => onStage("broker_require_admin_capability", null)}
            />
          </div>
        ) : null}
      </CardContent>
    </Card>
  );
}

function BrokerPolicyRow({
  label,
  setting,
  disabled,
  onToggle,
  onReset,
}: {
  readonly label: string;
  readonly setting: BrokerPolicyField;
  readonly disabled: boolean;
  readonly onToggle: (checked: boolean) => void;
  readonly onReset: () => void;
}) {
  useUiTranslation();
  const overridden = setting.source === "override";
  return (
    <div className="flex flex-col gap-3 py-4 first:pt-0 last:pb-0 sm:flex-row sm:items-center sm:justify-between">
      <div className="min-w-0 space-y-1">
        <div className="flex flex-wrap items-center gap-2">
          <p className="type-row-title text-foreground">{label}</p>
          <Badge variant={overridden ? "default" : "secondary"}>
            {overridden ? translateUi("Overridden") : translateUi("Env default")}
          </Badge>
          <BoolBadge value={setting.effective} />
        </div>
        <p className="text-13 text-muted-foreground">{translateUi("Env default: ")}{setting.env_default ? translateUi("enabled") : translateUi("disabled")}
          {overridden
            ? translateUi(" · Override: {{value1}}", { value1: setting.override ? translateUi("enabled") : translateUi("disabled") })
            : ""}
        </p>
      </div>
      <div className="flex items-center gap-2">
        {overridden && (
          <Button
            type="button"
            variant="outline"
            size="sm"
            onClick={onReset}
            disabled={disabled}
          >
            <RotateCcw className="mr-2 h-3.5 w-3.5" />{translateUi("Reset")}</Button>
        )}
        <Switch
          aria-label={translateUi("Toggle {{value1}}", { value1: label })}
          checked={setting.effective}
          disabled={disabled}
          onCheckedChange={onToggle}
        />
      </div>
    </div>
  );
}

function BrokerSourceBadge({
  source,
}: {
  readonly source: AdminOAuthClient["broker_capability_source"];
}) {
  useUiTranslation();
  if (source === "none") return null;
  return (
    <Badge variant="secondary" className="whitespace-nowrap">
      {source === "flag" ? translateUi("Admin grant") : translateUi("Broker scope")}
    </Badge>
  );
}

function ClientStateBadge({
  active,
  activeLabel,
  inactiveLabel,
}: {
  readonly active: boolean;
  readonly activeLabel: string;
  readonly inactiveLabel: string;
}) {
  useUiTranslation();
  return (
    <Badge variant={active ? "success" : "secondary"}>
      {active ? activeLabel : inactiveLabel}
    </Badge>
  );
}

function BoolBadge({ value }: { readonly value: boolean }) {
  useUiTranslation();
  return (
    <Badge variant={value ? "default" : "secondary"}>
      {value ? translateUi("Enabled") : translateUi("Disabled")}
    </Badge>
  );
}

function ScopeList({ scopes }: { readonly scopes: string }) {
  useUiTranslation();
  const items = scopes.split(/\s+/).filter(Boolean);
  if (items.length === 0) {
    return <span className="text-14 text-muted-foreground">{translateUi("None")}</span>;
  }
  const visibleItems = items.slice(0, 3);
  const hiddenItems = items.slice(3);

  return (
    <Popover>
      <PopoverTrigger asChild>
        <button
          type="button"
          className="flex max-w-full items-center gap-1.5 rounded-md text-left outline-none transition-colors hover:bg-muted/50 focus-visible:ring-2 focus-visible:ring-ring"
          aria-label={translateUi("View all {{value1}} allowed scopes: {{value2}}", { value1: String(items.length), value2: items.join(", ") })}
          title={items.join("\n")}
        >
          {visibleItems.map((scope) => (
            <span
              key={scope}
              className="inline-flex max-w-[112px] truncate rounded-md bg-muted px-2 py-0.5 font-mono type-group-label text-muted-foreground"
            >
              {scope}
            </span>
          ))}
          {hiddenItems.length > 0 && (
            <span className="inline-flex h-6 shrink-0 items-center rounded-md border border-border/80 bg-muted px-2 type-group-label text-muted-foreground">
              +{String(hiddenItems.length)}{translateUi(" more")}</span>
          )}
        </button>
      </PopoverTrigger>
      <PopoverContent align="end" className="w-80 rounded-lg p-3">
        <p className="mb-2 type-secondary-strong text-foreground">{translateUi("Allowed scopes")}</p>
        <div className="flex max-h-56 flex-wrap gap-1.5 overflow-y-auto">
          {items.map((scope) => (
            <Badge
              key={scope}
              variant="secondary"
              className="max-w-full break-all font-mono text-12"
            >
              {scope}
            </Badge>
          ))}
        </div>
      </PopoverContent>
    </Popover>
  );
}

function removeBrokerBindingScope(scopes: string): string[] {
  const remaining = scopes
    .split(/\s+/)
    .filter((scope) => scope && scope !== BROKER_BINDING_SCOPE);
  return remaining.length > 0 ? remaining : ["openid"];
}

function settingSenderConstraintCopy(value: boolean | null): string {
  if (value === null) {
    return "This clears the runtime override and returns sender-constraint enforcement to the env default.";
  }
  if (value) {
    return "This requires broker bindings to be DPoP or mTLS sender-constrained. Unpinned broker bindings will be rejected.";
  }
  return "This disables the runtime sender-constraint requirement and allows the env default to be overridden off.";
}

function settingAdminCapabilityCopy(value: boolean | null): string {
  if (value === null) {
    return "This clears the runtime override and returns admin-capability enforcement to the env default.";
  }
  if (value) {
    return "This requires platform-admin provisioning before an OAuth client can receive durable act-as-user broker capability.";
  }
  return "This disables the runtime admin-capability requirement and allows self-service broker-scope clients under this override.";
}

function DirectoryDialog({
  client,
  onClose,
}: {
  readonly client: AdminOAuthClient;
  readonly onClose: () => void;
}) {
  useUiTranslation();
  const update = useUpdateAdminOAuthClient();
  const [secret, setSecret] = useState<string>();
  const initialUrl = client.identity_event_url ?? "";
  const form = useAppForm({
    defaultValues: {
      directory: client.organization_directory_enabled ?? false,
      url: initialUrl,
      rotate: false,
    },
  });
  const url = form.watch("url").trim();
  const directory = form.watch("directory");
  const canRotate = !!url && url === initialUrl;
  const directoryChanged = directory !== (client.organization_directory_enabled ?? false);
  const receiverChanged = url !== initialUrl || (canRotate && form.watch("rotate"));

  const save = form.handleSubmit(async () => {
    try {
      const result = await update.mutateAsync({
        clientId: client.id,
        data: {
          ...(directoryChanged && { organization_directory_enabled: directory }),
          ...(receiverChanged && { identity_event_url: url }),
        },
      });
      if (
        typeof result.organization_directory_enabled !== "boolean" ||
        (receiverChanged && url && !result.identity_event_secret)
      ) {
        toast.error(translateUi("The server did not confirm the change."));
        return;
      }
      if (result.identity_event_secret) setSecret(result.identity_event_secret);
      else onClose();
    } catch (error) {
      toast.error(translateErrorMessage(error instanceof ApiError ? error.message : "Failed to update OAuth client"));
    }
  });

  return (
    <Dialog open onOpenChange={(open) => { if (!open && !update.isPending) onClose(); }}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{translateUi("Directory and events")}</DialogTitle>
          <DialogDescription className="break-all">
            {client.client_name} ({client.id})
          </DialogDescription>
        </DialogHeader>
        {secret ? (
          <>
            <p className="text-14">{translateUi("Save this signing secret on the receiver. It appears only once.")}</p>
            <code className="select-all break-all rounded-md bg-muted p-3">{secret}</code>
            <DialogFooter>
              <Button onClick={onClose}>{translateUi("Done")}</Button>
            </DialogFooter>
          </>
        ) : (
          <form className="space-y-4" onSubmit={save}>
            <div className="flex items-center justify-between gap-3">
              <Label htmlFor="directory-enabled">{translateUi("Organization directory")}</Label>
              <Switch id="directory-enabled" checked={directory}
                onCheckedChange={(value) => form.setValue("directory", value)} />
            </div>
            <p className="text-13 text-muted-foreground">
              {translateUi("Shares all organization names and roles with consent. Confidential clients can also check anyone’s membership.")}
            </p>
            <div className="space-y-2">
              <Label htmlFor="event-url">{translateUi("Identity event URL")}</Label>
              <Input id="event-url" type="url" maxLength={2048} {...form.register("url")} />
              <p className="text-13 text-muted-foreground">
                {translateUi("This HTTPS receiver gets platform-wide access changes. A new URL replaces the signing secret. Clear the URL to stop delivery.")}
              </p>
            </div>
            {canRotate && (
              <div className="flex items-center justify-between gap-3">
                <Label htmlFor="rotate-secret">{translateUi("Replace signing secret")}</Label>
                <Switch id="rotate-secret" checked={form.watch("rotate")}
                  onCheckedChange={(value) => form.setValue("rotate", value)} />
              </div>
            )}
            <DialogFooter>
              <Button type="button" variant="outline" disabled={update.isPending} onClick={onClose}>
                {translateUi("Cancel")}
              </Button>
              <Button type="submit" disabled={update.isPending || (!directoryChanged && !receiverChanged)}>
                {translateUi("Save changes")}
              </Button>
            </DialogFooter>
          </form>
        )}
      </DialogContent>
    </Dialog>
  );
}
