import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { Label } from "@/components/ui/label";
import { useState } from "react";
import { zodResolver } from "@hookform/resolvers/zod";
import { useWatch } from "react-hook-form";
import { Check } from "lucide-react";
import { toast } from "sonner";
import { ApiError } from "@/lib/api-client";
import { firstNestedErrorMessage } from "@/lib/form-errors";
import { ErrorBanner } from "@/components/shared/error-banner";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogBody,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import {
  useAppForm,
  Form,
  FormControl,
  FormField,
  FormItem,
  FormLabel,
  FormMessage,
} from "@/components/ui/form";
import { Input } from "@/components/ui/input";
import {
  useCreateServicePool,
  useUpdateServicePool,
  useReloadServicePool,
} from "@/hooks/use-pools";
import {
  createServicePoolSchema,
  defaultFailoverPolicy,
  type CreateServicePoolInput,
  type FailoverPolicy,
  type PoolStrategy,
  type ServicePool,
} from "@/schemas/pools";
import { poolEditorDefaults, poolEditorPayload } from "./pool-editor-state";
import { PoolConnectionsEditor } from "./pool-connections-editor";
import { Choice, PolicyEditor, Toggle } from "./pool-controls";
import { message, readOnlyPreview, strategyLabels } from "./pool-labels";
import type { PoolOperation } from "./pool-operation-check";
import { PoolStrategyIcon, ServicePoolIcon } from "./service-pool-icons";

