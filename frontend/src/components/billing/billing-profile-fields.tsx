import { useEffect, useId, useRef, useState } from "react";
import { getAssistantIdentityRevision } from "@/lib/assistant/identity";
import { useAuthStore } from "@/stores/auth-store";
import type { UseFormReturn } from "react-hook-form";
import { useAppForm } from "@/components/ui/form";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { NativeSelect } from "@/components/ui/native-select";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { translateUi, useUiTranslation } from "@/i18n/use-ui-translation";
import {
  useBillingProfile,
  useUpdateBillingProfile,
  useSyncBillingProfile,
  useProvisionBillingWallet,
} from "@/hooks/use-billing";
import {
  billingProfileIsSynced,
  billingProfileUpdateSchema,
  type BillingProfile,
} from "@/schemas/billing";

export const PROFILE_SYNC_PENDING =
  "Your billing details are saved but not ready for payment. Retry syncing before continuing.";
type ProfileFields = {
  customer_type: "individual" | "company";
  legal_name: string;
  registration_number: string;
  tax_id: string;
  line1: string;
  line2: string;
  city: string;
  state: string;
  postal_code: string;
  country: string;
};
const emptyFields: ProfileFields = {
  customer_type: "individual",
  legal_name: "",
  registration_number: "",
  tax_id: "",
  line1: "",
  line2: "",
  city: "",
  state: "",
  postal_code: "",
  country: "",
};
function fields(profile?: BillingProfile): ProfileFields {
  return {
    customer_type: profile?.customer_type ?? "individual",
    legal_name: profile?.legal_name ?? "",
    registration_number: profile?.registration_number ?? "",
    tax_id: profile?.tax_id ?? "",
    line1: profile?.address?.line1 ?? "",
    line2: profile?.address?.line2 ?? "",
    city: profile?.address?.city ?? "",
    state: profile?.address?.state ?? "",
    postal_code: profile?.address?.postal_code ?? "",
    country: profile?.address?.country ?? "",
  };
}
const PROFILE_READ_ERROR = "Billing details could not be loaded. Retry to add or update invoice details.";
const PROFILE_REVIEW_REQUIRED = "Your billing details need review. Contact support before continuing to payment.";
const optional = (value: string) => value.trim() || null;

