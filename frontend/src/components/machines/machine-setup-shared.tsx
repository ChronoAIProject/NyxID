import { Link } from "@tanstack/react-router";
import { MachineSeparationSupport } from "@/components/shared/machine-isolation";
import { GroupedList, GroupedRow } from "@/components/ui/grouped-list";
import { translateUi, useUiTranslation } from "@/i18n/use-ui-translation";
import { MACHINE_SAFETY, SINGLE_USER_SHELL_WARNING, type MachineSetup } from "@/schemas/machines";

export const labels = {
  shell: "Commands — run code and use connected services",
  files: "Files — read, edit and move files in workspace roots",
  browser: "Browser — use the managed browser",
  computer: "Computer — operate the desktop and browser",
};
export const states: Record<string, string> = {
  review: "Review your choices",
  selection_required: "Connected, but machine access requires an owner separation choice. Review Assistant → Machines, or rerun setup with an explicit choice.",
  waiting: "Waiting for the machine to connect…",
  approved: "Approved. Waiting for the machine…",
  connected: "Connected. NyxBot can verify the machine and continue.",
  expired: "Setup expired. Start a new setup to get a fresh command.",
  declined: "Pairing declined.",
  failed:
    "Setup failed. Start a new setup and check the machine's local status.",
  permissions_missing:
    "Connected, but computer permissions are missing. Run nyxid node machine status on the machine.",
  unavailable: "This machine has been removed or is no longer available.",
  offline: "The machine is offline. Start its node daemon to reconnect.",
};

export function SetupSafety({ docker }: { readonly docker: boolean }) {
  useUiTranslation();
  return (
    <GroupedList
      title={translateUi("Before you start")}
      footer={
        <>
          {!docker && <p>{translateUi(SINGLE_USER_SHELL_WARNING)}</p>}
          {docker && (
            <>
              <p>{translateUi("The Docker command downloads NyxID’s seccomp profile and passes --security-opt seccomp to enable Chromium’s user-namespace sandbox. It grants no additional container capabilities.")}</p>
              <p>{translateUi("The image is pinned to this server’s release. After a server upgrade, recreate the container with the matching image and the same identity and workspace volumes to keep this machine connected.")}</p>
            </>
          )}
        </>
      }
    >
      <GroupedRow
        title={translateUi("Review machine access")}
        description={<span className="text-warning">{translateUi(MACHINE_SAFETY)}</span>}
      />
    </GroupedList>
  );
}

export function setupProgressStatus(setup: MachineSetup) {
  const paired = ["connected", "selection_required", "offline", "permissions_missing"].includes(setup.status);
  if (paired && !setup.machine) {
    return "unavailable";
  }
  return setup.status;
}

export function SetupProgress({ setup }: { readonly setup: MachineSetup }) {
  useUiTranslation();
  const status = setupProgressStatus(setup);
  return (
    <GroupedList
      title={translateUi("Setup progress")}
      role="status"
      footer={
        <>
          {setup.selection_reason && !/^[a-z][a-z_]+$/.test(setup.selection_reason) && (
            <p>{setup.selection_reason.replace(/^[a-z_]+:\s*/, "")}</p>
          )}
          {setup.machine && (
            <MachineSeparationSupport humanOnly machine={setup.machine} />
          )}
        </>
      }
    >
      <GroupedRow title={translateUi(states[status] ?? "Waiting for setup…")} />
      {setup.machine && (
        <GroupedRow asChild interactive>
          <Link to="/assistant/machines" search={{ machine: setup.id, section: setup.status === "selection_required" ? "access" : "settings" }}>
            {setup.status === "selection_required" ? translateUi("Review machine separation") : translateUi("Open machine settings")}
          </Link>
        </GroupedRow>
      )}
      {setup.machine && (
        <GroupedRow
          title={translateUi("Enabled")}
          accessory={(["shell", "files", "browser", "computer"] as const)
            .filter((c) => setup.machine?.[c])
            .join(", ")}
        />
      )}
      {setup.conversation_id ? (
        <GroupedRow asChild interactive>
          <Link to="/assistant" search={{ c: setup.conversation_id }}>{translateUi("Back to NyxBot")}</Link>
        </GroupedRow>
      ) : null}
      {!setup.machine && (!setup.conversation_id || status === "unavailable") && (
        <GroupedRow asChild interactive>
          <Link to="/assistant/machines">{translateUi("Machines")}</Link>
        </GroupedRow>
      )}
    </GroupedList>
  );
}
