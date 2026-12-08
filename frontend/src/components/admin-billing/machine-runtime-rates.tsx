import { translateUi, useUiTranslation } from "@/i18n/use-ui-translation";
import { zodResolver } from "@hookform/resolvers/zod";
import {
  useMachineRuntimeRates,
  useStageMachineRuntimeRate,
  useMachineRuntimeRateAction,
} from "@/hooks/use-machine-runtime-rates";
import {
  stageMachineRuntimeRateSchema,
  type StageMachineRuntimeRate,
} from "@/schemas/machine-runtime-rates";
import { REMOTE_MACHINE_PROFILE } from "@/schemas/machines";
import { Card, CardContent, CardHeader, CardTitle } from "@/components/ui/card";
import { Button } from "@/components/ui/button";
import { Badge } from "@/components/ui/badge";
import { Input } from "@/components/ui/input";
import {
  Form,
  FormControl,
  FormField,
  FormItem,
  FormLabel,
  FormMessage,
  useAppForm,
} from "@/components/ui/form";
import { ErrorBanner } from "@/components/shared/error-banner";
import { useChangeReview } from "@/components/shared/change-review-dialog";

export function MachineRuntimeRates({
  canWrite,
}: {
  readonly canWrite: boolean;
}) {
  useUiTranslation();
  const rates = useMachineRuntimeRates();
  const action = useMachineRuntimeRateAction();
  const retire = useChangeReview<{ id: string; action: "retire" }>(
    async (input) => {
      await action.mutateAsync(input);
    },
    false,
    "machine-runtime-rates",
  );
  return (
    <Card>
      <CardHeader>
        <CardTitle>{translateUi("Remote Machine runtime rates")}</CardTitle>
        <p className="type-secondary text-muted-foreground">
          {translateUi(
            "The current fixed profile uses 2 vCPU, 2 GiB RAM and 20 GiB workspace. Only the approved price of 0.000040 credits per running second can be staged. Synchronize it before paid starts. Existing continuous runs retain their accepted rate.",
          )}
        </p>
      </CardHeader>
      <CardContent className="space-y-4">
        {retire.dialog}
        {rates.isLoading && (
          <p className="type-body">{translateUi("Loading runtime rates…")}</p>
        )}
        {rates.error && (
          <ErrorBanner
            message={rates.error.message}
            onRetry={() => void rates.refetch()}
          />
        )}
        {rates.data && (
          <>
            <p className="type-secondary text-muted-foreground">
              {translateUi(
                "Runtime uses cumulative whole running seconds. There is no per-instance spending cap. Paused storage is free; gateway service charges are separate.",
              )}
            </p>
            {canWrite && <StageRate />}
            {rates.data.rates.length === 0 && (
              <p className="type-body">
                {translateUi("No runtime rate versions are configured.")}
              </p>
            )}
            {rates.data.rates.map((rate) => (
              <section
                key={rate.rate_version}
                className="space-y-2 rounded-lg border border-border/50 p-3"
              >
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <span className="type-body tabular-nums">
                    {translateUi("{{amount}} credits / {{unit}}", {
                      amount: rate.credits_per_second,
                      unit: translateUi("machine running second"),
                    })}
                  </span>
                  <Badge
                    variant={
                      rate.retired
                        ? "secondary"
                        : rate.sync_status === "synced"
                          ? "success"
                          : "warning"
                    }
                  >
                    {rate.retired
                      ? translateUi("Retired rate")
                      : rate.sync_status === "synced"
                        ? translateUi("Synced")
                        : rate.sync_status === "failed"
                          ? translateUi("Failed")
                          : translateUi("Pending")}
                  </Badge>
                </div>
                <p className="type-code break-all">{rate.rate_version}</p>
                <p className="type-secondary text-muted-foreground">
                  {translateUi("{{cpu}} vCPU · {{memory}} MiB · {{disk}} GiB", {
                    cpu: rate.profile.cpu_millis / 1000,
                    memory: rate.profile.memory_mib,
                    disk: rate.profile.workspace_gib,
                  })}
                </p>
                {canWrite && !rate.retired && (
                  <div className="flex gap-2">
                    <Button
                      variant="outline"
                      disabled={action.isPending}
                      onClick={() =>
                        action.mutate({
                          id: rate.rate_version,
                          action: "resync",
                        })
                      }
                    >
                      {translateUi("Resync")}
                    </Button>
                    <Button
                      variant="destructive"
                      disabled={action.isPending}
                      onClick={() =>
                        retire.review(
                          { id: rate.rate_version, action: "retire" },
                          [
                            {
                              field: "Retire runtime rate",
                              before: rate.rate_version,
                              after: "Historical contracts retained",
                            },
                          ],
                        )
                      }
                    >
                      {translateUi("Retire runtime rate")}
                    </Button>
                  </div>
                )}
              </section>
            ))}
          </>
        )}
        {action.error && <ErrorBanner message={action.error.message} />}
        {action.data && "synced" in action.data && (
          <p role="status" className="type-secondary">
            {action.data.synced
              ? translateUi("Runtime rate synchronized.")
              : translateUi(
                  "Runtime rate is not synchronized. Check billing provider readiness and retry.",
                )}
          </p>
        )}
      </CardContent>
    </Card>
  );
}

function StageRate() {
  const stage = useStageMachineRuntimeRate();
  const form = useAppForm<StageMachineRuntimeRate>({
    resolver: zodResolver(stageMachineRuntimeRateSchema),
    defaultValues: {
      profile_version: REMOTE_MACHINE_PROFILE,
      credits_per_second: "0.000040",
    },
  });
  return (
    <Form {...form}>
      <form
        className="space-y-3"
        onSubmit={(event) =>
          void form.handleSubmit((body) => stage.mutate(body))(event)
        }
      >
        <FormField
          control={form.control}
          name="credits_per_second"
          render={({ field }) => (
            <FormItem>
              <FormLabel>
                {translateUi("Approved credits per running second")}
              </FormLabel>
              <FormControl>
                <Input {...field} readOnly />
              </FormControl>
              <FormMessage />
            </FormItem>
          )}
        />
        {stage.error && <ErrorBanner message={stage.error.message} />}
        {stage.isSuccess && (
          <p role="status" className="type-secondary">
            {translateUi(
              "Runtime rate staged. Synchronize the new version before paid starts.",
            )}
          </p>
        )}
        <Button type="submit" disabled={stage.isPending}>
          {translateUi("Stage approved runtime rate")}
        </Button>
      </form>
    </Form>
  );
}
