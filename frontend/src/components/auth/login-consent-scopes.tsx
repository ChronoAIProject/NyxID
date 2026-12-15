import { useId } from "react";
import { Button } from "@/components/ui/button";
import { FieldHelp, Label } from "@/components/ui/label";
import { Checkbox } from "@/components/ui/checkbox";
import { useUiTranslation } from "@/i18n/use-ui-translation";
import { API_KEY_SCOPES, type ApiKeyScope } from "@/schemas/api-keys";
import { hasServiceRequirements } from "@/lib/login-consent";
import type { RequestedPermissions } from "@/schemas/login-request";

type BaselineScope = Extract<ApiKeyScope, "read" | "proxy">;

export function LoginConsentBaseline({
  onChoose,
}: {
  onChoose: (scope: BaselineScope) => void;
}) {
  const { t } = useUiTranslation();
  const id = useId();
  const choices: { scope: BaselineScope; label: string; description: string }[] = [
    {
      scope: "read",
      label: t("Use built-in read only"),
      description: t("Read account data where the key has access."),
    },
    {
      scope: "proxy",
      label: t("Use your connected services"),
      description: t(
        "Let the agent use service connections you grant through NyxID. Built-in read is included.",
      ),
    },
  ];
  return (
    <fieldset className="space-y-2">
      <Label asChild>
        <legend>
          {t("This request does not specify permissions. Choose the access you want to grant.")}
        </legend>
      </Label>
      <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
        {choices.map(({ scope, label, description }) => {
          const labelId = `${id}-${scope}-label`;
          const descriptionId = `${id}-${scope}-description`;
          return (
            <Button
              key={scope}
              type="button"
              variant="outline"
              aria-labelledby={labelId}
              aria-describedby={descriptionId}
              className="h-full min-w-0 flex-col items-start justify-start gap-1 whitespace-normal p-3 text-left focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-primary"
              onClick={() => onChoose(scope)}
            >
              <span id={labelId} className="text-foreground">{label}</span>
              <FieldHelp id={descriptionId}>{description}</FieldHelp>
            </Button>
          );
        })}
      </div>
    </fieldset>
  );
}

export function LoginConsentScopes({
  scopes,
  requested,
  showReadOnlyChoice,
  onChange,
}: {
  scopes: ApiKeyScope[];
  requested: RequestedPermissions;
  showReadOnlyChoice: boolean;
  onChange: (scopes: ApiKeyScope[]) => void;
}) {
  const { t } = useUiTranslation();
  const id = useId();
  const descriptions: Record<ApiKeyScope, string> = {
    read: t("Read account data where the key has access."),
    write: t("Change account data where the key has access."),
    admin: t("Use permitted management operations, including write."),
    openid: t("Request an OpenID identity."),
    profile: t("Read basic profile information."),
    email: t("Read email information."),
    "services:read": t("Read service settings where the key has access."),
    "services:write": t("Change service settings where the key has access."),
    proxy: t("Send requests through eligible service connections."),
  };
  return (
    <fieldset className="space-y-2">
      <Label asChild>
        <legend>{t("Scopes")}</legend>
      </Label>
      <p className="break-words text-12 text-muted-foreground">
        <code>read</code> · {descriptions.read}{" "}
        {t(
          "Read access is included with every Agent Key. You cannot remove it here.",
        )}
      </p>
      {showReadOnlyChoice && !scopes.length && (
        <Button
          type="button"
          variant="outline"
          size="sm"
          onClick={(event) => {
            event.currentTarget
              .closest("fieldset")
              ?.querySelector<HTMLButtonElement>("[data-consent-scope]")
              ?.focus();
            onChange(["read"]);
          }}
        >
          {t("Use built-in read only")}
        </Button>
      )}
      {API_KEY_SCOPES.filter((scope) => scope !== "read").map((scope) => {
        const checked = scopes.includes(scope);
        const implied = scope === "write" && scopes.includes("admin");
        const helpId = `${id}-${scope}`;
        return (
          <div
            key={scope}
            className="flex flex-wrap items-baseline gap-x-2 gap-y-1"
          >
            {implied ? (
              <span className="text-12">
                <code>{scope}</code> · {t("Included by admin")}
              </span>
            ) : (
              <Label className="flex items-center gap-2">
                <Checkbox
                  data-consent-scope={scope}
                  aria-describedby={helpId}
                  checked={checked}
                  onCheckedChange={(selected) => {
                    if (selected === true) {
                      onChange([...scopes, scope]);
                      return;
                    }
                    const remaining = scopes.filter((value) => value !== scope);
                    onChange(
                      remaining.some((value) => value !== "read")
                        ? remaining
                        : [],
                    );
                  }}
                />
                <code>{scope}</code>
              </Label>
            )}
            <span
              id={helpId}
              className="min-w-0 break-words text-12 text-muted-foreground"
            >
              {descriptions[scope]}
              {scope === "proxy" && hasServiceRequirements(requested) && (
                <> {t("Proxy access is required to use this service.")}</>
              )}
            </span>
          </div>
        );
      })}
    </fieldset>
  );
}
