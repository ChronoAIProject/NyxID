import { useUiTranslation } from "@/i18n/use-ui-translation";
import { Link2 } from "lucide-react";
import { Checkbox } from "@/components/ui/checkbox";
import {
  canonicalScope,
  connectionCovers,
  connectionReady,
  connectionOwner,
  connectionOwnerLabel,
  connectionSlug,
  permissionOptions,
  providerScopes,
  requestedGroups,
  type LoginInventory,
} from "@/lib/login-permissions";
import type { RequestedPermissions } from "@/schemas/login-request";

export type ConnectionSelection = {
  inventory: LoginInventory;
  organizationId?: string;
  selectedIds: string[];
  impliedIds: string[];
  allowAll: boolean;
  onToggle: (id: string) => void;
};

function loginConnectionChoices(
  selection: ConnectionSelection,
  requested: RequestedPermissions,
) {
  const groups = requestedGroups(requested);
  const options = permissionOptions(selection.inventory);
  return selection.inventory.options.services
    .filter(
      (s) =>
        !selection.organizationId || s.owner_id === selection.organizationId,
    )
    .flatMap((service) => {
      const connection = selection.inventory.connections.find(
        (c) => c.id === service.id,
      );
      if (!connection) return [];
      const group = connectionSlug(connection);
      const required = [
        ...(groups.get(group) ?? []),
        ...requested.service_permissions.filter((p) => !p.includes("::")),
      ].map((scope) => canonicalScope(group, scope));
      const constrained = groups.has(group) || required.length > 0;
      const ready = connectionReady(connection);
      const covers = connectionCovers(connection, required, requested);
      const permissions = providerScopes(connection).map((scope) => {
        const option = options.find(
          (o) => o.value === `${group}::${scope}`,
        );
        return {
          scope,
          label: option?.label ?? scope,
          description: option?.description,
        };
      });
      const extras = permissions.filter((p) => !required.includes(p.scope)).length;
      return [
        {
          service,
          connection,
          group,
          permissions,
          extras,
          covers,
          constrained,
          ready,
        },
      ];
    })
    .sort(
      (a, b) =>
        Number(b.ready) - Number(a.ready) ||
        Number(b.covers) - Number(a.covers) ||
        a.extras - b.extras ||
        a.service.name.localeCompare(b.service.name),
    );
}

export function LoginConnectionChoices({
  selection,
  requested,
  group,
  disabled,
}: {
  selection: ConnectionSelection;
  requested: RequestedPermissions;
  group: string;
  disabled: boolean;
}) {
  const { t } = useUiTranslation();
  const choices = loginConnectionChoices(selection, requested).filter(
    (c) => c.group === group,
  );
  return (
    <div className="mt-2 space-y-1 rounded-lg border border-border/70 bg-background/50 p-2">
      <p className="mb-2 flex items-center gap-1.5 text-10 font-medium text-muted-foreground">
        <Link2 className="size-3" />
        {choices.length ? t("Use an existing connection") : t("Not connected")}
      </p>
      {choices.length > 0 && (
        <p className="text-11 text-muted-foreground">
          {t("Choosing a connection grants its provider permissions and keeps your NyxID sign-in.")}
        </p>
      )}
      {choices.map(({ service, connection, permissions, ready, covers, constrained, extras }) => {
        const exact = ready && connection.granted_scopes != null && constrained && covers && !extras;
        const implied =
          selection.allowAll || selection.impliedIds.includes(service.id);
        const checked = implied || selection.selectedIds.includes(service.id);
        const owner = connectionOwnerLabel(
          connectionOwner(connection, selection.inventory),
          t,
        );
        return (
          <label
            key={service.id}
            className={`flex cursor-pointer items-start gap-2 rounded-md border p-2 ${checked ? "border-primary/30 bg-primary/5" : "border-transparent hover:bg-muted/40"}`}
          >
            <Checkbox
              data-consent-connection
              aria-label={t("Grant connection {{name}}", { name: `${connection.label || service.name} (${owner})` })}
              disabled={disabled || implied || (!ready && !checked)}
              checked={checked}
              onCheckedChange={() => selection.onToggle(service.id)}
              className="mt-0.5"
            />
            <span className="min-w-0 flex-1 space-y-1">
              <span className="flex flex-wrap items-center justify-between gap-1">
                <span className="font-medium">
                  {connection.label || service.name}
                </span>
                <span
                  className={`text-10 ${exact ? "text-success" : "text-muted-foreground"}`}
                >
                  {!ready ? t("Unavailable")
                    : connection.granted_scopes == null ? t("Provider access not reported")
                    : !constrained ? t("{{count}} permissions", { count: permissions.length })
                    : !covers ? t("Missing requested permissions")
                    : exact ? t("Exact match")
                    : t("Matched + {{count}} extra permissions", { count: extras })}
                </span>
              </span>
              <span className="block break-words text-10 text-muted-foreground">
                {service.name}
                {implied ? t(" · Included by your broader grant") : ""}
              </span>
              <span className="block break-words type-secondary text-muted-foreground">
                {owner}
              </span>
              <span className="flex flex-wrap gap-1">
                {permissions.slice(0, 3).map((p) => (
                  <span
                    key={p.scope}
                    title={[p.scope, p.description].filter(Boolean).join(" · ")}
                    className="max-w-full break-words rounded border border-border px-1.5 py-0.5 text-10 text-muted-foreground"
                  >
                    {p.label}
                  </span>
                ))}
                {permissions.length > 3 && (
                  <span className="text-10 text-muted-foreground">
                    +{permissions.length - 3}{t(" more")}</span>
                )}
              </span>
              {connection.node_id && (
                <span className="block text-10 text-warning">{t("Requires node access:")}{" "}
                  {selection.inventory.options.nodes.find(
                    (n) => n.id === connection.node_id,
                  )?.name ?? connection.node_id}
                </span>
              )}
            </span>
          </label>
        );
      })}
      {!choices.length && (
        <p className="text-11 text-muted-foreground">{t("Connect an account in AI Services to grant this access. You can still use its permissions as filters.")}</p>
      )}
    </div>
  );
}
