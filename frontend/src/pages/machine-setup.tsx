import { useState } from "react";
import { Link, useNavigate, useSearch } from "@tanstack/react-router";
import { translateUi, useUiTranslation } from "@/i18n/use-ui-translation";
import { Label } from "@/components/ui/label";
import { WorkspacePageHeader as PageHeader } from "@/components/assistant/workspace-page-header";
import { Button } from "@/components/ui/button";
import {
  GroupedInput as Input,
  GroupedList,
  GroupedRow,
  GroupedSaveBar,
} from "@/components/ui/grouped-list";
import { GroupedPage, GroupedDecisionDraft } from "@/components/ui/grouped-dialog";
import { useGroupedDraftGuard } from "@/lib/grouped-drafts";
import { Switch } from "@/components/ui/switch";
import { useMachineSetup, useMachinePairPreview, useMachinePairDecision } from "@/hooks/use-machines";
import { MACHINE_SAFETY, type MachineSetup } from "@/schemas/machines";
import { MachineSetupContent, type SetupSearch } from "@/components/machines/machine-setup-content";
import { setupProgressStatus, states } from "@/components/machines/machine-setup-shared";

export function MachineSetupPage() {
  return <GroupedPage><MachineSetupReview /></GroupedPage>;
}

function MachineSetupReview() {
  useUiTranslation();
  const search = useSearch({ strict: false }) as SetupSearch;
  const navigate = useNavigate();
  const drafts = useGroupedDraftGuard();
  const [restartGeneration, setRestartGeneration] = useState(0);

  async function startNewSetup(where: NonNullable<SetupSearch["where"]>) {
    if (drafts && !(await drafts.confirmDiscard())) return;
    await navigate({
      to: "/assistant/machines/new",
      search: { where },
      replace: true,
    });
    // A locally created setup can already be on this URL.
    setRestartGeneration((generation) => generation + 1);
  }

  return (
    <MachineSetupContent
      key={`${search.setup ?? "new"}:${restartGeneration}`}
      search={search}
      focusName={restartGeneration > 0 && !search.setup}
      onStartNew={startNewSetup}
    />
  );
}

export function MachinePairPage() {
  useUiTranslation();
  return <GroupedPage><MachinePairContent /></GroupedPage>;
}

