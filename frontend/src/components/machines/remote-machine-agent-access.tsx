import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { Label } from "@/components/ui/label";
import { describeChanges } from "@/lib/grouped-form-changes";
import { useState } from "react";
import { z } from "zod";
import { zodResolver } from "@hookform/resolvers/zod";
import {
  useNyxBotAgents,
  useSetNyxBotAgentGrants,
} from "@/hooks/use-nyxbot-agents";
import { useMachineAccess } from "@/hooks/use-machine-access";
import { useFeature } from "@/hooks/use-feature-flag";
import { FEATURE_FLAG } from "@/lib/feature-flags";
import { useAuthStore } from "@/stores/auth-store";
import type { MachineAccess } from "@/schemas/machine-access";
import { MachineCapabilityForm } from "@/components/assistant/machine-capabilities";
import type { AssistantAgent } from "@/schemas/assistant-nyxagent";
import type { NodeInfo } from "@/types/nodes";
import { useAppForm } from "@/components/ui/form";
import {
  GroupedList,
  GroupedRow,
  GroupedSelectTrigger as SelectTrigger,
} from "@/components/ui/grouped-list";
import {
  GroupedFormScope,
  GroupedFormActions,
  GroupedFormBar,
} from "@/components/ui/grouped-form";
import {
  GroupedDraftOwnerContext,
  useGroupedDraftGuard,
} from "@/lib/grouped-drafts";
import { Switch } from "@/components/ui/switch";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectValue,
} from "@/components/ui/select";
import { ErrorBanner } from "@/components/shared/error-banner";

const membershipSchema = z.object({ assigned: z.boolean() });

export function RemoteMachineAgentAccess({
  node,
  machineId,
  initialAgentId,
}: {
  readonly initialAgentId?: string;
  readonly node?: NodeInfo;
  readonly machineId: string;
}) {
  useUiTranslation();
  const agents = useNyxBotAgents();
  const userId = useAuthStore((s) => s.user?.id);
  const [agentId, setAgentId] = useState<string | undefined>(initialAgentId);
  const guard = useGroupedDraftGuard();
  const options =
    agents.data?.agents.filter(
      (agent) =>
        agent.status !== "destroyed" &&
        agent.owner_kind !== "org" &&
        !agent.share_role &&
        agent.can_maintain !== false &&
        (!agent.owner_id || agent.owner_id === userId),
    ) ?? [];
  const selected = options.find((agent) => agent.id === agentId);
  return (
    <GroupedDraftOwnerContext value="machine-access">
      <div className="space-y-6 px-4 py-3">
        {node ? (
          <OwnerConfirmation node={node} />
        ) : (
          <GroupedList
            title={translateUi("Owner confirmation")}
            footer={translateUi("Confirmation settings will be available when the Node record can be loaded.")}
          >
            <GroupedRow title={translateUi("Node record unavailable")} />
          </GroupedList>
        )}
        {agents.error ? (
          <GroupedList footer={<ErrorBanner
            message={translateUi("Agent assignments could not be loaded.")}
            onRetry={() => void agents.refetch()}
          />} />
        ) : agents.isPending ? (
          <GroupedList><GroupedRow role="status" title={translateUi("Loading agents…")} /></GroupedList>
        ) : (
          <>
            <GroupedList
              title={translateUi("Agent access")}
              footer={
                <>{translateUi("NyxBot and specialist access uses the existing Agent assignment policy. It remains bound to an owner turn; guests cannot use this machine. A grant does not bypass a paused runtime or funding requirement.")}{!options.length && (
                    <p>{translateUi("No eligible personal agents are available.")}</p>
                  )}
                </>
              }
            >
              <GroupedRow
                title={translateUi("Agent")}
                accessory={
                  <Select
                    value={selected?.id ?? ""}
                    onValueChange={async (id) => {
                      if (
                        !guard ||
                        (await guard.confirmDiscard("machine-access"))
                      )
                        setAgentId(id);
                    }}
                  >
                    <SelectTrigger aria-label={translateUi("Agent for machine access")}>
                      <SelectValue placeholder={translateUi("Choose an existing agent")} />
                    </SelectTrigger>
                    <SelectContent>
                      {options.map((agent) => (
                        <SelectItem key={agent.id} value={agent.id}>
                          {agent.display_name ?? agent.name}{agent.kind === "nyxbot" || agent.machines?.includes(machineId) ? ` · ${translateUi("Assigned")}` : ""}
                        </SelectItem>
                      ))}
                    </SelectContent>
                  </Select>
                }
              />
            </GroupedList>
            {selected ? (
              <AgentAssignment
                key={`${userId}:${machineId}:${selected.id}`}
                machineId={machineId}
                agent={selected}
              />
            ) : null}
          </>
        )}
      </div>
    </GroupedDraftOwnerContext>
  );
}

