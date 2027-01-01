import { useState } from "react";
import { zodResolver } from "@hookform/resolvers/zod";
import { toast } from "sonner";
import { translateUi, useUiTranslation } from "@/i18n/use-ui-translation";
import { getFormattingLocale } from "@/lib/formatting-locale";
import { useAdminUsers } from "@/hooks/use-admin";
import {
  usePreviewSandboxPolicy,
  usePublishSandboxPolicy,
  useSandboxPolicies,
} from "@/hooks/use-sandbox-policies";
import {
  previewRequest,
  sandboxPolicyFormSchema,
  sandboxSizingFormSchema,
  type SandboxPolicy,
  type SandboxPolicyForm,
  type SandboxPolicyPreview,
  type SandboxPreviewRequest,
  type SandboxSizingForm,
} from "@/schemas/sandbox-policies";
import { ErrorBanner } from "@/components/shared/error-banner";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import {
  Form,
  FormControl,
  FormDescription,
  FormField,
  FormItem,
  FormLabel,
  FormMessage,
  useAppForm,
} from "@/components/ui/form";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { NativeSelect } from "@/components/ui/native-select";
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "@/components/ui/table";

type Publication = ReturnType<typeof usePublishSandboxPolicy>;
const MARGIN_MS = 10 * 60_000;

function messageOf(error: unknown, fallback: string) {
  return error instanceof Error ? error.message : fallback;
}

/** `datetime-local` takes local time without a zone. */
function startInput(instant: number) {
  const start = new Date(instant);
  return new Date(start.getTime() - start.getTimezoneOffset() * 60_000)
    .toISOString()
    .slice(0, 19);
}

function policyTime(instant: string) {
  return new Date(instant).toLocaleString(getFormattingLocale(), {
    year: "numeric",
    month: "short",
    day: "numeric",
    hour: "2-digit",
    minute: "2-digit",
    second: "2-digit",
    hourCycle: "h23",
    timeZoneName: "shortOffset",
  });
}

export function SandboxUsagePolicies({
  serviceId,
}: {
  readonly serviceId: string;
}) {
  useUiTranslation();
  const history = useSandboxPolicies(serviceId);
  const publish = usePublishSandboxPolicy(serviceId);
  const latest = history.data?.[0];
  return (
    <section className="mt-6 space-y-3 rounded-lg border border-border p-4">
      <h2 className="type-row-title">{translateUi("Sandbox usage policy")}</h2>
      <p className="text-13 text-muted-foreground">
        {translateUi("A policy selects one person, the start, the usage streams and the prepaid buffer. Publishing it does not turn on debit. Published versions cannot be changed.")}
      </p>
      {history.isPending && <p className="text-13">{translateUi("Loading Sandbox policies…")}</p>}
      {history.isError && (
        <ErrorBanner
          message={translateUi("Could not load Sandbox policies.")}
          onRetry={() => void history.refetch()}
        />
      )}
      {history.data && (
        <PolicyEditor key={latest?.account_id ?? "first"} serviceId={serviceId} latest={latest} publish={publish} />
      )}
      {/* Outside the editor, so a refusal stays when the history has moved on. */}
      {publish.isError && (
        <ErrorBanner
          message={messageOf(
            publish.error,
            translateUi("Could not publish the policy. Check the history before you try again."),
          )}
        />
      )}
      {!!history.data?.length && (
        <Table>
          <TableHeader>
            <TableRow>
              <TableHead>{translateUi("Version")}</TableHead>
              <TableHead>{translateUi("Person")}</TableHead>
              <TableHead>{translateUi("Effective from")}</TableHead>
              <TableHead>{translateUi("Prepaid buffer (credits)")}</TableHead>
              <TableHead>{translateUi("Usage streams")}</TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            {history.data.map((policy) => (
              <TableRow key={policy.version}>
                <TableCell>{policy.version}</TableCell>
                <TableCell>{policy.account_id}</TableCell>
                <TableCell>{policyTime(policy.effective_from)}</TableCell>
                <TableCell>{policy.buffer_credits}</TableCell>
                <TableCell>{policy.stream_count}</TableCell>
              </TableRow>
            ))}
          </TableBody>
        </Table>
      )}
    </section>
  );
}

