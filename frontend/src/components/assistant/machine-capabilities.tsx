import { getFormattingLocale } from "@/lib/formatting-locale";
import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { Label, FieldHelp } from "@/components/ui/label";
import { describeChanges, changeList, recordChanges } from "@/lib/grouped-form-changes";
import { useDrawerSearchEntries, useDrawerSearchTarget } from "@/lib/drawer-search";
import {
  GroupedList,
  GroupedRow,
  GroupedDisclosure,
} from "@/components/ui/grouped-list";
import { SHARED_LEGACY_WARNING } from "@/schemas/machines";
import { MachineSeparationSupport } from "@/components/shared/machine-isolation";
import { Link } from "@tanstack/react-router";
import { MachineContextReview } from "@/components/machines/machine-context-review";
import type { AssistantAgent } from "@/schemas/assistant-nyxagent";
import type { UseFormReturn } from "react-hook-form";
import { MachineGrantPicker } from "./machine-grant-picker";
import { useSavedLogins } from "@/hooks/use-saved-logins";
import type { MachineContextRequestResponse } from "@/schemas/machine-access";
import type { MachineContextSelection } from "@/schemas/machine-access";
import { useCallback, useEffect, useState } from "react";
import { z } from "zod";
import { zodResolver } from "@hookform/resolvers/zod";
import { useAppForm } from "@/components/ui/form";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Switch } from "@/components/ui/switch";
import { GroupedFormActions } from "@/components/ui/grouped-form";
import { GroupedDetail } from "@/components/ui/grouped-detail";
import { useFeature } from "@/hooks/use-feature-flag";
import { FEATURE_FLAG } from "@/lib/feature-flags";
import {
  useMachineAccess,
  useRequestMachineContext,
  useSetMachineAccess,
} from "@/hooks/use-machine-access";
import { machineSelectionSchema, type MachineAccess, type MachineSelection } from "@/schemas/machine-access";
const labels = { shell: "Shell commands", files: "File tools", browser: "Secure browser", computer: "Full computer control", developer_browser: "Developer browser" } as const;
const descriptions: Record<keyof typeof labels, string> = {
  shell: "Run commands as the machine’s OS user",
  files: "Read and write files",
  browser: "Saved logins stay here; browser-only access avoids desktop authority",
  computer: "Operate applications through their UI",
  developer_browser: "Run JavaScript in a separate browser",
};

// The server revision belongs to the whole agent, so unrelated assignments can
// advance it without changing this editor's saved permissions or authority.
function permissionSignature(machine: MachineAccess) {
  const keys = Object.keys(labels) as Array<keyof typeof labels>;
  return JSON.stringify([
    machine.node_id, machine.mode, Boolean(machine.selection_required),
    machine.can_edit, machine.protocol_v2, machine.legacy,
    keys.map(key => machine.capabilities[key]), keys.map(key => machine.ceiling[key]),
    machine.saved_login_ids,
  ]);
}
const machineDraftSchema = machineSelectionSchema.safeExtend({ permission_signature: z.string() });
type MachineDraft = z.infer<typeof machineDraftSchema>;
function machineDraft(machine: MachineAccess): MachineDraft {
  return { expected_revision: machine.revision, capabilities: machine.capabilities,
    saved_login_ids: machine.saved_login_ids, permission_signature: permissionSignature(machine) };
}

