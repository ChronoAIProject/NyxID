import { useState } from "react";
import { toast } from "sonner";
import { ErrorBanner } from "@/components/shared/error-banner";
import { Button } from "@/components/ui/button";
import {
  Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle,
} from "@/components/ui/dialog";
import { useAppForm } from "@/components/ui/form";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { useModelAttempts, useWriteOffModelAttempt } from "@/hooks/use-admin-chain-verification";
import { translateUi, useUiTranslation } from "@/i18n/use-ui-translation";
import { type ModelAttempt, writeOffReasonSchema } from "@/schemas/admin-chain-verification";

function AttemptDetails({ attempt }: { readonly attempt: ModelAttempt }) {
  useUiTranslation();
  const age = attempt.age_seconds;
  return (
    <div className="min-w-0 space-y-1 break-words text-14">
      <p className="break-all font-mono type-code">{attempt.attempt_id}</p>
      <p className="text-muted-foreground">
        {attempt.public_model} · {attempt.reason}
      </p>
      <p>
        {attempt.status === "over_cap" ? translateUi("Above five credits") : translateUi("Awaiting daily budget")}
        {" · "}{translateUi("{{credits}} credits held", { credits: attempt.held_credits ?? translateUi("Unknown") })}
        {" · "}{age === null ? translateUi("Unknown age") : translateUi("{{seconds}} seconds old", { seconds: String(age) })}
      </p>
    </div>
  );
}

function WriteOffDialog({ attempt, onClose }: {
  readonly attempt: ModelAttempt;
  readonly onClose: () => void;
}) {
  useUiTranslation();
  const writeOff = useWriteOffModelAttempt();
  const form = useAppForm<{ reason: string }>({ mode: "onChange", defaultValues: { reason: "" } });
  const submit = form.handleSubmit(({ reason }) => {
    writeOff.mutate({ id: attempt.attempt_id, reason: reason.trim() }, {
      onSuccess: () => {
        toast.success(translateUi("Model reservation released"));
        onClose();
      },
      onError: () => toast.error(translateUi("Write-off failed. Check the latest attempt status.")),
    });
  });

  return (
    <Dialog open onOpenChange={(open) => { if (!open && !writeOff.isPending) onClose(); }}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{translateUi("Write off model attempt?")}</DialogTitle>
          <DialogDescription>
            {translateUi("This permanently releases the reservation. Your reason goes in the audit log.")}
          </DialogDescription>
        </DialogHeader>
        <AttemptDetails attempt={attempt} />
        <form onSubmit={submit} className="space-y-4">
          <div className="space-y-2">
            <Label htmlFor="write-off-reason">{translateUi("Write-off reason")}</Label>
            <Input
              id="write-off-reason"
              required
              disabled={writeOff.isPending}
              aria-describedby="write-off-hint"
              {...form.register("reason", { validate: (value) => writeOffReasonSchema.safeParse(value).success })}
            />
            <p id="write-off-hint" className="text-13 text-muted-foreground">
              {translateUi("Use up to 256 characters. Omit sensitive details.")}
            </p>
          </div>
          <DialogFooter>
            <Button type="button" variant="outline" disabled={writeOff.isPending} onClick={onClose}>
              {translateUi("Cancel")}
            </Button>
            <Button type="submit" variant="destructive" isLoading={writeOff.isPending} disabled={!form.formState.isValid}>
              {translateUi("Write off")}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}

export function ModelAttemptActions() {
  useUiTranslation();
  const attempts = useModelAttempts();
  const [selected, setSelected] = useState<ModelAttempt | null>(null);
  const held = attempts.data?.pages.flatMap((page) => page.items).filter((item) => item.status !== "waiting");
  return (
    <div className="divide-y divide-border">
      {held?.map((attempt) => (
        <div key={attempt.attempt_id} className="flex flex-wrap items-center justify-between gap-2 py-2">
          <AttemptDetails attempt={attempt} />
          <Button size="sm" variant="outline" onClick={() => setSelected(attempt)}
            disabled={attempt.held_credits === null || attempt.attempt_id === "unknown"}>
            {translateUi("Write off")}
          </Button>
        </div>
      ))}
      {attempts.isError ? (
        <ErrorBanner message={translateUi("Failed to load model attempts")} onRetry={() => void attempts.refetch()} />
      ) : null}
      {attempts.hasNextPage ? (
        <Button variant="ghost" size="sm" isLoading={attempts.isFetchingNextPage} onClick={() => void attempts.fetchNextPage()}>
          {translateUi("Load more attempts")}
        </Button>
      ) : null}
      {selected ? <WriteOffDialog attempt={selected} onClose={() => setSelected(null)} /> : null}
    </div>
  );
}