// Shared form owner for checkout and the persistent details editor.
// eslint-disable-next-line react-refresh/only-export-components
export function useBillingProfileEditor(ownerId?: string) {
  const query = useBillingProfile(ownerId);
  const update = useUpdateBillingProfile(ownerId);
  const sync = useSyncBillingProfile(ownerId);
  const provision = useProvisionBillingWallet();
  const form = useAppForm<ProfileFields>({ defaultValues: emptyFields });
  const alive = useRef(true);
  const submittedDetails = useRef(false);
  useEffect(() => {
    alive.current = true;
    return () => {
      alive.current = false;
    };
  }, []);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string>();
  const dirty = form.formState.isDirty;
  useEffect(() => {
    if (query.data && !dirty) form.reset(fields(query.data));
  }, [query.data, dirty, form]);
  async function save(): Promise<BillingProfile> {
    if (!query.data)
      throw new Error(
        PROFILE_READ_ERROR,
      );
    if (!form.formState.isDirty) return query.data;
    const value = form.getValues();
    const address = [
      value.line1,
      value.line2,
      value.city,
      value.state,
      value.postal_code,
      value.country,
    ].some((v) => v.trim());
    const parsed = billingProfileUpdateSchema.safeParse({
      customer_type: value.customer_type,
      legal_name: optional(value.legal_name),
      registration_number: optional(value.registration_number),
      tax_id: optional(value.tax_id),
      address: address
        ? {
            line1: optional(value.line1),
            line2: optional(value.line2),
            city: optional(value.city),
            state: optional(value.state),
            postal_code: optional(value.postal_code),
            country: value.country.trim().toUpperCase(),
          }
        : null,
    });
    form.clearErrors();
    if (!parsed.success) {
      for (const issue of parsed.error.issues) {
        const key = String(issue.path.at(-1)) as keyof ProfileFields;
        form.setError(key, {
          message:
            key === "legal_name"
              ? translateUi("Enter the company legal name.")
              : key === "country"
                ? translateUi("Enter a two-letter country code, such as SG.")
                : translateUi("Check the billing details and try again."),
        });
      }
      throw new Error("Check the billing details and try again.");
    }
    submittedDetails.current = true;
    const result = await update.mutateAsync(parsed.data);
    form.reset(fields(result));
    return result;
  }
  async function run<T>(action: () => Promise<T>): Promise<T | undefined> {
    setBusy(true);
    setError(undefined);
    try {
      return await action();
    } catch (cause) {
      setError(
        cause instanceof Error &&
          [
            "Check the billing details and try again.",
            PROFILE_SYNC_PENDING,
          ].includes(cause.message)
          ? cause.message
          : "Billing details could not be saved or synced. Your inputs are kept. Try again.",
      );
      return undefined;
    } finally {
      setBusy(false);
    }
  }
  async function retry() {
    return run(async () => {
      const profile = await sync.mutateAsync();
      if (!billingProfileIsSynced(profile)) setError(profile.lago_sync_status === "held_tax_guard" ? PROFILE_REVIEW_REQUIRED : PROFILE_SYNC_PENDING);
      return profile;
    });
  }
  async function prepare(): Promise<boolean> {
    // Optional details must not make an untouched checkout depend on this GET.
    // The authoritative top-up endpoint still refuses an unsynced saved profile.
    if (query.isError && !form.formState.isDirty && !submittedDetails.current) return true;
    const ready = await run(async () => {
      const actor = useAuthStore.getState().user?.id;
      const revision = getAssistantIdentityRevision();
      const current = () =>
        alive.current && useAuthStore.getState().user?.id === actor && getAssistantIdentityRevision() === revision;
      let profile = await save();
      const submittedVersion = profile.version;
      if (!current()) return false;
      if (profile.version === 0) return true;
      if (profile.lago_sync_status === "not_provisioned") {
        // Personal setup belongs to the backend lifecycle. Checkout can only
        // observe its profile sync; organization setup remains explicit.
        if (ownerId) await provision.mutateAsync({ owner_id: ownerId });
        if (!current()) return false;
        // Provisioning performs the sync; GET only observes it. Stop after five reads.
        const deadline = Date.now() + 10_000;
        for (let attempt = 0; attempt < 5 && Date.now() < deadline; attempt++) {
          if (!current()) return false;
          let timeout: ReturnType<typeof setTimeout> | undefined;
          const result = await Promise.race([
            query.refetch(),
            new Promise<never>((_, reject) => {
              timeout = setTimeout(
                () => reject(new Error(PROFILE_SYNC_PENDING)),
                Math.max(0, deadline - Date.now()),
              );
            }),
          ]).finally(() => clearTimeout(timeout));
          if (!current()) return false;
          if (result.error || !result.data)
            throw result.error ?? new Error(PROFILE_SYNC_PENDING);
          profile = result.data;
          if (
            (billingProfileIsSynced(profile) &&
              profile.version >= submittedVersion) ||
            profile.lago_sync_status !== "not_provisioned"
          )
            break;
          if (attempt < 4)
            await new Promise((resolve) => setTimeout(resolve, 1_500));
        }
      }
      if (
        !billingProfileIsSynced(profile) ||
        profile.version < submittedVersion
      ) {
        setError(profile.lago_sync_status === "held_tax_guard" ? PROFILE_REVIEW_REQUIRED : PROFILE_SYNC_PENDING);
        return false;
      }
      return true;
    });
    return ready === true;
  }
  return {
    query,
    form,
    busy,
    error,
    save: () => run(save),
    retry,
    prepare,
    discard: () => {
      form.reset(fields(query.data));
      setError(undefined);
    },
  };
}

