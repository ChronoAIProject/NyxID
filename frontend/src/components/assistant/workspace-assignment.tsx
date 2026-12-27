import { Label } from "@/components/ui/label";
import { NativeSelect } from "@/components/ui/native-select";
import { translateUi as t } from "@/i18n/use-ui-translation";
import { assignmentLabels } from "@/lib/assistant/nyxbot-labels";
import { assignment, type Assignment } from "@/schemas/workspace-setup";

export function WorkspaceAssignment({ value, choose, disabled, nyxbot, department, organization = false, narrow = false }: {
  organization?: boolean;
  narrow?: boolean;
  department?: boolean;
  nyxbot: boolean;
  value: Assignment;
  choose?: (value: Assignment) => void;
  disabled?: boolean;
}) {
  const labels = { ...assignmentLabels(), ...(organization && { owner: t("Workspace administrators") }) };
  return <div className="min-w-0 space-y-1">
    {choose ? <Label className="block space-y-1 text-foreground">
      <span>{t("Who can assign work")}</span>
      <NativeSelect value={value} disabled={disabled} onChange={event => choose(assignment.parse(event.target.value))}>
        <option value="owner">{labels.owner}</option>
        {(department || value === "department") && <option value="department" disabled={narrow}>{labels.department}</option>}
        <option value="workspace" disabled={narrow}>{labels.workspace}</option>
      </NativeSelect>
    </Label> : <>
      <Label asChild className="block text-foreground"><p>{t("Who can assign work")}</p></Label>
      <p className="type-body">{labels[value]}</p>
    </>}
    <p className="type-secondary text-text-secondary">{organization ? t("Work uses the organization’s connections and credits. Its administrators and the agent’s maintainers review requests.") : value === "owner"
      ? t("You and your agents can give it work. You pay for its runs.")
      : nyxbot ? t("NyxBot can use your whole NyxID account. Work from others runs with that access, and you pay for its runs.")
        : t("Work from others can use this agent’s connected services. You pay for its runs.")}</p>
  </div>;
}
