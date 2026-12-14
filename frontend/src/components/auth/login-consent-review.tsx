import type { ReactNode } from "react";
import { Badge } from "@/components/ui/badge";
import {
  canonicalScope,
  type AccessEntry,
  type LoginConnection,
} from "@/lib/login-permissions";
import { useUiTranslation } from "@/i18n/use-ui-translation";
import { Button } from "@/components/ui/button";
import type {
  ConsentCategory,
  ConsentView,
  MissingChoice,
} from "@/lib/login-consent";
import type { RequestedPermissions } from "@/schemas/login-request";

export function LoginConsentNotices({
  original,
  review,
  action,
}: {
  original: RequestedPermissions;
  review: ConsentView;
  action?: ReactNode;
}) {
  const { t } = useUiTranslation();
  const hints = [
    ...original.permissions,
    ...original.services,
    ...original.service_permissions,
  ];
  return (
    <div className="space-y-1 break-words text-12 text-muted-foreground">
      <div className="flex flex-wrap items-start gap-x-3 gap-y-2">
        <p className="min-w-36 flex-1">
          {t("Original request hints")} ·{" "}
          {hints.length ? hints.join(", ") : t("None")}
        </p>
        {action}
      </div>
      {review.filtersDiffer && (
        <p>{t("Matching filters differ from the original request.")}</p>
      )}
      {review.retainedEdits && (
        <p role="status" className="text-12 text-warning">
          {t(
            "Your draft keeps earlier selections. Changing filters does not remove access.",
          )}
        </p>
      )}
    </div>
  );
}

export function ConsentCategoryLabel({
  category,
}: {
  category: ConsentCategory;
}) {
  const { t } = useUiTranslation();
  switch (category) {
    case "requested":
      return t("Requested");
    case "built-in":
      return t("Built-in");
    case "dependency":
      return t("Required dependency");
    case "removable":
      return t("Optional extra");
    case "provider-extra":
      return t("Retained provider permission");
    case "unknown":
      return t("Access not reported");
  }
}

export function ConsentMissingChoices({
  missing,
  disabled,
  onGrantNode,
}: {
  missing: readonly MissingChoice[];
  disabled: boolean;
  onGrantNode: (id: string) => void;
}) {
  const { t } = useUiTranslation();
  if (!missing.length) return null;
  return (
    <ul className="space-y-2 break-words text-12 text-warning">
      {missing.map((choice) => {
        switch (choice.kind) {
          case "scope":
            return (
              <li key={choice.scope}>
                <button
                  type="button"
                  disabled={disabled}
                  className="text-left underline underline-offset-2"
                  onClick={(event) =>
                    event.currentTarget
                      .closest("details")
                      ?.querySelector<HTMLButtonElement>(
                        `[data-consent-scope="${choice.scope}"]`,
                      )
                      ?.focus()
                  }
                >
                  {t("Enable {{scope}} to meet this requirement", {
                    scope: choice.scope,
                  })}
                </button>
              </li>
            );
          case "connection":
            return (
              <li key={choice.group}>
                <button
                  type="button"
                  disabled={disabled}
                  className="text-left underline underline-offset-2"
                  onClick={(event) => {
                    const row = event.currentTarget.closest("details");
                    const choice = row?.querySelector<HTMLButtonElement>(
                      "[data-consent-connection]:not(:disabled)",
                    );
                    (choice ?? row?.querySelector("summary"))?.focus();
                  }}
                >
                  {t(
                    "Choose a service connection that covers the requested permissions.",
                  )}
                </button>
              </li>
            );
          case "provider":
            return (
              <li key={choice.kind}>
                {t(
                  "Choose a connection that covers the requested provider permissions.",
                )}
              </li>
            );
          case "filter":
            return (
              <li key={choice.value}>
                {t("Review the unresolved filter {{value}} in Customize.", {
                  value: choice.value,
                })}
              </li>
            );
          case "node":
            return (
              <li key={choice.id}>
                <Button
                  type="button"
                  variant="outline"
                  size="sm"
                  className="h-auto min-h-7 max-w-full whitespace-normal text-left"
                  disabled={disabled}
                  onClick={(event) => {
                    event.currentTarget
                      .closest("details")
                      ?.querySelector("summary")
                      ?.focus();
                    onGrantNode(choice.id);
                  }}
                >
                  {t("Grant access to node {{name}} for this connection", {
                    name: choice.name,
                  })}
                </Button>
              </li>
            );
        }
      })}
    </ul>
  );
}

export function ConsentGrantEntries({
  review,
  group,
  accounts,
  matched,
  extras,
}: {
  review: ConsentView;
  group: string;
  accounts: LoginConnection[];
  matched: AccessEntry[];
  extras: AccessEntry[];
}) {
  const { t } = useUiTranslation();
  const entries = review.entries.flatMap((entry) => {
    switch (entry.kind) {
      case "scope":
        return group === "nyxid"
          ? [{ id: entry.scope, label: entry.scope, category: entry.category }]
          : [];
      case "node":
        return group === "nodes"
          ? [{ id: entry.id, label: entry.name, category: entry.category }]
          : [];
      case "connection": {
        const account = accounts.find(
          (connection) => connection.id === entry.id,
        );
        const label =
          account?.label ??
          (group === `missing:${entry.id}` ? extras[0]?.service : undefined);
        return label ? [{ id: entry.id, label, category: entry.category }] : [];
      }
      case "provider": {
        const account = accounts.find(
          (connection) => connection.id === entry.connectionId,
        );
        if (!account) return [];
        const scope = entry.scope;
        const permission = [...matched, ...extras].find(
          (access) =>
            access.scope && canonicalScope(group, access.scope) === scope,
        );
        const label = scope
          ? (permission?.label ?? scope)
          : t("Provider access not reported");
        return [
          {
            id: `${account.id}:${scope}`,
            label: `${account.label} · ${label}`,
            category: entry.category,
          },
        ];
      }
      case "wildcard":
        return [];
    }
  });
  if (!entries.length) return null;
  return (
    <div className="space-y-1 text-12">
      <h4 className="font-semibold">{t("Access granted by this key")}</h4>
      <ul className="space-y-1">
        {entries.map(({ id, label, category }) => (
          <li
            className="flex flex-wrap items-center gap-x-2 break-words"
            key={id}
          >
            <span className="min-w-0 break-words">{label}</span>
            <Badge variant="secondary">
              <ConsentCategoryLabel category={category} />
            </Badge>
          </li>
        ))}
      </ul>
    </div>
  );
}
