import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { VoiceInferenceFields } from "./voice-inference-fields";
import { BillingLaneFields } from "./billing-lane-fields";
import { EffectiveBillingSummary } from "@/components/admin-billing/effective-billing";
import { serviceCredentialStatus } from "@/lib/service-credential-status";
import { useController, useFormContext } from "react-hook-form";
import type { SharedServiceFormData } from "@/schemas/services";
import type { DownstreamService } from "@/types/api";
import { UserPicker } from "@/components/admin-credits/credit-pickers";
import {
  FormField,
  FormItem,
  FormLabel,
  FormControl,
  FormMessage,
} from "@/components/ui/form";
import { Input } from "@/components/ui/input";
import { Switch } from "@/components/ui/switch";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import { Button } from "@/components/ui/button";
import { Label } from "@/components/ui/label";
import type {
  InferenceMetadata,
  PlatformKeyConfig,
} from "@/schemas/platform-keys";

export function PlatformServiceFields({
  service,
  credentialSupported = true,
}: {
  readonly service?: DownstreamService;
  readonly credentialSupported?: boolean;
}) {
  useUiTranslation();
  const form = useFormContext<SharedServiceFormData>();
  // Register the composite value so removing the last rule still marks it dirty.
  const { field: policyField } = useController({
    control: form.control,
    name: "proxy_operation_policy",
  });
  const policy = policyField.value;
  const inference = form.watch("inference");
  const platform = form.watch("platform_key") ?? {
    enabled: service?.legacy_public_master ?? false,
    audience: service?.legacy_public_master ? "public" : "restricted",
    allowed_owner_ids: [],
  };
  function setPlatform(values: Partial<PlatformKeyConfig>) {
    form.setValue(
      "platform_key",
      { ...platform, ...values },
      { shouldDirty: true, shouldValidate: true },
    );
  }
  return (
    <div className="space-y-5">
      {service?.id && <EffectiveBillingSummary serviceId={service.id} />}
      <section className="space-y-3">
        <h3 className="type-card-title">{translateUi("Inference")}</h3>
        <Label htmlFor="inference-protocol">{translateUi("Wire protocol")}</Label>
        <Select
          value={inference?.wire_protocol ?? "none"}
          onValueChange={(value) =>
            form.setValue(
              "inference",
              value === "none"
                ? null
                : {
                    wire_protocol: value as InferenceMetadata["wire_protocol"],
                    model_list: inference?.model_list ?? false,
                    accepts_own_keys: inference?.accepts_own_keys ?? true,
                    realtime:
                      !!inference?.voice || (inference?.realtime ?? false),
                    voice: inference?.voice,
                  },
              { shouldDirty: true, shouldValidate: true },
            )
          }
        >
          <SelectTrigger id="inference-protocol">
            <SelectValue />
          </SelectTrigger>
          <SelectContent>
            {[
              "none",
              "anthropic_messages",
              "openai_responses",
              "openai_completions",
            ].map((value) => (
              <SelectItem key={value} value={value}>
                {value === "none" ? translateUi("Not an inference service") : value}
              </SelectItem>
            ))}
          </SelectContent>
        </Select>
        {inference &&
          ([
            ["model_list", translateUi("Model list at /models"), false],
            ["realtime", translateUi("Realtime WebSocket at /realtime"), false],
            ["accepts_own_keys", translateUi("Allow personal model keys in NyxBot"), true],
          ] as const).map(([field, label, fallback]) => (
            <div
              key={field}
              className="flex items-center justify-between text-13"
            >
              <Label htmlFor={`inference-${field}`}>{label}</Label>
              <Switch
                id={`inference-${field}`}
                checked={
                  field === "realtime" && inference.voice
                    ? true
                    : (inference[field] ?? fallback)
                }
                disabled={field === "realtime" && !!inference.voice}
                onCheckedChange={(value) =>
                  form.setValue(
                    "inference",
                    { ...inference, [field]: value },
                    { shouldDirty: true },
                  )
                }
              />
            </div>
          ))}
        {inference && (
          <VoiceInferenceFields
            value={inference.voice}
            onChange={(voice) =>
              form.setValue(
                "inference",
                {
                  ...inference,
                  voice,
                  realtime: !!voice || inference.realtime,
                },
                { shouldDirty: true, shouldTouch: true, shouldValidate: true },
              )
            }
          />
        )}
      </section>
      {credentialSupported && (
        <section className="space-y-3">
          <h3 className="type-card-title">{translateUi("Platform key")}</h3>
          {!form.watch("platform_key") && service?.legacy_public_master && (
            <p className="text-13 text-muted-foreground">{translateUi("Enabled, public (implicit)")}</p>
          )}
          <p className="text-13 text-muted-foreground">{translateUi("Offer a server-held credential to authorized users. Organization grants include members who can proxy services.")}</p>
          <p className="text-13 text-muted-foreground">{translateUi("Shared credential: ")}{serviceCredentialStatus(service)}
          </p>
          <FormField
            control={form.control}
            name="credential"
            render={({ field }) => (
              <FormItem>
                <FormLabel>
                  {service
                    ? translateUi("Replace platform credential")
                    : translateUi("Shared platform credential")}
                </FormLabel>
                <FormControl>
                  <Input
                    {...field}
                    value={field.value ?? ""}
                    type="password"
                    autoComplete="new-password"
                    placeholder={
                      service
                        ? translateUi("Leave blank to keep the current credential")
                        : translateUi("Enter a shared credential, or leave blank to configure later")
                    }
                  />
                </FormControl>
                <FormMessage />
              </FormItem>
            )}
          />
          <div className="flex items-center justify-between">
            <Label htmlFor="platform-key-enabled">{translateUi("Enable platform key")}</Label>
            <Switch
              id="platform-key-enabled"
              checked={platform.enabled}
              onCheckedChange={(enabled) => setPlatform({ enabled })}
            />
          </div>
          <Label htmlFor="platform-key-audience">{translateUi("Audience")}</Label>
          <Select
            value={platform.audience}
            onValueChange={(audience) =>
              setPlatform({
                audience: audience as PlatformKeyConfig["audience"],
              })
            }
          >
            <SelectTrigger id="platform-key-audience">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              <SelectItem value="public">{translateUi("All authenticated users")}</SelectItem>
              <SelectItem value="restricted">{translateUi("Selected people and organizations")}</SelectItem>
            </SelectContent>
          </Select>
          {platform.audience === "restricted" && (
            <UserPicker
              selected={platform.allowed_owner_ids}
              onChange={(allowed_owner_ids) =>
                setPlatform({ allowed_owner_ids })
              }
            />
          )}
        </section>
      )}
      <section className="space-y-3">
        <h3 className="type-card-title">{translateUi("Endpoint policy")}</h3>
        <p className="text-13 text-muted-foreground">{translateUi("These HTTP method and path rules apply to every binding of this service, including own keys, platform keys, and agents. An empty restricted list denies every operation.")}</p>
        <Label htmlFor="endpoint-policy-enabled">{translateUi("Restrict allowed endpoints")}</Label>
        <Switch
          id="endpoint-policy-enabled"
          checked={policy != null}
          onCheckedChange={(enabled) =>
            form.setValue(
              "proxy_operation_policy",
              enabled ? { rules: [] } : null,
              { shouldDirty: true, shouldTouch: true, shouldValidate: true },
            )
          }
        />
        {policy && (
          <>
            {policy.rules.map((rule, index) => (
              <div className="flex items-start gap-2" key={index}>
                <Select
                  value={rule.method}
                  onValueChange={(method) =>
                    form.setValue(
                      `proxy_operation_policy.rules.${index}.method`,
                      method as typeof rule.method,
                      { shouldDirty: true, shouldValidate: true },
                    )
                  }
                >
                  <SelectTrigger
                    aria-label={translateUi("Rule {{value1}} method", { value1: index + 1 })}
                    className="w-28"
                  >
                    <SelectValue />
                  </SelectTrigger>
                  <SelectContent>
                    {[
                      "GET",
                      "POST",
                      "PUT",
                      "PATCH",
                      "DELETE",
                      "HEAD",
                      "OPTIONS",
                    ].map((method) => (
                      <SelectItem key={method} value={method}>
                        {method}
                      </SelectItem>
                    ))}
                  </SelectContent>
                </Select>
                <FormField
                  control={form.control}
                  name={`proxy_operation_policy.rules.${index}.path_template`}
                  render={({ field }) => (
                    <FormItem className="flex-1">
                      <FormControl>
                        <Input
                          {...field}
                          aria-label={translateUi("Rule {{value1}} path", { value1: index + 1 })}
                          placeholder="/messages/{id}"
                        />
                      </FormControl>
                      <FormMessage />
                    </FormItem>
                  )}
                />
                <Button
                  type="button"
                  variant="outline"
                  onClick={() =>
                    form.setValue(
                      "proxy_operation_policy",
                      { rules: policy.rules.filter((_, i) => i !== index) },
                      { shouldDirty: true, shouldValidate: true },
                    )
                  }
                >{translateUi("Remove")}</Button>
              </div>
            ))}
            <Button
              type="button"
              variant="outline"
              disabled={policy.rules.length >= 256}
              onClick={() =>
                form.setValue(
                  "proxy_operation_policy",
                  {
                    rules: [
                      ...policy.rules,
                      { method: "GET", path_template: "/" },
                    ],
                  },
                  { shouldDirty: true, shouldValidate: true },
                )
              }
            >{translateUi("Add endpoint rule")}</Button>
          </>
        )}
      </section>
      <BillingLaneFields service={service} />
    </div>
  );
}
