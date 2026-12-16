import { getFormattingLocale } from "@/lib/formatting-locale";
import { translateUi, useUiTranslation } from "@/i18n/use-ui-translation";

import { zodResolver } from "@hookform/resolvers/zod";
import { useEffect, useId, useRef, useState } from "react";
import { Form, useAppForm } from "@/components/ui/form";
import { Button } from "@/components/ui/button";
import { LoginActions } from "./login-actions";
import { Input } from "@/components/ui/input";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import { PlatformServiceScope } from "@/components/shared/platform-service-scope";
import { Checkbox } from "@/components/ui/checkbox";
import {
  ApiKeyNameField,
  ApiKeyExpiryField,
} from "@/components/dashboard/api-key-form-fields";
import {
  createApiKeySchema,
  newApiKeyDefaults,
  type CreateApiKeyFormData,
} from "@/schemas/api-keys";
import type { RequestedPermissions } from "@/schemas/login-request";
import {
  permissionOptions,
  type LoginInventory,
} from "@/lib/login-permissions";
import { LoginPermissionPicker } from "./login-permission-picker";
import { LoginAccessRows } from "./login-access-rows";
import { hasServiceRequirements, removeOptionalExtras, reviewDraft } from "@/lib/login-consent";
import { LoginConsentBaseline, LoginConsentScopes } from "./login-consent-scopes";
import { LoginConsentNotices } from "./login-consent-review";
import { LoginGrantReview } from "./login-grant-review";

