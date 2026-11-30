import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { MachineIsolationBadge, MachineIsolationDetails } from "@/components/shared/machine-isolation";
import { Link } from "@tanstack/react-router";
import { DetailSection } from "@/components/shared/detail-section";
import type { NodeInfo } from "@/types/nodes";

export function MachineSummary({ node }: { readonly node: NodeInfo }) {
  useUiTranslation();
  const machine = node.machine;
  if (!machine) return null;
  return (
    <DetailSection title={translateUi("Machine access")}>
      <div className="space-y-3 text-14">
        <p>
          {[
            machine.shell && translateUi("Commands"),
            machine.files && translateUi("Files"),
            (machine.browser ?? machine.computer) && translateUi("Browser"),
                machine.computer && translateUi("Computer"),
          ]
            .filter(Boolean)
            .join(" · ")}
        </p>
        <MachineIsolationBadge machine={machine} />
        <MachineIsolationDetails machine={machine} />
        <p>{translateUi("Owner confirmation: ")}{translateUi(node.machine_confirm === "all" ? "Confirm every operation" : node.machine_confirm === "changes" ? "Confirm changes" : node.machine_confirm === "none" ? "No confirmation" : "Not reported")}</p>
        <Link to="/assistant/machines" search={{ machine: node.id }} className="text-primary-text underline">{translateUi("Manage in Assistant → Machines")}</Link>
      </div>
    </DetailSection>
  );
}