function OwnerConfirmation({ node }: { readonly node: NodeInfo }) {
  useUiTranslation();
  return (
    <GroupedList
      title={translateUi("Owner confirmation")}
      aria-label={translateUi("Remote machine owner confirmation")}
      footer={translateUi("Read from the current Node record. This hosted machine detail view does not save confirmation settings; applicable Assistant confirmation rules still apply to each operation.")}
    >
      <GroupedRow
        title={translateUi("Owner confirmation policy")}
        accessory={
          node.machine_confirm === "changes"
            ? translateUi("Confirm changes")
            : node.machine_confirm === "all"
              ? translateUi("Confirm every operation")
              : node.machine_confirm === "none"
                ? translateUi("No machine-specific confirmation")
                : translateUi("Not reported")
        }
      />
    </GroupedList>
  );
}

function AgentAssignment({
  agent,
  machineId,
}: {
  readonly agent: AssistantAgent;
  readonly machineId: string;
}) {
  useUiTranslation();
  const mutation = useSetNyxBotAgentGrants();
  const query = useMachineAccess(agent.id);
  const assigned = agent.machines?.includes(machineId) ?? false;
  const form = useAppForm<z.infer<typeof membershipSchema>>({
    resolver: zodResolver(membershipSchema),
    defaultValues: { assigned },
    values: { assigned },
  });
  const [error, setError] = useState<string>();
  const [savedAssignment, setSavedAssignment] = useState<boolean>();
  const membershipSaved =
    savedAssignment !== undefined && savedAssignment === assigned;
  const [capabilitySaveFailed, setCapabilitySaveFailed] = useState(false);
  const assignment = query.data?.find((row) => row.node_id === machineId);
  const save = form.handleSubmit(async (data) => {
    setError(undefined);
    setCapabilitySaveFailed(false);
    try {
      const grants = {
        id: agent.id,
        services: agent.services,
        account_read: agent.account_read,
        machines: data.assigned
          ? [...new Set([...(agent.machines ?? []), machineId])]
          : (agent.machines ?? []).filter((id) => id !== machineId),
        ...(agent.logins !== undefined ? { logins: agent.logins } : {}),
        ...(agent.guest_access
          ? { guest_access: agent.guest_access }
          : {}),
      };
      await mutation.mutateAsync(grants);
      form.reset(data);
      setSavedAssignment(data.assigned);
      const refreshed = await query.refetch();
      if (refreshed.error) {
        setError(
          "Assignment was saved, but the current capability state could not be refreshed.",
        );
      }
    } catch (cause) {
      setError(
        cause instanceof Error
          ? cause.message
          : "Could not save assignment.",
      );
    }
  });
  return (
    <GroupedFormScope>
      <div className="space-y-6">
        {agent.kind === "nyxbot" ? (
          <GroupedList
            title={translateUi("Machine membership")}
            footer={translateUi("NyxBot has owner machine membership. Its capability policy and the live owner-turn gate still apply.")}
          >
            <GroupedRow title={translateUi("Owner machine membership")} />
          </GroupedList>
        ) : (
          <form
            className="space-y-3"
            aria-label={translateUi("Specialist machine membership")}
            onSubmit={save}
          >
            <GroupedList
              title={translateUi("Machine membership")}
              footer={
                <>
                  <p>{translateUi("With capability editing enabled, new assignments start with capabilities off. Review the current policy after assigning. Removing membership cancels this agent’s work on this machine.")}</p>
                  {error ? (
                    <p role="alert" className="text-14 text-destructive">
                      {translateUi(error)}
                    </p>
                  ) : null}
                  {membershipSaved && !error ? (
                    <p role="status" className="text-14 text-success">{translateUi("Machine assignment saved. Review the capability state below; a capability save is a separate operation and does not roll back this assignment.")}</p>
                  ) : null}
                  {membershipSaved && capabilitySaveFailed ? (
                    <p role="alert" className="text-14 text-warning">{translateUi("Assignment succeeded, but capability changes failed. The assignment remains in place; reload the current capability state and retry editing when it is available.")}</p>
                  ) : null}
                </>
              }
            >
              <GroupedRow asChild interactive>
                <Label>
                  <Switch
                    className="order-last shrink-0"
                    checked={form.watch("assigned")}
                    onCheckedChange={(value) =>
                      form.setValue("assigned", value === true)
                    }
                  />
                  <span className="min-w-0 flex-1">{translateUi("Assign this machine to {{name}}", { name: agent.display_name ?? agent.name })}
                  </span>
                </Label>
              </GroupedRow>
            </GroupedList>
            <GroupedFormActions
          changes={() => describeChanges(form.formState.defaultValues, form.getValues(), [{ key: "assigned", label: translateUi("Machine membership") }])}
              label={translateUi("machine membership")}
              dirty={form.formState.isDirty}
              pending={mutation.isPending}
              disabled={agent.can_maintain === false}
              save={save}
              discard={() => {
                form.reset();
                setError(undefined);
              }}
              saveLabel={translateUi("Save assignment")}
            />
          </form>
        )}
        {query.error ? (
          <ErrorBanner
            message={translateUi("Could not load the current capability revision.")}
            onRetry={() => void query.refetch()}
          />
        ) : null}
        {assignment ? (
          <HostedCapabilities
            key={agent.id}
            agent={agent}
            agentId={agent.id}
            machine={assignment}
            unavailable={Boolean(query.error)}
            refreshing={query.isFetching}
            onRefresh={() => void query.refetch()}
            onSaveError={() => {
              setCapabilitySaveFailed(true);
            }}
            onSaveSuccess={() => {
              setCapabilitySaveFailed(false);
            }}
          />
        ) : !query.error ? (
          <GroupedList title={translateUi("Capabilities")}>
            <GroupedRow role={query.isPending ? "status" : undefined} title={translateUi(query.isPending ? "Loading capabilities…" : "Capabilities are not yet available from this machine.")} />
          </GroupedList>
        ) : null}
        <GroupedFormBar />
      </div>
    </GroupedFormScope>
  );
}

