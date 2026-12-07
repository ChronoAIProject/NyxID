import { useQuery } from "@tanstack/react-query";
import { SkeletonRows } from "../../components/Skeleton";
import {
  SettingsGroup,
  SettingsRow,
} from "../../components/settings/SettingsList";
import { Notice } from "../../components/workspace/WorkspaceUI";
import { useAppLanguage } from "../../i18n/LanguageProvider";
import { translateApp } from "../../i18n/appTranslation";
import type { MachineInventory } from "./machineContracts";
import { machineWebPath } from "./machineContracts";
import { cloudSandboxKey, type useMachineRuntime } from "./MachineUI";
import {
  cloudSandboxFeature,
  listCloudSandboxes,
  sandboxWebPath,
} from "./cloudResources";

type OpenWeb = (path: string) => void;
type MachineRuntime = ReturnType<typeof useMachineRuntime>;

function statusLabel(state: string | undefined) {
  switch (state) {
    case "ready":
      return translateApp("Ready");
    case "reserved":
    case "creating":
    case "provisioning":
      return translateApp("Provisioning");
    case "degraded":
      return translateApp("Degraded");
    case "stopping":
      return translateApp("Pausing");
    case "paused":
      return translateApp("Paused");
    case "resuming":
      return translateApp("Resuming");
    case "deleting":
      return translateApp("Deleting…");
    case "deleted":
      return translateApp("Deleted");
    case "reconciling":
      return translateApp("Checking status");
    case "retiring":
      return translateApp("Retiring");
    case "retired":
      return translateApp("Retired");
    case "failed":
      return translateApp("Failed");
    default:
      return translateApp("Unknown");
  }
}

export function CloudMachineSections({
  inventory,
  runtime,
  onWeb,
}: {
  inventory?: MachineInventory;
  runtime: MachineRuntime;
  onWeb: OpenWeb;
}) {
  useAppLanguage();
  const showSandboxes = inventory?.features.includes(cloudSandboxFeature);
  return (
    <>
      <SettingsGroup inset={false}>
        <SettingsRow
          tone="action"
          label={translateApp("Pair a machine on web")}
          accessibilityHint={translateApp("Opens NyxID on the web")}
          onPress={() => onWeb("/assistant/machines/new?where=this_computer")}
        />
      </SettingsGroup>
      {inventory?.hosted.length ||
      inventory?.features.includes("experimental:remote-machines") ? (
        <SettingsGroup title={translateApp("Hosted machines")} inset={false}>
          {inventory?.hosted.map((machine) => (
            <SettingsRow
              key={machine.node_id}
              label={machine.name ?? machine.sandbox_name ?? machine.node_id}
              value={statusLabel(machine.resource_state)}
              accessibilityHint={translateApp("Opens NyxID on the web")}
              onPress={() => onWeb(machineWebPath(machine.node_id))}
            />
          ))}
          {inventory?.hosted.length === 0 && (
            <SettingsRow label={translateApp("No hosted machines")} />
          )}
          {inventory?.features.includes("experimental:remote-machines") && (
            <SettingsRow
              tone="action"
              label={translateApp("Create hosted machine on web")}
              accessibilityHint={translateApp("Opens NyxID on the web")}
              onPress={() => onWeb("/assistant/machines/new?where=hosted")}
            />
          )}
        </SettingsGroup>
      ) : null}
      {showSandboxes && <CloudSandboxes runtime={runtime} onWeb={onWeb} />}
    </>
  );
}

function CloudSandboxes({
  runtime,
  onWeb,
}: {
  runtime: MachineRuntime;
  onWeb: OpenWeb;
}) {
  useAppLanguage();
  const sandboxes = useQuery({
    queryKey: cloudSandboxKey(runtime.epoch),
    queryFn: ({ signal }) => listCloudSandboxes(signal),
    enabled: runtime.active,
    retry: false,
    refetchInterval: runtime.active ? 10_000 : false,
    refetchIntervalInBackground: false,
  });
  const data = sandboxes.isError ? undefined : sandboxes.data;
  return (
    <SettingsGroup title={translateApp("Cloud sandboxes")} inset={false}>
      {sandboxes.isPending && (
        <SkeletonRows
          rows={2}
          accessibilityLabel={translateApp("Loading cloud sandboxes")}
        />
      )}
      {(sandboxes.isError || data?.complete === false) && (
        <Notice
          tone="error"
          message={translateApp(
            "Cloud sandbox inventory is incomplete. Check it on the web.",
          )}
        />
      )}
      {data?.sandboxes.map((sandbox) => (
        <SettingsRow
          key={sandbox.id}
          label={sandbox.label}
          value={statusLabel(
            sandbox.admission_state === "associated"
              ? sandbox.observation_state
              : sandbox.admission_state,
          )}
          accessibilityHint={translateApp("Opens NyxID on the web")}
          onPress={() => onWeb(sandboxWebPath(sandbox.id))}
        />
      ))}
      {data?.complete && data.sandboxes.length === 0 && (
        <SettingsRow label={translateApp("No cloud sandboxes")} />
      )}
      <SettingsRow
        tone="action"
        label={translateApp("Open cloud sandboxes on web")}
        accessibilityHint={translateApp("Opens NyxID on the web")}
        onPress={() => onWeb(sandboxWebPath())}
      />
    </SettingsGroup>
  );
}
