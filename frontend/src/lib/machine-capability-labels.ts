import { translateUi } from "@/i18n/use-ui-translation";
import type { MachineCapability, MachineProfile } from "@/schemas/machines";

const capabilities: readonly MachineCapability[] = ["shell", "files", "browser", "computer"];

export function nodeCapabilities(profile: MachineProfile) {
  return capabilities.filter((key) =>
    key === "browser" ? profile.browser ?? profile.computer : profile[key],
  );
}

export function machineCapabilityLabels(enabled: readonly MachineCapability[]) {
  const labels = {
    shell: translateUi("Commands"),
    files: translateUi("Files"),
    browser: translateUi("Browser"),
    computer: translateUi("Computer"),
  };
  return capabilities.filter((key) => enabled.includes(key)).map((key) => labels[key]);
}