export function PoolEditor({
  pool,
  orgId,
  ownerLabel = "Personal",
  onClose,
  onCloseAutoFocus,
}: {
  pool?: ServicePool;
  orgId?: string;
  ownerLabel?: string;
  onClose: () => void;
  onCloseAutoFocus?: (event: Event) => void;
}) {
  useUiTranslation();
  const create = useCreateServicePool();
  const update = useUpdateServicePool();
  const reload = useReloadServicePool();
  const [revision, setRevision] = useState(pool?.config_revision ?? 0);
  const [conflict, setConflict] = useState(false);
  const form = useAppForm<CreateServicePoolInput>({
    resolver: (input, context, options) =>
      zodResolver(
        createServicePoolSchema.refine(
          (input) => Boolean(pool) || input.members.length > 0,
          {
            path: ["members"],
            message: "Add at least one connection to create a pool.",
          },
        ),
      )(poolEditorPayload(input), context, options),
    mode: "onChange",
    defaultValues: poolEditorDefaults(pool),
  });
  const values = useWatch({ control: form.control });
  const priority = values.strategy === "priority";
  const [operation, setOperation] = useState<PoolOperation | null>(null);
  const [slugEdited, setSlugEdited] = useState(Boolean(pool));
  function setContract(contract: "same_api" | "ai_chat") {
    form.setValue("member_contract", contract);
    setOperation(null);
    if (contract === "same_api")
      form.setValue(
        "members",
        form.getValues("members").map((m) => ({ ...m, model: null })),
      );
    void form.trigger();
  }
  function setStrategy(value: string) {
    const strategy = value as CreateServicePoolInput["strategy"];
    form.setValue("strategy", strategy);
    void form.trigger();
  }
  async function reloadLatest() {
    if (!pool) return;
    try {
      const latest = await reload.mutateAsync(pool.id);
      form.reset(poolEditorDefaults(latest));
      setRevision(latest.config_revision ?? 0);
      setConflict(false);
      setOperation(null);
    } catch (error) {
      form.setError("root", { message: message(error) });
    }
  }
  async function save(input: CreateServicePoolInput) {
    if (readOnlyPreview) return;
    try {
      const normalized = {
        ...input,
        members: input.members.map((m) => ({
          ...m,
          model: m.model?.trim() || null,
        })),
      };
      if (pool)
        await update.mutateAsync({
          ...normalized,
          poolId: pool.id,
          expected_revision: revision,
          description: input.description?.trim() || null,
        });
      else
        await create.mutateAsync({
          ...normalized,
          description: input.description?.trim() || undefined,
          org_id: orgId,
        });
      toast.success(translateUi(pool ? "Service pool saved" : "Service pool created"));
      onClose();
    } catch (error) {
      if (error instanceof ApiError && error.status === 409) setConflict(true);
      form.setError("root", { message: message(error) });
    }
  }
  const pending = create.isPending || update.isPending || reload.isPending;
  const { isDirty, isValid, errors } = form.formState;
  const rootError = errors.root?.message ?? firstNestedErrorMessage(errors);
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open && !pending) onClose();
      }}
    >
      <DialogContent
        onCloseAutoFocus={onCloseAutoFocus}
        scrollMode="body"
        className="data-[state=open]:!animate-none md:data-[state=open]:!animate-none md:max-w-2xl [&_input:focus-visible]:border-primary [&_input:focus-visible]:ring-1 [&_input:focus-visible]:ring-primary/40"
      >
        <DialogHeader>
          <DialogTitle className="flex items-center gap-2">
            <ServicePoolIcon className="size-4 shrink-0" />
            {pool ? translateUi("Edit service pool") : translateUi("Create service pool")}
          </DialogTitle>
          <DialogDescription className="text-14">{translateUi("Group your connections under one name. Owned by")}{" "}
            {orgId ? ownerLabel : translateUi("you")}.
          </DialogDescription>
        </DialogHeader>
        <Form {...form}>
          <form onSubmit={form.handleSubmit(save)} className="min-h-0 gap-4">
            <DialogBody className="space-y-5 pr-1">
              <div className="grid gap-3 sm:grid-cols-2">
                <FormField
                  control={form.control}
                  name="name"
                  render={({ field }) => (
                    <FormItem>
                      <FormLabel>{translateUi("Name")}</FormLabel>
                      <FormControl>
                        <Input
                          {...field}
                          placeholder={translateUi("Reliable AI")}
                          onChange={(e) => {
                            field.onChange(e);
                            if (!slugEdited)
                              form.setValue(
                                "slug",
                                e.target.value
                                  .toLowerCase()
                                  .replace(/[^a-z0-9]+/g, "-")
                                  .slice(0, 80)
                                  .replace(/^-|-$/g, ""),
                                { shouldTouch: false },
                              );
                          }}
                        />
                      </FormControl>
                      <FormMessage />
                    </FormItem>
                  )}
                />
                <FormField
                  control={form.control}
                  name="slug"
                  render={({ field }) => (
                    <FormItem>
                      <FormLabel>{translateUi("Pool slug")}</FormLabel>
                      <FormControl>
                        <Input
                          {...field}
                          placeholder="reliable-ai"
                          onChange={(e) => {
                            setSlugEdited(true);
                            field.onChange(e);
                          }}
                        />
                      </FormControl>
                      <p className="text-13 text-muted-foreground">{translateUi("The stable name used by your apps and CLI.")}</p>
                      <FormMessage />
                    </FormItem>
                  )}
                />
              </div>
              <div className="space-y-2">
                <Choice
                  label={translateUi("Routing")}
                  value={values.strategy ?? "priority"}
                  options={Object.entries(strategyLabels).map(
                    ([strategy, label]) => [
                      strategy,
                      <span className="flex items-center gap-2" key={strategy}>
                        <PoolStrategyIcon
                          strategy={strategy as PoolStrategy}
                          className="size-3.5 shrink-0"
                        />
                        {label}
                      </span>,
                    ],
                  )}
                  onChange={setStrategy}
                />
                <p className="text-14 text-muted-foreground">
                  {priority
                    ? translateUi("Try your preferred connection first, then a backup on retryable failures. A provider quota rejection (429) can fall back automatically.")
                    : translateUi("Send each request to one connection. This mode does not retry on another connection.")}
                </p>
              </div>
              {priority && (
                <fieldset className="space-y-2">
                  <Label asChild><legend className="mb-2">{translateUi("What will this pool handle?")}</legend></Label>
                  <div className="grid gap-2 sm:grid-cols-2">
                    {(
                      [
                        [
                          "same_api",
                          "Same API",
                          "Connections that accept the same paths and request format. Requests pass through unchanged.",
                        ],
                        [
                          "ai_chat",
                          "AI chat",
                          "Chat across supported AI providers. Choose a model for each connection; NyxID translates the requests.",
                        ],
                      ] as const
                    ).map(([value, label, description]) => (
                      <button
                        key={value}
                        type="button"
                        aria-pressed={values.member_contract === value}
                        onClick={() => setContract(value)}
                        className={`rounded-xl border p-3 text-left transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-primary focus-visible:ring-offset-2 focus-visible:ring-offset-surface ${values.member_contract === value ? "border-nyx-500/50 bg-overlay" : "border-border/50 hover:bg-overlay"}`}
                      >
                        <span className="flex items-center gap-2 type-row-title">
                          {values.member_contract === value && (
                            <Check className="size-3 text-nyx-secondary-400" />
                          )}
                          {label}
                        </span>
                        <span className="mt-1 block text-13 text-muted-foreground">
                          {description}
                        </span>
                      </button>
                    ))}
                  </div>
                </fieldset>
              )}
              <PoolConnectionsEditor
                form={form}
                pool={pool}
                orgId={orgId}
                operation={operation}
                setOperation={setOperation}
              />
              <details className="rounded-xl border border-border/50 p-3">
                <summary className="cursor-pointer type-row-title">{translateUi("Advanced settings")}{values.failover ? translateUi(" · Custom retries") : ""}
                </summary>
                <div className="space-y-4 pt-4">
                  <FormField
                    control={form.control}
                    name="description"
                    render={({ field }) => (
                      <FormItem>
                        <FormLabel>{translateUi("Description (optional)")}</FormLabel>
                        <FormControl>
                          <Input {...field} value={field.value ?? ""} />
                        </FormControl>
                        <FormMessage />
                      </FormItem>
                    )}
                  />
                  <Toggle
                    label={translateUi("Pool enabled")}
                    checked={values.is_active ?? true}
                    onChange={(v) => form.setValue("is_active", v)}
                  />
                  {priority && (
                    <>
                      <Toggle
                        label={translateUi("Customize retry settings")}
                        checked={values.failover != null}
                        onChange={(v) =>
                          form.setValue(
                            "failover",
                            v ? structuredClone(defaultFailoverPolicy) : null,
                          )
                        }
                      />
                      {values.failover ? (
                        <PolicyEditor
                          policy={values.failover as FailoverPolicy}
                          onChange={(v) => {
                            // The editor writes one object. Its nested fields are
                            // unregistered, so validate the full schema for their errors.
                            form.setValue("failover", v, { shouldValidate: false });
                            void form.trigger();
                          }}
                        />
                      ) : (
                        <p className="text-14 text-muted-foreground">{translateUi("Up to 3 attempts, 60 seconds per attempt, and 120 seconds overall. Failed connections rest for 5–300 seconds. Replaying a possibly accepted POST is off.")}</p>
                      )}
                    </>
                  )}
                </div>
              </details>
            </DialogBody>
            {rootError && <ErrorBanner message={rootError} />}
            {conflict && (
              <div className="flex items-center gap-3 pt-2">
                <p className="flex-1 text-14 text-muted-foreground">{translateUi("This pool changed elsewhere. Reload the latest settings to replace this draft before saving.")}</p>
                <Button
                  type="button"
                  variant="outline"
                  isLoading={reload.isPending}
                  onClick={() => {
                    void reloadLatest();
                  }}
                >{translateUi("Reload latest")}</Button>
              </div>
            )}
            <DialogFooter className="pt-3 md:pt-3">
              <Button
                type="button"
                variant="outline"
                disabled={pending}
                onClick={onClose}
              >{translateUi("Cancel")}</Button>
              <Button
                type="submit"
                variant="primary"
                isLoading={pending}
                disabled={
                  readOnlyPreview || !isDirty || !isValid || conflict || pending
                }
              >
                {pool ? translateUi("Save") : translateUi("Create pool")}
              </Button>
            </DialogFooter>
          </form>
        </Form>
      </DialogContent>
    </Dialog>
  );
}
