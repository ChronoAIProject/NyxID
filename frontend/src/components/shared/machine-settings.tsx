import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { Label } from "@/components/ui/label";
import { describeChanges, labelValue } from "@/lib/grouped-form-changes";
import { zodResolver } from "@hookform/resolvers/zod";
import { machineSettingsFormSchema } from "@/schemas/machines";
import {
  GroupedList,
  GroupedRow,
  GroupedSelectTrigger as SelectTrigger,
} from "@/components/ui/grouped-list";
import { GroupedFormActions } from "@/components/ui/grouped-form";
import { ChevronRight } from "lucide-react";
import {
  MachineIsolationDetails,
  MachineSeparationSupport,
} from "@/components/shared/machine-isolation";
import { useState } from "react";
import { Link } from "@tanstack/react-router";
import { useAppForm } from "@/components/ui/form";
import { MachineUpdate } from "@/components/shared/machine-update";
import { CopyableField } from "@/components/shared/copyable-field";
import type { MachineUpdateStatus } from "@/schemas/machines";
import {
  useMachineUpdatePolicy,
  useMachineSettings,
} from "@/hooks/use-machines";
import { SINGLE_USER_WARNING } from "@/schemas/machines";
import type { NodeInfo } from "@/types/nodes";
import { machineCapabilityLabels, nodeCapabilities } from "@/lib/machine-capability-labels";
import { Switch } from "@/components/ui/switch";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectValue,
} from "@/components/ui/select";