export function BillingProfileFields({
  form,
  disabled,
}: {
  form: UseFormReturn<ProfileFields>;
  disabled: boolean;
}) {
  useUiTranslation();
  const id = useId();
  const items: {
    name: Exclude<keyof ProfileFields, "customer_type">;
    label: string;
    max: number;
    autocomplete?: string;
  }[] = [
    {
      name: "legal_name",
      label: "Legal / company name",
      max: 200,
      autocomplete: "organization",
    },
    {
      name: "registration_number",
      label: "Company registration / UEN (optional)",
      max: 64,
    },
    { name: "tax_id", label: "GST / tax ID (optional)", max: 64 },
    {
      name: "line1",
      label: "Address line 1",
      max: 200,
      autocomplete: "address-line1",
    },
    {
      name: "line2",
      label: "Address line 2",
      max: 200,
      autocomplete: "address-line2",
    },
    { name: "city", label: "City", max: 100, autocomplete: "address-level2" },
    {
      name: "state",
      label: "State / province",
      max: 100,
      autocomplete: "address-level1",
    },
    {
      name: "postal_code",
      label: "Postal code",
      max: 32,
      autocomplete: "postal-code",
    },
    { name: "country", label: "Country code", max: 2, autocomplete: "country" },
  ];
  return (
    <fieldset disabled={disabled} className="space-y-3">
      <div className="space-y-1">
        <Label htmlFor={`${id}-type`}>{translateUi("Customer type")}</Label>
        <NativeSelect id={`${id}-type`} {...form.register("customer_type")}>
          <option value="individual">{translateUi("Individual")}</option>
          <option value="company">{translateUi("Company")}</option>
        </NativeSelect>
      </div>
      <p className="type-secondary text-muted-foreground">
        {translateUi(
          "Company registration and GST / tax ID are optional. Companies without GST registration can leave the tax ID empty.",
        )}
      </p>
      <div className="grid gap-3 sm:grid-cols-2">
        {items.map((item) => (
          <div className="min-w-0 space-y-1" key={item.name}>
            <Label htmlFor={`${id}-${item.name}`}>
              {translateUi(item.label)}
            </Label>
            <Input
              id={`${id}-${item.name}`}
              // Native maxLength counts UTF-16 units. Allow two per scalar;
              // the shared profile schema enforces the actual character cap.
              maxLength={item.name === "country" ? item.max : item.max * 2}
              autoComplete={item.autocomplete}
              {...form.register(item.name)}
              aria-invalid={Boolean(form.formState.errors[item.name])}
              aria-describedby={
                form.formState.errors[item.name]
                  ? `${id}-${item.name}-error`
                  : undefined
              }
            />
            {form.formState.errors[item.name] && (
              <p
                id={`${id}-${item.name}-error`}
                role="alert"
                className="type-validation-error text-destructive"
              >
                {form.formState.errors[item.name]?.message}
              </p>
            )}
          </div>
        ))}
      </div>
      <p className="type-secondary text-muted-foreground">
        {translateUi(
          "Use a two-letter country code, such as SG. Changes apply to future invoices. A GST / tax ID does not change your tax treatment.",
        )}
      </p>
    </fieldset>
  );
}

export function BillingProfileStatus({ profile }: { profile: BillingProfile }) {
  useUiTranslation();
  const synced = billingProfileIsSynced(profile);
  return (
    <Badge
      variant={
        synced ? "success" : profile.version === 0 ? "secondary" : "warning"
      }
    >
      {synced
        ? translateUi("Billing details synced")
        : profile.version === 0
          ? translateUi("No billing details saved")
          : profile.lago_sync_status === "held_tax_guard"
            ? translateUi("Billing details need review")
            : profile.lago_sync_status === "not_provisioned"
              ? translateUi("Billing details saved; wallet setup needed")
              : translateUi("Billing details waiting to sync")}
    </Badge>
  );
}

export function BillingProfileFeedback({
  editor,
}: {
  editor: ReturnType<typeof useBillingProfileEditor>;
}) {
  useUiTranslation();
  return (
    <>
      {editor.error && !editor.query.isError && (
        <p role="alert" className="type-secondary text-destructive">
          {translateUi(editor.error)}
        </p>
      )}
      {editor.query.isError && (
        <p role="alert" className="type-secondary text-destructive">
          {translateUi(PROFILE_READ_ERROR)}{" "}
          <Button
            type="button"
            variant="outline"
            size="sm"
            onClick={() => void editor.query.refetch()}
          >
            {translateUi("Retry")}
          </Button>
        </p>
      )}
      {editor.query.data?.lago_sync_status === "held_tax_guard" && !editor.error && <p role="alert" className="type-secondary text-muted-foreground">{translateUi(PROFILE_REVIEW_REQUIRED)}</p>}
      {editor.query.data &&
        editor.query.data.lago_sync_status !== "held_tax_guard" &&
        editor.query.data.version > 0 &&
        !billingProfileIsSynced(editor.query.data) && (
          <Button
            type="button"
            variant="outline"
            size="sm"
            disabled={editor.busy || editor.form.formState.isDirty}
            onClick={() => void editor.retry()}
          >
            {translateUi("Retry syncing billing details")}
          </Button>
        )}
    </>
  );
}
