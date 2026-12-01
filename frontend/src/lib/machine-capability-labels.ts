import { translateUi } from "@/i18n/use-ui-translation";
import type { MachineProfile, RemoteMachine } from "@/schemas/machines";

type Capability = NonNullable<RemoteMachine["capabilities"]>[number];
const capabilities: readonly Capability[] = ["shell", "files", "browser", "computer"];

export function nodeCapabilities(profile: MachineProfile) {
  return capabilities.filter((key) =>
    key === "browser" ? profile.browser ?? profile.computer : profile[key],
  );
}

export function machineCapabilityLabels(enabled: readonly Capability[]) {
  const labels = {
    shell: translateUi("Commands"),
    files: translateUi("Files"),
    browser: translateUi("Browser"),
    computer: translateUi("Computer"),
  };
  return capabilities.filter((key) => enabled.includes(key)).map((key) => labels[key]);
}