function PolicyEditor({
  serviceId,
  latest,
  publish,
}: {
  readonly publish: Publication;
  readonly serviceId: string;
  readonly latest?: SandboxPolicy;
}) {
  useUiTranslation();
  const preview = usePreviewSandboxPolicy(serviceId);
  const [request, setRequest] = useState<SandboxPreviewRequest>();
  const form = useAppForm<SandboxSizingForm>({
    resolver: zodResolver(sandboxSizingFormSchema),
    defaultValues: {
      account: latest?.account_id ?? "",
      sandboxes: "",
      cpu: "",
      memory: "",
      disk: "",
      lag: "",
      stop: "",
    },
  });
  const fields = [
    ["sandboxes", translateUi("Sandboxes at the same time")],
    ["cpu", translateUi("Largest CPU (millicores)")],
    ["memory", translateUi("Largest memory (MiB)")],
    ["disk", translateUi("Largest disk (GiB)")],
    ["lag", translateUi("Reporting and processing lag (seconds)")],
    ["stop", translateUi("Time to stop, with one retry (seconds)")],
  ] as const;
  const submit = (value: SandboxSizingForm) => {
    const input = previewRequest(value);
    setRequest(input);
    publish.reset();
    preview.mutate(input);
  };
  return (
    <div className="space-y-4">
      <Form {...form}>
        <form
          className="space-y-3"
          // A changed value makes the shown preview wrong, so drop it.
          onChange={() => preview.reset()}
          onSubmit={(event) => void form.handleSubmit(submit)(event)}
        >
          <FormField
            control={form.control}
            name="account"
            render={({ field }) => (
              <FormItem>
                {latest ? (
                  <>
                    <FormLabel>{translateUi("Person")}</FormLabel>
                    <FormControl>
                      <Input {...field} readOnly />
                    </FormControl>
                    <FormDescription>
                      {translateUi("Only one person can be billed for Sandboxes at present.")}
                    </FormDescription>
                  </>
                ) : (
                  <PersonSelect value={field.value} onChange={field.onChange} />
                )}
                <FormMessage />
              </FormItem>
            )}
          />
          {fields.map(([name, label]) => (
            <FormField
              key={name}
              control={form.control}
              name={name}
              render={({ field }) => (
                <FormItem>
                  <FormLabel>{label}</FormLabel>
                  <FormControl>
                    <Input {...field} inputMode="numeric" autoComplete="off" />
                  </FormControl>
                  <FormMessage />
                </FormItem>
              )}
            />
          ))}
          {preview.isError && (
            <ErrorBanner
              message={messageOf(
                preview.error,
                translateUi("Could not preview the policy."),
              )}
            />
          )}
          <Button type="submit" variant="outline" disabled={preview.isPending}>
            {preview.isPending
              ? translateUi("Checking…")
              : translateUi("Preview policy")}
          </Button>
        </form>
      </Form>
      {preview.data && request && preview.data.version === (latest?.version ?? 0) && (
        <PublishForm
          key={preview.submittedAt}
          publish={publish}
          request={request}
          preview={preview.data}
        />
      )}
    </div>
  );
}

function PersonSelect({
  value,
  onChange,
}: {
  readonly value: string;
  readonly onChange: (id: string) => void;
}) {
  useUiTranslation();
  const [search, setSearch] = useState("");
  const people = useAdminUsers(1, 100, search.trim() || undefined, "person");
  const active = (people.data?.users ?? []).filter((user) => user.is_active);
  return (
    <>
      <Label htmlFor="sandbox-policy-person-search">{translateUi("Search people")}</Label>
      <Input
        id="sandbox-policy-person-search"
        value={search}
        onChange={(event) => setSearch(event.target.value)}
        placeholder={translateUi("Search by name")}
      />
      <FormLabel>{translateUi("Person")}</FormLabel>
      <FormControl>
        <NativeSelect
          value={value}
          onChange={(event) => onChange(event.target.value)}
          disabled={people.isPending || people.isError}
        >
          <option value="">{translateUi("Nobody selected")}</option>
          {value && !active.some((user) => user.id === value) && (
            <option value={value}>
              {value}
              {translateUi(" (current selection)")}
            </option>
          )}
          {active.map((user) => (
            <option key={user.id} value={user.id}>
              {user.display_name ?? user.email} ({user.id})
            </option>
          ))}
        </NativeSelect>
      </FormControl>
      {people.isError && (
        <ErrorBanner
          message={translateUi("Could not load people.")}
          onRetry={() => void people.refetch()}
        />
      )}
    </>
  );
}