function HostedCapabilities({
  agentId,
  machine,
  onSaveError,
  onSaveSuccess,
  unavailable,
  agent,
  refreshing,
  onRefresh,
}: {
  readonly agent: AssistantAgent;
  readonly refreshing?: boolean;
  readonly onRefresh?: () => void;
  readonly unavailable?: boolean;
  readonly agentId: string;
  readonly machine: MachineAccess;
  readonly onSaveError?: () => void;
  readonly onSaveSuccess?: () => void;
}) {
  useUiTranslation();
  const enabled = useFeature(FEATURE_FLAG.MACHINE_CAPABILITIES);
  const contextsEnabled = useFeature(FEATURE_FLAG.MACHINE_CONTEXTS);
  return (
    <section aria-label={translateUi("Hosted agent capabilities")} className="space-y-3">
      <GroupedList
        title={translateUi("Capability policy")}
        footer={
          <p>{translateUi("Saving cancels this agent’s current work on this machine. Browser is required for Computer and Developer browser. Turning off Browser also removes Computer and Developer browser; other grants are preserved. External OAuth and Agent Key clients remain restricted to their existing shell/file tools and do not gain Browser or Computer access here.")}</p>
        }
      >
        <GroupedRow
          title={translateUi("Policy revision")}
          accessory={String(machine.revision)}
        />
      </GroupedList>
      {!enabled || !machine.protocol_v2 ? (
        <GroupedList footer={translateUi("Capability editing is unavailable until the account feature and Node protocol support are enabled.")}>
          <GroupedRow role="status" title={translateUi("Capability editing unavailable")} />
        </GroupedList>
      ) : null}
      <MachineCapabilityForm
        machine={machine}
        agentId={agentId}
        agent={agent}
        contextEnabled={contextsEnabled}
        capabilityEditing={enabled}
        refreshing={refreshing}
        onRefresh={onRefresh}
        unavailable={unavailable}
        onSaveError={onSaveError}
        onSaveSuccess={onSaveSuccess}
      />
      {machine.revocation_pending ? (
        <GroupedList footer={translateUi("Revocation delivery is pending; this is not proof of physical runtime stop.")}>
          <GroupedRow role="status" title={translateUi("Revocation pending")} />
        </GroupedList>
      ) : null}
    </section>
  );
}