export function MachineSettings({
  node,
  canManage,
  update,
}: {
  readonly node: NodeInfo;
  readonly canManage: boolean;
  readonly update?: MachineUpdateStatus;
}) {
  useUiTranslation();
  const settings = useMachineSettings(node.id);
  const updatePolicy = useMachineUpdatePolicy(node.id);
  const [automaticDraft, setAutomaticDraft] = useState<boolean>();
  const automatic = automaticDraft ?? update?.automatic ?? false;
  const form = useAppForm({
    resolver: zodResolver(machineSettingsFormSchema),
    resetOptions: { keepDirtyValues: true },
    values: {
      confirm: node.machine_confirm ?? "none",
      allow: node.allow_single_user_saved_logins ?? false,
    },
  });
  const confirm = form.watch("confirm"),
    allow = form.watch("allow");
  const [acknowledged, setAcknowledged] = useState(false);
  const [error, setError] = useState<string>();
  const [saving, setSaving] = useState(false);
  const machine = node.machine;
  const settingsChanged = form.formState.isDirty;
  const automaticChanged = update && automatic !== update.automatic;
  const changed = settingsChanged || automaticChanged;
  async function save() {
    setError(undefined);
    setSaving(true);
    try {
      if (automaticChanged) {
        await updatePolicy.mutateAsync(automatic);
        setAutomaticDraft(undefined);
      }
      if (settingsChanged) {
        await settings.mutateAsync({
          machine_confirm: confirm,
          allow_single_user_saved_logins: allow,
          acknowledge_single_user_risk: acknowledged,
        });
        form.reset({ confirm, allow });
        setAcknowledged(false);
      }
    } catch (cause) {
      setError(
        cause instanceof Error
          ? cause.message
          : "Could not save machine settings.",
      );
    } finally {
      setSaving(false);
    }
  }
  function discard() {
    form.reset();
    setAutomaticDraft(undefined);
    setAcknowledged(false);
    setError(undefined);
  }
  if (!machine) return null;
  return (
    <form
      aria-label={translateUi("Machine settings")}
      onSubmit={form.handleSubmit(save)}
      className="flex min-h-0 min-w-0 flex-1 flex-col text-14"
    >
      <div className="space-y-6 [overflow-wrap:anywhere]">
        {update && (
          <>
            <MachineUpdate grouped name={node.name} status={update} />
            <GroupedList
              title={translateUi("Automatic updates")}
              footer={translateUi("Recommended. Updates wait until no job, turn, live desktop or owner control is active. You receive an update notification.")}
            >
              <GroupedRow asChild interactive>
                <Label>
                  <span className="min-w-0 flex-1">{translateUi("Update automatically when idle")}</span>
                  <Switch
                    checked={automatic}
                    disabled={!canManage}
                    onCheckedChange={(value) => setAutomaticDraft(value === true)}
                  />
                </Label>
              </GroupedRow>
            </GroupedList>
          </>
        )}
        {canManage && (
          <GroupedList
            title={translateUi("Owner confirmation")}
            footer={translateUi("Choose when an agent must ask before acting on this machine.")}
          >
            <GroupedRow
              title={translateUi("Owner confirmation")}
              accessory={
                <Select
                  value={confirm}
                  onValueChange={(value) =>
                    form.setValue("confirm", value as typeof confirm)
                  }
                  disabled={saving}
                >
                  <SelectTrigger aria-label={translateUi("Owner confirmation")}>
                    <SelectValue />
                  </SelectTrigger>
                  <SelectContent>
                    <SelectItem value="none">{translateUi("No confirmation")}</SelectItem>
                    <SelectItem value="changes">{translateUi("Confirm changes")}</SelectItem>
                    <SelectItem value="all">{translateUi("Confirm every operation")}</SelectItem>
                  </SelectContent>
                </Select>
              }
            />
          </GroupedList>
        )}
        {canManage &&
          (machine.browser ?? machine.computer) &&
          !machine.browser_isolated && (
            <GroupedList
              title={translateUi("Saved logins on a shared OS user")}
              footer={<p className="text-warning">{translateUi(SINGLE_USER_WARNING)}</p>}
            >
              <GroupedRow asChild interactive>
                <Label>
                  <span className="min-w-0 flex-1">{translateUi("Allow saved-login typing on this machine")}</span>
                  <Switch
                    checked={allow}
                    disabled={saving}
                    onCheckedChange={(value) => {
                      form.setValue("allow", value === true);
                      setAcknowledged(false);
                    }}
                  />
                </Label>
              </GroupedRow>
              {allow && !form.formState.defaultValues?.allow && (
                <GroupedRow asChild interactive>
                  <Label>
                    <span className="min-w-0 flex-1">{translateUi("I understand the shared-user risk and allow typing.")}</span>
                    <Switch
                      checked={acknowledged}
                      disabled={saving}
                      onCheckedChange={(value) => setAcknowledged(value === true)
                      }
                    />
                  </Label>
                </GroupedRow>
              )}
            </GroupedList>
          )}
        <GroupedList
          title={translateUi("Saved logins")}
          footer={
            <>
              <p>{translateUi("Manage website logins separately. Agents can fill approved fields in the secure browser; the developer browser never receives saved logins.")}</p>
            </>
          }
        >
          <GroupedRow asChild interactive>
            <Link to="/assistant/machines" search={{ tab: "logins" }}>
              <span className="flex-1">{translateUi("Manage saved logins")}</span>
              <ChevronRight
                aria-hidden
                className="size-[1.125em] text-text-tertiary"
              />
            </Link>
          </GroupedRow>
        </GroupedList>
      </div>
      {error ? <p role="alert" className="py-2 type-secondary text-destructive">{translateUi(error)}</p> : null}
      {canManage && (
        <GroupedFormActions
          changes={() => [
            ...describeChanges(form.formState.defaultValues, form.getValues(), [
              { key: "confirm", label: translateUi("Confirmations"), format: labelValue({ none: translateUi("No confirmation"), changes: translateUi("Confirm changes"), all: translateUi("Confirm every operation") }) },
              { key: "allow", label: translateUi("Allow saved logins on single-user machines") },
            ]),
            ...describeChanges({ automatic: update?.automatic ?? false }, { automatic }, [{ key: "automatic", label: translateUi("Update automatically when idle") }]),
          ]}
          label={translateUi("machine settings")}
          dirty={Boolean(changed)}
          pending={saving}
          disabled={
            allow && !form.formState.defaultValues?.allow && !acknowledged
          }
          save={form.handleSubmit(save)}
          discard={discard}
          saveLabel={translateUi("Save changes")}
        />
      )}
    </form>
  );
}