function PublishForm({
  publish,
  request,
  preview,
}: {
  readonly publish: Publication;
  readonly request: SandboxPreviewRequest;
  readonly preview: SandboxPolicyPreview;
}) {
  useUiTranslation();
  const earliest = Date.parse(preview.earliest_effective_from);
  const latest = Date.parse(preview.latest_effective_from);
  const form = useAppForm<SandboxPolicyForm>({
    resolver: zodResolver(sandboxPolicyFormSchema),
    defaultValues: {
      start: startInput(Math.min(earliest + MARGIN_MS, latest)),
      buffer: preview.minimum_buffer_credits,
      streams: preview.streams.map((stream) => stream.stream_id),
    },
  });
  const submit = async (value: SandboxPolicyForm) => {
    const start = new Date(value.start);
    if (start.getTime() < earliest) {
      form.setError("start", {
        message: translateUi("Choose a start at or after the earliest allowed time."),
      });
      return;
    }
    if (start.getTime() > latest) {
      form.setError("start", {
        message: translateUi("Choose a start no later than the latest allowed time."),
      });
      return;
    }
    try {
      await publish.mutateAsync({
        ...request,
        expected_version: preview.version,
        effective_from: start.toISOString(),
        buffer_credits: value.buffer,
        streams: preview.streams.filter((stream) =>
          value.streams.includes(stream.stream_id),
        ),
      });
      toast.success(translateUi("Sandbox policy published"));
    } catch {
      // The editor shows the refusal and the history reloads.
    }
  };
  const facts = [
    [translateUi("Earliest start"), policyTime(preview.earliest_effective_from)],
    [translateUi("Latest start"), policyTime(preview.latest_effective_from)],
    [translateUi("Highest cost of one Sandbox per minute, with tax"), preview.peak_credits_per_minute],
    [translateUi("Smallest allowed buffer"), preview.minimum_buffer_credits],
    [translateUi("Low credit limit (credits)"), preview.low_limit_credits],
  ];
  return (
    <Form {...form}>
      <form
        className="space-y-3 rounded-md border border-border p-3"
        noValidate
        onSubmit={(event) => void form.handleSubmit(submit)(event)}
      >
        <dl className="space-y-1 text-13">
          {facts.map(([label, value]) => (
            <div key={label} className="flex justify-between gap-3">
              <dt className="text-muted-foreground">{label}</dt>
              <dd>{value}</dd>
            </div>
          ))}
        </dl>
        <FormField
          control={form.control}
          name="start"
          render={({ field }) => (
            <FormItem>
              <FormLabel>{translateUi("Effective from (local time)")}</FormLabel>
              <FormControl>
                <Input
                  {...field}
                  type="datetime-local"
                  step="1"
                  min={startInput(earliest)}
                  max={startInput(latest)}
                />
              </FormControl>
              <FormMessage />
            </FormItem>
          )}
        />
        <FormField
          control={form.control}
          name="buffer"
          render={({ field }) => (
            <FormItem>
              <FormLabel>{translateUi("Prepaid buffer (credits)")}</FormLabel>
              <FormControl>
                <Input {...field} inputMode="decimal" autoComplete="off" />
              </FormControl>
              <FormDescription>
                {translateUi("Between the smallest allowed buffer and the low credit limit.")}
              </FormDescription>
              <FormMessage />
            </FormItem>
          )}
        />
        <FormField
          control={form.control}
          name="streams"
          render={({ field }) => (
            <FormItem>
              <fieldset className="space-y-2">
                <Label asChild>
                  <legend>{translateUi("Usage streams")}</legend>
                </Label>
                <p className="text-13 text-muted-foreground">
                  {translateUi("Usage of a stream that is not selected is not billed under this version.")}
                </p>
                {preview.streams_truncated && (
                  <p className="text-13">
                    {translateUi("Only the 1,000 streams with the most recent usage are shown. Use the API to include older streams.")}
                  </p>
                )}
                {preview.streams.length === 0 && (
                  <p className="text-13">{translateUi("This person has no validated usage stream yet.")}</p>
                )}
                {preview.streams.map(({ stream_id, sequence }) => (
                  <Label key={stream_id} className="flex items-center gap-3">
                    <Checkbox
                      checked={field.value.includes(stream_id)}
                      onCheckedChange={(on) =>
                        field.onChange(
                          on === true
                            ? [...field.value, stream_id]
                            : field.value.filter((id) => id !== stream_id),
                        )
                      }
                    />
                    <span>
                      {stream_id} ({translateUi("position")} {sequence})
                    </span>
                  </Label>
                ))}
              </fieldset>
              <FormMessage />
            </FormItem>
          )}
        />
        {preview.version === 0 && (
          <p className="text-13">
            {translateUi("For now, you cannot change the selected person after publishing.")}
          </p>
        )}
        <Button type="submit" disabled={publish.isPending || publish.isSuccess}>
          {publish.isPending
            ? translateUi("Publishing…")
            : translateUi("Publish policy version")}
        </Button>
      </form>
    </Form>
  );
}