export function MachineCapabilities({
  agentId,
  disabled = false,
  agent,
  initialMachineId,
}: {
  readonly agent?: AssistantAgent;
  readonly initialMachineId?: string;
  readonly agentId: string;
  readonly disabled?: boolean;
}) {
  useUiTranslation();
  const enabled = useFeature(FEATURE_FLAG.MACHINE_CAPABILITIES);
  const contextsEnabled = useFeature(FEATURE_FLAG.MACHINE_CONTEXTS);
  const query = useMachineAccess(agentId, !disabled);
  const visible = Boolean(query.data?.length || (!disabled && (enabled || contextsEnabled || query.error || initialMachineId)));
  const target = useDrawerSearchTarget(visible ? { id: "agent-machine-access", title: translateUi("Machine access"), breadcrumb: "Access", keywords: ["workspace browser separation capabilities permissions", translateUi("Workspace and browser"), ...Object.values(labels).map(label => translateUi(label))].join(" ") } : undefined);
  if (!visible) return null;
  return (
    <section ref={target} tabIndex={-1} aria-label={translateUi("Machine capabilities")} className="space-y-6">
      <GroupedList
        title={translateUi("Machine access")}
        footer={
          <>
            <p>{translateUi("Choose what this agent can do on each machine. With capability editing enabled, newly selected machines start with all permissions off. Existing legacy access stays until edited. Saving changes cancels this agent’s current work on that machine.")}</p>
            {!enabled ? (
              <p role="status">{translateUi("Capability editing is not enabled yet. Existing restrictions still apply.")}</p>
            ) : null}
            {query.error ? (
              <p role="alert" className="text-destructive">{translateUi("Could not refresh machine capabilities. Displayed status may be out of date.")}</p>
            ) : null}
            {query.data?.some(
              (machine) =>
                machine.revocation_pending || machine.delivery_pending,
            ) ? (
              <p>{translateUi("Status refreshes for up to one minute while this page is active. Use Refresh machine status for a later check.")}</p>
            ) : null}
          </>
        }
      >
        {initialMachineId && query.data && !query.data.some(machine => machine.node_id === initialMachineId) ? <GroupedRow role="status" title={translateUi("This machine is no longer available for access review. Refresh machine status or choose another machine.")} /> : null}
        {query.data?.map((machine) => (
          <MachineCapabilityPage
            key={machine.node_id}
            machine={machine}
            agentId={agentId}
            agent={agent}
            initiallyOpen={initialMachineId === machine.node_id}
            disabled={disabled}
            capabilityEditing={enabled}
            contextEnabled={contextsEnabled}
            unavailable={Boolean(query.error)}
            refreshing={query.isFetching}
            onRefresh={() => void query.refetch()}
          />
        ))}
        {!query.data?.length && !query.error ? (
          <GroupedRow
            title={
              query.isPending
                ? translateUi("Loading machine access…")
                : translateUi("No machines available for access review")
            }
          />
        ) : null}
        <GroupedRow asChild interactive>
          <button
            type="button"
            disabled={query.isFetching || disabled}
            onClick={() => void query.refetch()}
          >{translateUi("Refresh machine status")}</button>
        </GroupedRow>
      </GroupedList>
    </section>
  );
}

function MachineCapabilityPage(
  props: React.ComponentProps<typeof MachineCapabilityForm> & { readonly initiallyOpen?: boolean },
) {
  useUiTranslation();
  const [open, setOpen] = useState(Boolean(props.initiallyOpen));
  const [linkedOpen, setLinkedOpen] = useState(props.initiallyOpen);
  if (linkedOpen !== props.initiallyOpen) {
    setLinkedOpen(props.initiallyOpen);
    if (props.initiallyOpen) setOpen(true);
  }
  const machine = props.machine;
  const needsSelection = machine.selection_required === true || machine.mode === "selection_required";
  const searchId = `machine-detail-${machine.node_id}`;
  const assigned = !props.agent || props.agent.kind === "nyxbot" || props.agent.machines?.includes(machine.node_id);
  const capabilitySummary = Object.entries(machine.capabilities).filter(([, on]) => on).map(([key]) => translateUi(labels[key as keyof typeof labels])).join(" · ") || translateUi("All off");
  useDrawerSearchEntries([{ id: searchId, title: machine.name, breadcrumb: translateUi("Access") + " › " + translateUi("Machine access"),
    keywords: [translateUi(needsSelection ? "Approval needed" : machine.mode === "separated" ? "Separate workspace and browser" : "Shared legacy access"), ...Object.values(labels).map(label => translateUi(label))].join(" "),
    pages: [searchId], reveal: () => setOpen(true),
  }]);
  return (
    <>
      <GroupedDisclosure data-drawer-page-trigger={searchId} onClick={() => setOpen(true)}>
        <span className="block">{machine.name}</span>
        <span className="block type-secondary text-text-tertiary">
          {needsSelection
            ? translateUi("Approval needed")
            : machine.mode === "separated"
              ? translateUi("Separate workspace and browser")
              : translateUi("Shared legacy access")}
          {" · "}{translateUi(assigned ? "Assigned" : "Not assigned")}{" · "}{capabilitySummary}
          {machine.revocation_pending || machine.delivery_pending || machine.quarantine_pending ? <span className="block text-warning">{translateUi("Permission update pending")}</span> : null}
        </span>
      </GroupedDisclosure>
      <GroupedDetail
        searchPage={searchId}
        open={open}
        title={machine.name}
        info={translateUi("Review this agent’s workspace separation and allowed tools on this machine. Machine support and permissions still apply.")}
        onReveal={() => setOpen(true)}
        backLabel={translateUi("Back to Access")}
        onBack={() => setOpen(false)}
      >
        <MachineCapabilityForm {...props} />
      </GroupedDetail>
    </>
  );
}