export function MachineNodeOverview({ node }: { readonly node: NodeInfo }) {
  useUiTranslation();
  const machine = node.machine;
  if (!machine) return null;
  const desktopEnabled = machine.computer || machine.browser;
  const isContainer = machine.installation === "container";
  const isMac = machine.os === "macos";
  const macPermissions = machine.computer_permissions;
  const needsMacPermissions = isMac && (!desktopEnabled || !machine.computer_ready);
  const macPermissionSteps = needsMacPermissions
    ? translateUi("On the Mac, open System Settings → Privacy & Security and allow Screen Recording and Accessibility for the app that runs the node. Restart the node after changing permissions.")
    : undefined;
  return (
    <>
      {!desktopEnabled && (
        <GroupedList title={translateUi("Set up remote desktop")}>
          <div className="space-y-3 p-4 type-body text-muted-foreground">
            {isContainer ? (
              <p>{translateUi("Enable Browser inside the existing container using the node's mounted configuration, then restart the container.")}</p>
            ) : (
              <>
                <p>{translateUi("Run this on the machine you want to control. Browser lets you watch and take over the managed browser. Add --computer if you also want an agent to operate desktop apps.")}</p>
                <CopyableField
                  label={translateUi("Enable Browser")}
                  value="nyxid node machine enable --browser"
                  grouped
                />
                <p>{translateUi("If you use a named profile or custom config directory, pass your existing --profile or --config before enable.")}</p>
                {macPermissionSteps && <p>{macPermissionSteps}</p>}
                {machine.os === "linux" && (
                  <p>{translateUi("The node needs an X11 session. For a headless host, configure Xvfb or use a machine container.")}</p>
                )}
                <p>{translateUi("Restart the node using the same method you used to start it. For the NyxID daemon, run this command with the same --profile or --config if you set one.")}</p>
                <CopyableField
                  label={translateUi("Restart the node daemon")}
                  value="nyxid node daemon restart"
                  grouped
                />
              </>
            )}
            <p>{translateUi("When the node reconnects, return to Machines and choose Watch / Take over desktop.")}</p>
          </div>
        </GroupedList>
      )}
      <GroupedList
        title={translateUi("Status and capabilities")}
        footer={
          <>
            <p>{translateUi("Workspace roots: ")}{machine.roots.join(", ")}</p>
            <MachineIsolationDetails machine={machine} />
            <p>{translateUi("Agents configured for Shared legacy can run granted commands and file tools in shared mode, even when separation is unavailable. A separated assignment refuses execution if its separate workspace is unavailable; it never falls back to shared mode.")}</p>
            <MachineSeparationSupport humanOnly machine={machine} />
          </>
        }
      >
        <GroupedRow
          title={node.is_connected ? translateUi("Connected") : translateUi("Disconnected")}
          description={[machine.os, machine.arch].join(" / ")}
        />
        <GroupedRow
          title={translateUi("Enabled capabilities")}
          description={machineCapabilityLabels(nodeCapabilities(machine)).join(" · ")}
        />
        <GroupedRow
          title={translateUi("Sharing set per agent")}
          description={
            !machine.shell || machine.commands_isolated === true
              ? undefined
              : machine.commands_isolated === false
                ? translateUi("Not isolated")
                : translateUi("Isolation unknown: update to check")
          }
        />
      </GroupedList>
      {desktopEnabled && (
        <GroupedList
          title={translateUi("Live desktop")}
          footer={
            <>
              {macPermissions && (
                <p>{translateUi("Screen Recording:")}{" "}
                  {macPermissions.screen_recording
                    ? translateUi("allowed")
                    : translateUi("not granted")}
                  {translateUi(". Accessibility:")}{" "}
                  {macPermissions.accessibility
                    ? translateUi("allowed")
                    : translateUi("not granted")}</p>
              )}
              {macPermissionSteps && <p>{macPermissionSteps}</p>}
            </>
          }
        >
          <GroupedRow
            title={
              machine.computer_ready
                ? translateUi("Ready")
                : translateUi("Permissions or display unavailable")
            }
            description={translateUi("{{value1}} mode · cua {{value2}}", { value1: machine.computer_mode, value2: machine.cua_version ?? "unavailable" })}
          />
          <GroupedRow asChild interactive>
            <Link
              to="/assistant/machines/$nodeId/desktop"
              params={{ nodeId: node.id }}
              search={{ conversation_id: undefined }}
            >
              <span className="flex-1">{translateUi("Open live desktop")}</span>
              <ChevronRight
                aria-hidden
                className="size-[1.125em] text-text-tertiary"
              />
            </Link>
          </GroupedRow>
        </GroupedList>
      )}
    </>
  );
}