function MachinePairContent() {
  useUiTranslation();
  const navigate = useNavigate();
  const search = useSearch({ strict: false }) as { code?: string };
  const [code, setCode] = useState(search.code ?? "");
  const [details, setDetails] = useState<MachineSetup>();
  const [confirmed, setConfirmed] = useState(false);
  const [automatic, setAutomatic] = useState(true);
  const preview = useMachinePairPreview();
  const decision = useMachinePairDecision();
  const status = useMachineSetup(decision.data?.id);
  const pairing = status.data ?? decision.data;
  const pairingStatus = pairing && setupProgressStatus(pairing);
  const machineConnected = pairingStatus === "connected" || pairingStatus === "selection_required";
  async function review(event: React.FormEvent) {
    event.preventDefault();
    decision.reset();
    setDetails(undefined);
    setConfirmed(false);
    const next = await preview.mutateAsync(code);
    setAutomatic(next.choices.automatic_updates ?? true);
    setDetails(next);
  }
  async function decide(approve: boolean) {
    await decision.mutateAsync({ code, approve, automatic_updates: automatic });
  }
  return (
    <div className="max-w-xl space-y-6">
      <GroupedDecisionDraft
        dirty={confirmed && !decision.data}
        pending={decision.isPending}
        discard={() => setConfirmed(false)}
      />
      <PageHeader
        title={translateUi("Pair this machine")}
        description={translateUi("Approve only a setup you started.")}
      />
      <form
        onSubmit={(event) => {
          void review(event).catch(() => undefined);
        }}
        className="space-y-6"
      >
        <GroupedList title={translateUi("Pairing code")}>
          <GroupedRow>
            <Input
              aria-label={translateUi("Pairing code")}
              value={code}
              maxLength={16}
              disabled={Boolean(decision.data) || preview.isPending || decision.isPending}
              onChange={(event) => {
                setCode(event.target.value);
                setDetails(undefined);
              }}
            />
            <Button
              variant="ghost"
              type="submit"
              isLoading={preview.isPending}
              disabled={!code || Boolean(decision.data) || preview.isPending || decision.isPending}
            >{translateUi("Review")}</Button>
          </GroupedRow>
        </GroupedList>
      </form>
      {details ? (
        <div className="space-y-6">
          <GroupedList title={translateUi("Machine")} footer={translateUi(MACHINE_SAFETY)}>
            <GroupedRow title={translateUi("Hostname")} accessory={details.hostname} />
            <GroupedRow title={translateUi("Operating system")} accessory={details.os} />
            <GroupedRow title={translateUi("IP address")} accessory={details.ip} />
            <GroupedRow
              title={translateUi("Requested access")}
              accessory={details.choices.capabilities.join(", ")}
            />
          </GroupedList>
          <GroupedList
            title={translateUi("Pairing")}
            footer={translateUi("Automatic updates wait for jobs, turns and live desktop sessions to end, and notify you.")}
          >
            <GroupedRow asChild>
              <Label>
                <Switch
                  className="order-last shrink-0"
                  checked={automatic}
                  disabled={Boolean(decision.data) || decision.isPending}
                  onCheckedChange={(value) => setAutomatic(value === true)}
                />
                <span className="flex-1">{translateUi("Update automatically when idle (recommended)")}</span>
              </Label>
            </GroupedRow>
            {!decision.data ? (
              <>
                <GroupedRow asChild>
                  <Label>
                    <Switch
                      className="order-last shrink-0"
                      checked={confirmed}
                      disabled={decision.isPending}
                      onCheckedChange={(value) => setConfirmed(value === true)}
                    />
                    <span className="flex-1">{translateUi("I started this setup and recognize this machine.")}</span>
                  </Label>
                </GroupedRow>
              </>
            ) : machineConnected ? (
              <>
                <GroupedRow>
                  <div role="status">
                    <p className="font-medium">{translateUi("Machine connected")}</p>
                    <p className="text-text-secondary">
                      {pairingStatus === "selection_required"
                        ? translateUi("Choose a workspace mode to finish setting up agent access.")
                        : translateUi("Review which agents can use this machine and approve any permissions they still need.")}
                    </p>
                  </div>
                </GroupedRow>
                <GroupedRow asChild interactive>
                  <Link
                    to="/assistant/machines"
                    search={pairing?.id ? { machine: pairing.id, section: "access" } : {}}
                  >
                    {translateUi("Review machine access")}
                  </Link>
                </GroupedRow>
              </>
            ) : (
              <GroupedRow>
                <p role="status">
                  {translateUi(states[pairingStatus ?? ""] ?? "Waiting for the machine…")}
                </p>
              </GroupedRow>
            )}
            {pairingStatus === "unavailable" && (
              <GroupedRow asChild interactive>
                <Link to="/assistant/machines">{translateUi("Machines")}</Link>
              </GroupedRow>
            )}
          </GroupedList>
        </div>
      ) : null}
      {details && !decision.data ? (
        <GroupedSaveBar
          aria-label={translateUi("Pairing actions")}
          className="static z-auto bg-transparent px-0 pt-4 pb-0"
        >
          <Button variant="ghost" disabled={decision.isPending} onClick={() => void navigate({ to: "/assistant/machines" })}>{translateUi("Cancel")}</Button>
          <Button
            variant="destructive"
            disabled={decision.isPending}
            onClick={() => void decide(false).catch(() => undefined)}
          >{translateUi("Decline")}</Button>
          <Button
            variant="primary"
            disabled={!confirmed || decision.isPending}
            isLoading={decision.isPending}
            onClick={() => void decide(true).catch(() => undefined)}
          >{translateUi("Approve pairing")}</Button>
        </GroupedSaveBar>
      ) : null}
      {preview.error || decision.error ? (
        <GroupedList
          footer={
            <p role="alert" className="text-destructive">
              {(preview.error ?? decision.error)?.message}
            </p>
          }
        />
      ) : null}
    </div>
  );
}