function humanReason(value: string | null | undefined, fallback: string) {
  if (!value) return translateUi(fallback);
  const text = value.replace(/^[a-z][a-z0-9_]+:\s*/, "");
  return translateUi(/^[a-z0-9_]+$/.test(text) ? fallback : text);
}

export function MachineCapabilityForm({
  machine,
  agentId,
  disabled = false,
  capabilityEditing = true,
  contextEnabled = false,
  onSaveError,
  onSaveSuccess,
  unavailable = false,
  onRefresh,
  refreshing = false,
  agent,
}: {
  readonly agent?: AssistantAgent;
  readonly refreshing?: boolean;
  readonly machine: MachineAccess;
  readonly agentId: string;
  readonly disabled?: boolean;
  readonly capabilityEditing?: boolean;
  readonly contextEnabled?: boolean;
  readonly unavailable?: boolean;
  readonly onRefresh?: () => void;
  readonly onSaveError?: () => void;
  readonly onSaveSuccess?: () => void;
}) {
  useUiTranslation();
  const mutation = useSetMachineAccess(agentId);
  const contextMutation = useRequestMachineContext(agentId);
  const [error, setError] = useState<string>();
  const [loginLabels, setLoginLabels] = useState<Record<string, string>>({});
  const updateLoginLabels = useCallback((labels: Record<string, string>) => {
    setLoginLabels(previous => Object.keys(previous).length === Object.keys(labels).length && Object.entries(labels).every(([id, name]) => previous[id] === name) ? previous : labels);
  }, []);
  const [contextResult, setContextResult] = useState<{ revision: number; response: MachineContextRequestResponse }>();
  const contextRequest = !disabled && machine.can_edit && contextResult?.revision === machine.revision
    ? contextResult.response
    : undefined;
  const [showLegacy, setShowLegacy] = useState(false);
  const [legacyAcceptedRevision, setLegacyAcceptedRevision] = useState<number>();
  const legacyAccepted = legacyAcceptedRevision === machine.revision;
  const needsSelection = machine.selection_required === true || machine.mode === "selection_required";
  const separationAvailable = machine.separated?.available === true && !machine.separated.reason;
  const selectionDiagnostic = needsSelection && !machine.separated && machine.selection_reason
    ? humanReason(machine.selection_reason, "")
    : "";
  const form = useAppForm<MachineDraft>({ resolver: zodResolver(machineDraftSchema), defaultValues: machineDraft(machine) });
  const caps = form.watch("capabilities");
  const selectedLogins = form.watch("saved_login_ids");
  const revokedLogins = agent?.kind === "specialist" ? (selectedLogins ?? []).filter(id => !agent.logins?.includes(id)) : [];
  const baselineRevision = form.watch("expected_revision");
  const dirty = form.formState.isDirty;
  const newerRevision = baselineRevision < machine.revision;
  const unchangedPermissions = form.formState.defaultValues?.permission_signature === permissionSignature(machine);
  const pending = mutation.isPending || contextMutation.isPending;
  const stale = newerRevision && !unchangedPermissions && !pending;
  const resetToCurrent = () => {
    form.reset(machineDraft(machine));
    setError(undefined);
    setLegacyAcceptedRevision(undefined);
    setContextResult(undefined);
  };
  useEffect(() => {
    if (newerRevision && !pending && (!dirty || unchangedPermissions)) {
      form.reset(machineDraft(machine), { keepDirtyValues: dirty });
    }
  }, [newerRevision, unchangedPermissions, dirty, pending, machine, form]);
  const requestContext = async (mode: MachineContextSelection["mode"] = "separated") => {
    if (disabled || unavailable || dirty || stale || pending || !machine.can_edit) return;
    setError(undefined);
    try {
      const result = await contextMutation.mutateAsync({
        node: machine.node_id,
        selection: {
          mode,
          expected_revision: machine.revision,
          capabilities: machine.capabilities,
          saved_login_ids: machine.saved_login_ids ?? [],
        },
      });
      setContextResult({ revision: machine.revision, response: result });
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : "Could not request this machine selection. Reload if access changed; automatic and required need current confirmed support.");
    }
  };
  const save = form.handleSubmit(async (draft) => {
    if (disabled || stale || unavailable || !capabilityEditing || needsSelection || !machine.can_edit || !machine.protocol_v2 || pending || revokedLogins.length) return;
    setError(undefined);
    try {
      const selection: MachineSelection = {
        expected_revision: unchangedPermissions ? Math.max(machine.revision, draft.expected_revision) : draft.expected_revision,
        capabilities: draft.capabilities, saved_login_ids: draft.saved_login_ids,
      };
      const updated = await mutation.mutateAsync({ node: machine.node_id, selection });
      const accepted = updated.find(row => row.node_id === machine.node_id);
      if (!accepted) throw new Error("Machine access could not be confirmed. Refresh machine status before editing again.");
      form.reset(machineDraft(accepted));
      onSaveSuccess?.();
    } catch (cause) { setError(cause instanceof Error ? cause.message : "Could not save capabilities. Reload if access changed."); onSaveError?.(); }
  });
  const blocked =
    disabled ||
    stale ||
    unavailable ||
    !capabilityEditing ||
    needsSelection ||
    !machine.can_edit ||
    !machine.protocol_v2;
  const legacyControls = machine.can_edit && machine.mode !== "shared_legacy" ? (
    <>
      <GroupedRow>
        <div className="space-y-2">
          <p>{translateUi("If shell commands are allowed, they run as the machine’s command user and may read node tokens, signing secrets, and stored credentials, even outside the workspace.")}</p>
          <details className="text-warning">
            <summary className="cursor-pointer">{translateUi("Shared access risks")}</summary>
            <p className="mt-2">{translateUi(SHARED_LEGACY_WARNING)}</p>
          </details>
        </div>
      </GroupedRow>
      <GroupedRow asChild interactive>
        <Label>
          <span className="min-w-0 flex-1">{translateUi("I choose shared access and understand the risk of running commands.")}</span>
          <Switch
            disabled={disabled || unavailable || dirty || stale || pending}
            checked={legacyAccepted}
            onCheckedChange={value => setLegacyAcceptedRevision(value === true ? machine.revision : undefined)}
          />
        </Label>
      </GroupedRow>
      <GroupedRow asChild interactive>
        <button
          type="button"
          disabled={disabled || unavailable || dirty || stale || !legacyAccepted || pending}
          onClick={() => void requestContext("shared_legacy")}
        >
          {translateUi("Request approval for shared access")}
        </button>
      </GroupedRow>
    </>
  ) : null;
  return (
    <div className="space-y-6">
      {unavailable && onRefresh ? (
        <GroupedList footer={
          <div className="space-y-2">
            <p role="alert">{translateUi("Machine status could not be refreshed. Your edits are kept. Refresh before saving.")}</p>
            <Button type="button" variant="outline" disabled={refreshing} onClick={onRefresh}>{translateUi("Refresh machine status")}</Button>
          </div>
        } />
      ) : null}
      {stale && dirty && !pending ? (
        <GroupedList footer={
          <div className="space-y-2">
            <p role="alert">{translateUi("Machine access changed while you were editing. Your edits are kept. Reload the latest settings before saving.")}</p>
            <Button type="button" variant="outline" disabled={pending || unavailable} onClick={resetToCurrent}>{translateUi("Discard edits and reload")}</Button>
          </div>
        } />
      ) : null}
      <GroupedList
        title={translateUi("Workspace and browser")}
        footer={
          <>
            {!needsSelection ? (
              <>
                <p>
                  {machine.mode === "separated"
                    ? translateUi("This agent has its own workspace and browser profiles. Use a separate machine container or VM per agent for stronger separation; containers still share their host kernel.")
                    : translateUi("Workspace and browser sessions are shared with other agents in shared legacy mode on this machine.")}
                </p>
                <p role="status">
                  {humanReason(
                    machine.execution_note,
                    machine.mode === "separated"
                      ? separationAvailable
                        ? "Granted commands and file tools use this agent’s separated workspace. No shared fallback."
                        : "This assignment requires separated mode, but separation is unavailable. Execution is refused. Restore support or ask the owner to change mode through an owner action card; no automatic shared fallback."
                      : "Granted commands and file tools run in shared mode, as configured, even when separation is unavailable. Shell uses the command user’s full OS permissions.",
                  )}
                </p>
              </>
            ) : null}
            {dirty ? <p>{translateUi("Save or discard capability edits before requesting a workspace change. Owner approval requests use the saved permissions and apply separately from Save changes.")}</p> : null}
            {machine.saved_login_ids === null && machine.can_edit ? <p>{translateUi("Workspace approval requests start with no saved logins on this machine. Review Saved logins on this machine after approval.")}</p> : null}
            {agent?.kind === "specialist" && !agent.machines?.includes(machine.node_id) ? <><p>{translateUi("Saving capabilities also assigns this machine to the specialist.")}</p><p>{translateUi("Approving a workspace request also assigns this machine to the specialist.")}</p>{!machine.protocol_v2 || (needsSelection && !capabilityEditing) ? <p>{translateUi("Approving this request grants the capabilities currently available on this machine.")}</p> : null}</> : null}
            {selectionDiagnostic ? (
              <details>
                <summary className="cursor-pointer">{translateUi("Diagnostic information")}</summary>
                <p>{selectionDiagnostic}</p>
              </details>
            ) : null}
            <MachineSeparationSupport
              support={machine.separated}
              setupNote={machine.separated_setup_note}
              humanOnly
            />
            {machine.quarantine_pending ? (
              <p role="status" className="text-warning">{translateUi("Browser cleanup is pending. Reconnect the machine and refresh status. New browser work stays blocked until cleanup finishes.")}</p>
            ) : null}
            {machine.revocation_initialization_pending ? (
              <p role="status">{translateUi("Checking when earlier commands will stop. Refresh status in a few seconds.")}</p>
            ) : (machine.execution_revocation_pending ??
              machine.revocation_pending) ? (
              <p role="status">{translateUi("Earlier commands are stopping.")}{machine.revocation_expires_at
                  ? translateUi(" They should stop by {{value1}}.", { value1: new Date(machine.revocation_expires_at).toLocaleString(getFormattingLocale()) })
                  : translateUi(" Reconnect and refresh status to confirm they have stopped.")}{" "}{translateUi("Refresh status before starting new work.")}</p>
            ) : machine.delivery_pending ? (
              <p role="status">{translateUi("Earlier commands have stopped. Updated permissions still need machine acknowledgement. Reconnect the machine and refresh status.")}</p>
            ) : null}
            {machine.revocation_diagnostic ? (
              <p role="status" className="text-warning">
                {machine.revocation_diagnostic ===
                "authority_timing_upgrade_required"
                  ? translateUi("Update and reconnect this machine to confirm permission changes.")
                  : translateUi("Recovery status needs administrator attention. Earlier commands are still marked as stopping; check machine diagnostics before continuing.")}
              </p>
            ) : null}
            {!machine.can_edit ? (
              <p role="status">{translateUi("Only the machine owner or an organization admin can edit this access.")}</p>
            ) : null}
            {!machine.protocol_v2 ? (
              <p role="status">{translateUi("Update this machine before changing capabilities. Its existing access continues.")}</p>
            ) : null}
          </>
        }
      >
        {needsSelection && !contextRequest ? (
          <GroupedRow>
            <p role="status">{translateUi(
              machine.can_edit
                ? "This agent needs your approval to use this machine. Choose an access option below."
                : "The owner needs to approve this agent’s access before it can use this machine.",
            )}</p>
          </GroupedRow>
        ) : null}
        <GroupedRow
          data-drawer-search-target={`machine-detail-${machine.node_id}`}
          title={translateUi("Workspace")}
          accessory={
            needsSelection
              ? translateUi("Approval needed")
              : machine.mode === "separated"
                ? translateUi("Separate workspace and browser")
                : translateUi("Shared legacy")
          }
        />
        {contextEnabled &&
        machine.mode !== "separated" &&
        machine.can_edit &&
        separationAvailable ? (
          <GroupedRow asChild interactive>
            <button
              type="button"
              disabled={disabled || unavailable || dirty || stale || pending}
              onClick={() => void requestContext("separated")}
            >{translateUi("Separate workspace and browser for this agent")}</button>
          </GroupedRow>
        ) : null}
        {machine.mode === "separated" && separationAvailable && legacyControls ? <><GroupedRow asChild interactive><button type="button" aria-expanded={showLegacy} onClick={() => setShowLegacy(value => !value)}>{translateUi("Switch to shared legacy access (advanced)")}</button></GroupedRow>{showLegacy ? legacyControls : null}</> : legacyControls}
        {contextRequest ? (
          <GroupedRow>
            <div className="flex flex-wrap items-center gap-3">
              <p role="status">{translateUi("Approval requested. Review the request to continue.")}</p>
              <Button asChild variant="outline" size="sm">
                <Link
                  to="/assistant"
                  search={{ c: contextRequest.conversation_id, card: contextRequest.acknowledgement_id }}
                >
                  {translateUi("Review machine access approval")}
                </Link>
              </Button>
            </div>
          </GroupedRow>
        ) : null}
      </GroupedList>
      {contextRequest ? <MachineContextReview key={contextRequest.acknowledgement_id} receipt={contextRequest} /> : null}
      <form className="space-y-6" aria-label={translateUi("{{value1}} capabilities", { value1: machine.name })} onSubmit={save}>
      <GroupedList
        title={translateUi("Allowed capabilities")}
        footer={<><p>{translateUi("Shell commands can read and write anything their OS user can access, even with file tools off. Saving changes cancels this agent’s current work on this machine.")}</p><p>{translateUi("Turning off Secure browser also turns off Full computer control and Developer browser.")}</p>{needsSelection ? <p>{translateUi("Choose workspace mode above before editing capabilities.")}</p> : null}{error ? <p role="alert" className="text-destructive">{translateUi(error)}</p> : null}</>}
      >
        <fieldset disabled={blocked || pending} className="min-w-0">
          <Label asChild><legend className="sr-only">{translateUi("Allowed capabilities")}</legend></Label>
          {(Object.keys(labels) as Array<keyof typeof labels>).map((key) => (
            <GroupedRow key={key} asChild interactive>
              <Label>
                <span className="min-w-0 flex-1">
                  {translateUi(labels[key])}
                  <FieldHelp className="block text-text-tertiary">
                    {translateUi(descriptions[key])}{!machine.ceiling[key] ? translateUi(" · Off on this machine") : !blocked && (key === "computer" || key === "developer_browser") && !caps.browser ? translateUi(" · Enable Secure browser first") : ""}
                  </FieldHelp>
                </span>
                <Checkbox
                  aria-label={translateUi(labels[key])}
                  checked={caps[key]}
                  disabled={
                    !machine.ceiling[key] ||
                    ((key === "computer" || key === "developer_browser") &&
                      !caps.browser)
                  }
                  onCheckedChange={(value) => {
                    form.setValue(`capabilities.${key}`, value === true);
                    if (key === "browser" && value !== true) { form.setValue("capabilities.computer", false); form.setValue("capabilities.developer_browser", false); }
                  }}
                />
              </Label>
            </GroupedRow>
          ))}
        </fieldset>
      </GroupedList>
      {revokedLogins.length ? <p role="alert" className="type-secondary text-warning">{translateUi("Remove saved logins that are no longer granted to this agent before saving machine changes.")}</p> : null}
      {agent ? <MachineLoginScope agent={agent} form={form} machine={machine} disabled={blocked || pending} onLabels={updateLoginLabels} /> : null}
      <GroupedFormActions
          changes={() => [...recordChanges(form.formState.defaultValues?.capabilities, form.getValues("capabilities"), (key) => translateUi(labels[key as keyof typeof labels] ?? key)), ...describeChanges(form.formState.defaultValues, form.getValues(), [{ key: "saved_login_ids", label: translateUi("Saved logins"), format: value => value === null ? translateUi("Inherited") : changeList(value).map(id => loginLabels[id] ?? id).join(", ") || translateUi("None") }])]}
        label={translateUi("{{value1}} capabilities", { value1: machine.name })}
        dirty={form.formState.isDirty}
        pending={pending}
        disabled={blocked || revokedLogins.length > 0}
        saveLabel={translateUi("Save capabilities")}
        save={save}
        discard={resetToCurrent}
      />
      </form>
    </div>
  );
}