export function LoginKeyDraft({
  initial,
  inventory,
  requested,
  actor,
  disabled,
  onDraft,
  onApprove,
  initialRequested,
  onRequestedChange,
  onDeny,
}: {
  onDeny: () => void;
  initial: CreateApiKeyFormData;
  inventory: LoginInventory;
  requested: RequestedPermissions;
  actor: string;
  disabled: boolean;
  onDraft: (data: CreateApiKeyFormData) => void;
  onApprove: (data: CreateApiKeyFormData) => void;
  initialRequested: RequestedPermissions;
  onRequestedChange: (value: RequestedPermissions) => void;
}) {
  const { t } = useUiTranslation();
  const [removed, setRemoved] = useState(false);
  const removalStatus = useRef<HTMLParagraphElement>(null);
  const scopeSummary = useRef<HTMLElement>(null);
  const form = useAppForm<CreateApiKeyFormData>({
    resolver: zodResolver(createApiKeySchema),
    defaultValues: initial,
  });
  useEffect(() => {
    const subscription = form.watch(() => onDraft(form.getValues()));
    return () => subscription.unsubscribe();
  }, [form, onDraft]);
  const data = form.watch();
  const showBaselineChoices =
    !data.scopes.length &&
    !initialRequested.permissions.length &&
    !hasServiceRequirements(initialRequested);
  const context = { original: initialRequested, filters: requested, inventory, actor };
  const review = reviewDraft(data, context);
  const { grant: summary, comparison } = review;
  const connectionHintId = useId();
  const options = permissionOptions(inventory);
  const missingServices = review.missing.flatMap((choice) =>
    choice.kind === "connection"
      ? [options.find((option) => option.group === choice.group)?.service ?? choice.group]
      : [],
  );
  const connectionHint = missingServices.length
    ? t("Choose connections for {{count}} services: {{services}}.", {
        count: missingServices.length,
        services: new Intl.ListFormat(getFormattingLocale(), { type: "conjunction" }).format(missingServices),
      })
    : null;
  const canApprove = comparison.matches && createApiKeySchema.safeParse(data).success;
  function reduceAccess() {
    const reduced = removeOptionalExtras(form.getValues(), context);
    form.reset(reduced);
    onDraft(reduced);
    void form.trigger();
    setRemoved(true);
    removalStatus.current?.focus();
  }
  const selected = data.allowed_service_ids ?? [];
  const implied = summary.allowed_services
    .filter((s) => !selected.includes(s.id))
    .map((s) => s.id);
  const ownerServices = inventory.options.services.filter(
    (s) => !data.target_org_id || s.owner_id === data.target_org_id,
  );
  const toggleService = (id: string) =>
    form.setValue(
      "allowed_service_ids",
      selected.includes(id)
        ? selected.filter((v) => v !== id)
        : [...selected, id],
    );
  return (
    <Form {...form}>
      <form
        onSubmit={form.handleSubmit((submitted) => {
          if (!disabled && reviewDraft(submitted, context).comparison.matches) {
            onApprove(submitted);
          }
        })}
        className="space-y-4"
      >
        <fieldset disabled={disabled} className="space-y-4">
          <LoginGrantReview
            apiKey={summary}
            kind="new"
            nameField={<ApiKeyNameField form={form} />}
            customize={
              <>
                <h4 className="text-12 font-semibold">{t("Requested access filters")}</h4>
                <LoginPermissionPicker
                  options={options}
                  value={requested}
                  initial={initialRequested}
                  disabled={disabled}
                  onChange={onRequestedChange}
                  connections={{
                    inventory,
                    organizationId: data.target_org_id,
                    selectedIds: selected,
                    impliedIds: implied,
                    allowAll: data.allow_all_services ?? false,
                    onToggle: toggleService,
                  }}
                />
                {inventory.options.orgs.length > 0 && (
                  <label className="block space-y-2">{t("Owner")}<Select
                      disabled={disabled}
                      value={data.target_org_id ?? "personal"}
                      onValueChange={(value) => {
                        form.setValue(
                          "target_org_id",
                          value === "personal" ? undefined : value,
                        );
                        form.setValue("allowed_service_ids", []);
                        form.setValue("allowed_node_ids", []);
                        form.setValue("allow_all_services", false);
                        form.setValue("allow_auto_connected_services", false);
                        form.setValue("allow_all_nodes", false);
                        form.setValue("never_expires", false);
                        form.setValue("expires_at", newApiKeyDefaults().expires_at);
                      }}
                    >
                      <SelectTrigger aria-label={t("Owner")}>
                        <SelectValue />
                      </SelectTrigger>
                      <SelectContent>
                        <SelectItem value="personal">{t("Personal")}</SelectItem>
                        {inventory.options.orgs.map((org) => (
                          <SelectItem key={org.id} value={org.id}>
                            {org.name}
                          </SelectItem>
                        ))}
                      </SelectContent>
                    </Select>
                  </label>
                )}
                <PlatformServiceScope
                  services={ownerServices.map((s) => ({
                    ...s,
                    platform_grant_eligible: s.owner_id === summary.owner_id,
                  }))}
                  selectedIds={selected}
                  allowAll={data.allow_auto_connected_services}
                  onAllowAllChange={(value) =>
                    form.setValue("allow_auto_connected_services", value)
                  }
                  onToggle={toggleService}
                  orgOwned={!!data.target_org_id}
                  disabled={disabled || data.allow_all_services}
                />
                <ApiKeyExpiryField form={form} />
                <p className="text-11 text-muted-foreground">{t("Dates expire at the end of the selected day (23:59:59 UTC).")}{summary.expires_at && (
                    <span className="block">
                      {new Date(summary.expires_at).toLocaleString(getFormattingLocale())}
                    </span>
                  )}
                </p>
                <label className="block space-y-2">{t("Platform")}<Select
                    disabled={disabled}
                    value={data.platform ?? "generic"}
                    onValueChange={(value) => form.setValue("platform", value)}
                  >
                    <SelectTrigger aria-label={t("Platform")}>
                      <SelectValue />
                    </SelectTrigger>
                    <SelectContent>
                      {["generic", "codex", "claude-code", "openclaw"].map(
                        (p) => (
                          <SelectItem key={p} value={p}>
                            {p === "generic" ? t("Generic") : p}
                          </SelectItem>
                        ),
                      )}
                    </SelectContent>
                  </Select>
                </label>
                <label className="flex items-center gap-2">
                  <Checkbox
                    checked={data.allow_all_services}
                    onCheckedChange={(v) => {
                      form.setValue("allow_all_services", v === true);
                      form.setValue("allowed_service_ids", []);
                    }}
                  />{t("All current and future services")}</label>
                <label className="flex items-center gap-2">
                  <Checkbox
                    checked={data.allow_all_nodes}
                    onCheckedChange={(v) => {
                      form.setValue("allow_all_nodes", v === true);
                      form.setValue("allowed_node_ids", []);
                    }}
                  />{t("All current and future nodes")}</label>
                {inventory.options.nodes
                  .filter(
                    (n) =>
                      !data.target_org_id || n.owner_id === data.target_org_id,
                  )
                  .map((node) => (
                    <label key={node.id} className="flex items-center gap-2">
                      <Checkbox
                        aria-label={t("Grant node {{name}}", { name: node.name })}
                        disabled={data.allow_all_nodes}
                        checked={data.allowed_node_ids?.includes(node.id)}
                        onCheckedChange={(v) =>
                          form.setValue(
                            "allowed_node_ids",
                            v
                              ? [...(data.allowed_node_ids ?? []), node.id]
                              : data.allowed_node_ids?.filter(
                                  (id) => id !== node.id,
                                ),
                          )
                        }
                      />
                      {node.name}
                    </label>
                  ))}
                {(["rate_limit_per_second", "rate_limit_burst"] as const).map(
                  (name) => (
                    <label key={name} className="block">
                      {name === "rate_limit_burst"
                        ? t("Burst")
                        : t("Requests per second")}
                      <Input
                        aria-label={
                          name === "rate_limit_burst"
                            ? t("Burst")
                            : t("Requests per second")
                        }
                        className="mt-2 block h-8 w-full rounded-lg border border-input bg-background px-3"
                        type="number"
                        min="1"
                        max="4294967295"
                        placeholder={t("Default")}
                        value={data[name] ?? ""}
                        onChange={(e) =>
                          form.setValue(
                            name,
                            e.target.value === ""
                              ? undefined
                              : Number(e.target.value),
                          )
                        }
                      />
                      {form.formState.errors[name] && (
                        <span className="text-destructive">
                          {translateUi(form.formState.errors[name]?.message ?? "")}
                        </span>
                      )}
                    </label>
                  ),
                )}
              </>
            }
            actions={
              <div className="space-y-3">
                <p id={connectionHintId} role="status" className={connectionHint ? "break-words type-secondary text-warning" : "sr-only"}>
                  {connectionHint}
                </p>
                {!comparison.matches && !connectionHint && (
                  <p role="alert" className="text-12 text-warning">{t("Complete the highlighted access selections, or edit the filters in Customize.")}</p>
                )}
                <LoginActions onDeny={onDeny} disabled={disabled}>
                  <Button
                    type="submit"
                    aria-describedby={connectionHint ? connectionHintId : undefined}
                    disabled={disabled || !canApprove}
                    isLoading={disabled}
                    className="border-success bg-success text-white hover:border-success hover:bg-success/90"
                  >{t("Create key & approve device")}</Button>
                </LoginActions>
              </div>
            }
          >
            <LoginConsentNotices
              original={initialRequested}
              review={review}
              action={review.removableCount > 0 && (
                <Button
                  type="button"
                  variant="outline"
                  size="sm"
                  className="h-auto min-h-control max-w-full whitespace-normal py-1"
                  onClick={reduceAccess}
                >
                  {t("Remove optional extras")}
                </Button>
              )}
            />
            <p
              role="status"
              aria-live="polite"
              tabIndex={-1}
              ref={removalStatus}
              className={removed ? "text-12 text-muted-foreground" : "sr-only"}
            >
              {removed && t("Optional access removed. Review the updated grant.")}
            </p>
            {showBaselineChoices && (
              <LoginConsentBaseline
                onChoose={(scope) => {
                  scopeSummary.current?.focus();
                  form.setValue("scopes", [scope]);
                }}
              />
            )}
            {connectionHint && (
              <p className="break-words type-body text-warning">{connectionHint}</p>
            )}
            <LoginAccessRows
              apiKey={summary}
              comparison={comparison}
              requested={requested}
              inventory={inventory}
              disabled={disabled}
              consent={review}
              ready={canApprove}
              scopeSummaryRef={scopeSummary}
              onGrantNode={(id) => {
                if (inventory.options.nodes.some((node) =>
                  node.id === id && (!data.target_org_id || node.owner_id === data.target_org_id)
                )) {
                  form.setValue("allowed_node_ids", [
                    ...new Set([...(form.getValues("allowed_node_ids") ?? []), id]),
                  ]);
                }
              }}
              scopes={<LoginConsentScopes
                scopes={data.scopes}
                requested={requested}
                showReadOnlyChoice={!showBaselineChoices}
                onChange={(scopes) => form.setValue("scopes", scopes)}
              />}
              selection={{
                inventory,
                organizationId: data.target_org_id,
                selectedIds: selected,
                impliedIds: implied,
                allowAll: data.allow_all_services ?? false,
                onToggle: toggleService,
              }}
            />
          </LoginGrantReview>
        </fieldset>
      </form>
    </Form>
  );
}
