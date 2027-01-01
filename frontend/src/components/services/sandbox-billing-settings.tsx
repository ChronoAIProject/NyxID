import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { useState } from "react";
import { zodResolver } from "@hookform/resolvers/zod";
import { toast } from "sonner";
import {
  useSandboxBillingSettings,
  useUpdateSandboxBillingSettings,
} from "@/hooks/use-sandbox-billing-settings";
import { useAdminOAuthClients } from "@/hooks/use-admin-oauth-clients";
import { useServiceAccounts } from "@/hooks/use-service-accounts";
import {
  sandboxProducerFormSchema,
  type SandboxProducerForm,
  type SandboxBillingSettings as Settings,
} from "@/schemas/sandbox-billing-settings";
import {
  Form,
  FormControl,
  FormDescription,
  FormField,
  FormItem,
  FormLabel,
  FormMessage,
  FormSubmitErrors,
  useAppForm,
} from "@/components/ui/form";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { NativeSelect } from "@/components/ui/native-select";
import { StaleFormNotice } from "@/components/shared/stale-form-notice";

export function SandboxBillingSettings({
  serviceId,
}: {
  readonly serviceId: string;
}) {
  useUiTranslation();
  const query = useSandboxBillingSettings(serviceId);
  return (
    <section className="mt-6 space-y-3 rounded-lg border border-border p-4">
      <h2 className="type-row-title">{translateUi("Sandbox billing")}</h2>
      <p className="text-13 text-muted-foreground">{translateUi("Choose the trusted account for prepaid Sandbox windows or raw usage evidence. Admission follows the CMA Sandbox billing feature flag.")}</p>
      {query.isPending ? (
        <p className="text-13">{translateUi("Loading Sandbox settings…")}</p>
      ) : query.isError ? (
        <p role="alert" className="text-13 text-destructive">{translateUi("Could not load Sandbox settings.")}{" "}
          <Button
            type="button"
            variant="outline"
            onClick={() => void query.refetch()}
          >{translateUi("Retry")}</Button>
        </p>
      ) : (
        <ProducerEditor settings={query.data} />
      )}
      <p className="text-13 text-muted-foreground">{translateUi("Prices and their version history remain in")}{" "}
        <a className="underline" href="/admin/billing?tab=settings">{translateUi("Billing Settings → CMA rate cards")}</a>
        .
      </p>
    </section>
  );
}

function formValues(settings: Settings): SandboxProducerForm {
  return {
    producer: settings.authorized_producer_service_account_id ?? "",
    receiver: settings.standing_receiver_client_id ?? "",
    limit: settings.standing_low_limit_credits ?? "",
  };
}