function MachineLoginScope({ agent, form, machine, disabled, onLabels }: {
  readonly agent: AssistantAgent;
  readonly form: UseFormReturn<MachineDraft>;
  readonly machine: MachineAccess;
  readonly disabled: boolean;
  readonly onLabels: (labels: Record<string, string>) => void;
}) {
  useUiTranslation();
  const org = agent.owner_kind === "org";
  const logins = useSavedLogins("all", !org);
  const ids = form.watch("saved_login_ids");
  const browser = form.watch("capabilities.browser");
  useEffect(() => {
    onLabels(Object.fromEntries((logins.data ?? []).map(login => [login.id, login.label])));
  }, [logins.data, onLabels]);
  const footer = <>
    <p>{translateUi("Saved logins fill only in Secure browser, never Developer browser.")}</p>
    {!browser ? <p>{translateUi("Saved logins require Secure browser.")}</p> : null}
    {machine.mode === "separated" ? <p>{translateUi("Changing saved logins on a separated machine resets its browser profile and signs out existing browser sessions.")}</p> : null}
    {agent.kind === "specialist" && !org && ids === null && !agent.logins?.length ? <p>{translateUi("Grant saved logins to this specialist in Access before allowing them on this machine.")}</p> : null}
  </>;
  return <div className="space-y-3">
    <GroupedList title={translateUi("Saved logins on this machine")} footer={org ? translateUi("Organization agents cannot use personal saved logins.") : footer}>
      <GroupedRow title={translateUi("Allowed saved logins")} accessory={org || ids?.length === 0 ? translateUi("None allowed on this machine") : ids === null ? translateUi(agent.kind === "nyxbot" ? "All account saved logins (inherited)" : "All agent saved logins (inherited)") : translateUi("{{count}} allowed on this machine", { count: ids.length })} />
      {org && Boolean(ids?.length) ? <GroupedRow asChild interactive><button type="button" disabled={disabled} onClick={() => form.setValue("saved_login_ids", [])}>{translateUi("Remove personal saved logins from this machine")}</button></GroupedRow> : null}
      {!org && machine.mode !== "separated" && machine.mode !== "selection_required" && !machine.selection_required ? <GroupedRow asChild interactive><Label>
        <span className="min-w-0 flex-1">{translateUi("Limit to specific saved logins")}</span>
        <Switch disabled={disabled} checked={ids !== null} onCheckedChange={value => form.setValue("saved_login_ids", value ? [] : null)} />
      </Label></GroupedRow> : null}
    </GroupedList>
    {!org && ids !== null ? <MachineGrantPicker title={translateUi("Choose saved logins")} idPrefix={`machine-${machine.node_id}-logins`} kind="logins" breadcrumb={`${translateUi("Access")} › ${translateUi("Machine access")} › ${machine.name}`} emptyHint={agent.kind === "specialist" && !agent.logins?.length ? translateUi("Grant saved logins to this specialist in Access before allowing them on this machine.") : undefined} value={ids} allowedIds={agent.kind === "nyxbot" ? undefined : agent.logins ?? []} onChange={value => form.setValue("saved_login_ids", value)} disabled={disabled} /> : null}
  </div>;
}