function ProducerEditor({ settings }: { readonly settings: Settings }) {
  useUiTranslation();
  const [revision, setRevision] = useState(settings.revision);
  const [search, setSearch] = useState("");
  const accounts = useServiceAccounts(1, 100, search || undefined);
  const [receiverSearch, setReceiverSearch] = useState("");
  const clients = useAdminOAuthClients({
    page: 1,
    per_page: 100,
    sort: "client_name",
    is_active: true,
    search: receiverSearch || undefined,
  });
  const receivers = (clients.data?.clients ?? []).filter(
    (client) => client.is_active && client.identity_event_url,
  );
  const mutation = useUpdateSandboxBillingSettings(settings.service_id);
  const form = useAppForm<SandboxProducerForm>({
    resolver: zodResolver(sandboxProducerFormSchema),
    mode: "onChange",
    defaultValues: formValues(settings),
  });
  const selected = form.watch("producer");
  const receiver = form.watch("receiver");
  const limit = form.watch("limit");
  const draftValid = sandboxProducerFormSchema.safeParse({
    producer: selected,
    receiver,
    limit,
  }).success;
  const eligible = (accounts.data?.service_accounts ?? []).filter((account) => {
    const scopes = account.allowed_scopes.split(/\s+/);
    const paidWindows = scopes.includes("billing:sandbox:write");
    const rawEvidence =
      scopes.includes("billing:sandbox-usage:read") &&
      scopes.includes("billing:sandbox-usage:write");

    return (
      account.is_active &&
      (account.purpose ?? "general") === "general" &&
      (paidWindows || rawEvidence)
    );
  });
  const producer = eligible.find((account) => account.id === selected);
  const missingReadScope =
    !!receiver && !!producer &&
    !producer.allowed_scopes.split(/\s+/).includes("billing:sandbox-usage:read");
  const stale = revision !== settings.revision;
  async function save(value: SandboxProducerForm) {
    if (missingReadScope) return;
    try {
      const saved = await mutation.mutateAsync({
        authorized_producer_service_account_id: value.producer || null,
        ...(value.receiver !== (settings.standing_receiver_client_id ?? "") && {
          standing_receiver_client_id: value.receiver || null,
        }),
        ...(value.limit !== (settings.standing_low_limit_credits ?? "") && {
          standing_low_limit_credits: value.limit || null,
        }),
        expected_revision: revision,
      });
      setRevision(saved.revision);
      form.reset(formValues(saved));
      toast.success(translateUi("Sandbox billing settings saved"));
    } catch (error) {
      form.setError("root", {
        message:
          error instanceof Error
            ? error.message
            : translateUi("Could not save Sandbox settings."),
      });
    }
  }
  return (
    <Form {...form}>
      <form className="space-y-3" onSubmit={form.handleSubmit(save)}>
        {stale && (
          <StaleFormNotice
            onReload={() => {
              setRevision(settings.revision);
              form.reset(formValues(settings));
            }}
          />
        )}
        <Label htmlFor="sandbox-producer-search">{translateUi("Search service accounts")}</Label>
        <Input
          id="sandbox-producer-search"
          value={search}
          onChange={(event) => setSearch(event.target.value)}
          placeholder={translateUi("Search by name")}
        />
        <FormField
          control={form.control}
          name="producer"
          render={({ field }) => (
            <FormItem>
              <FormLabel>{translateUi("Authorized producer service account")}</FormLabel>
              <FormControl>
                <NativeSelect
                  {...field}
                  disabled={accounts.isPending || accounts.isError}
                >
                  <option value="">{translateUi("Not configured")}</option>
                  {selected &&
                    !eligible.some((account) => account.id === selected) && (
                      <option value={selected}>
                        {selected}{translateUi(" (current selection)")}</option>
                    )}
                  {eligible.map((account) => (
                    <option key={account.id} value={account.id}>
                      {account.name} ({account.id})
                    </option>
                  ))}
                </NativeSelect>
              </FormControl>
              <FormMessage>
                {missingReadScope && translateUi("Choose a producer with billing:sandbox-usage:read.")}
              </FormMessage>
            </FormItem>
          )}
        />
        {accounts.isError && (
          <p role="alert" className="text-13 text-destructive">{translateUi("Could not load service accounts.")}{" "}
            <Button
              type="button"
              variant="outline"
              onClick={() => void accounts.refetch()}
            >{translateUi("Retry")}</Button>
          </p>
        )}
        <p className="text-13 text-muted-foreground">{translateUi("Active General accounts qualify with billing:sandbox:write for paid windows or with both billing:sandbox-usage:read and billing:sandbox-usage:write for raw evidence. Each API requires its own scope on the token and live account. Saving restricts account and credential management to platform admins. When unset, Sandbox billing requests are refused. Submit evidence for funded windows before replacing the producer. Rotate its credentials to keep the same identity.")}</p>
        <Label htmlFor="sandbox-receiver-search">
          {translateUi("Search OAuth clients for a receiver")}
        </Label>
        <Input
          id="sandbox-receiver-search"
          value={receiverSearch}
          onChange={(event) => setReceiverSearch(event.target.value)}
          placeholder={translateUi("Search by name")}
        />
        <FormField
          control={form.control}
          name="receiver"
          rules={{ deps: ["producer", "limit"] }}
          render={({ field }) => (
            <FormItem>
              <FormLabel>{translateUi("Credit standing receiver")}</FormLabel>
              <FormControl>
                <NativeSelect {...field}>
                  <option value="">{translateUi("Not configured")}</option>
                  {receiver && !receivers.some((client) => client.id === receiver) && (
                    <option value={receiver}>
                      {receiver}{translateUi(" (current selection)")}
                    </option>
                  )}
                  {receivers.map((client) => (
                    <option key={client.id} value={client.id}>
                      {client.client_name} ({client.id})
                    </option>
                  ))}
                </NativeSelect>
              </FormControl>
              <FormDescription>
                {translateUi("Only this OAuth client receives credit standing changes. Leave it unset to disable standing checks and notifications. The producer needs billing:sandbox-usage:read.")}
              </FormDescription>
              <FormMessage />
            </FormItem>
          )}
        />
        {clients.isError && (
          <p role="alert" className="text-13 text-destructive">
            {translateUi("Could not load credit standing receivers.")}{" "}
            <Button type="button" variant="outline" onClick={() => void clients.refetch()}>
              {translateUi("Retry")}
            </Button>
          </p>
        )}
        <FormField
          control={form.control}
          name="limit"
          render={({ field }) => (
            <FormItem>
              <FormLabel>{translateUi("Low credit limit (credits)")}</FormLabel>
              <FormControl>
                <Input {...field} inputMode="decimal" autoComplete="off" />
              </FormControl>
              <FormDescription>
                {translateUi("Set a positive limit when selecting a receiver. Low credit starts at this limit or the last hour’s spending, whichever is higher. A grant about to expire can also trigger it.")}
              </FormDescription>
              <FormMessage />
            </FormItem>
          )}
        />
        {form.formState.errors.root && (
          <p role="alert" className="text-13 text-destructive">
            {form.formState.errors.root.message}
          </p>
        )}
        <FormSubmitErrors />
        <Button
          type="submit"
          disabled={
            !form.formState.isDirty ||
            !draftValid ||
            missingReadScope ||
            mutation.isPending ||
            stale ||
            accounts.isError
          }
        >
          {mutation.isPending ? translateUi("Saving…") : translateUi("Save Sandbox settings")}
        </Button>
      </form>
    </Form>
  );
}
