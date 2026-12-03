import type { z } from "zod";
import type { agentSkillsSchema } from "@/schemas/agent-skills";
import { useRemoveAgentSkillset } from "@/hooks/use-agent-skillsets";
import { useUiTranslation } from "@/i18n/use-ui-translation";
import { Button } from "@/components/ui/button";

export function AttachedSkillsets({ agentId, current, readOnly }: { readonly agentId: string; readonly current: z.infer<typeof agentSkillsSchema>; readonly readOnly: boolean }) {
  const { t } = useUiTranslation();
  const remove = useRemoveAgentSkillset(agentId);
  if (!current.skillsets.length) return null;
  return <section aria-label={t("Attached skillsets")} className="space-y-3">
    <h4 className="type-section-heading">{t("Attached skillsets")}</h4>
    <ul className="divide-y divide-hairline rounded-lg border border-hairline">{current.skillsets.map((pin) => <li key={pin.skillset_id} className="flex flex-wrap items-center justify-between gap-3 p-3">
      <div className="min-w-0"><p className="type-row-title">{pin.name} <span className="type-secondary text-text-tertiary">{pin.version}</span></p><p className="type-secondary text-muted-foreground">{t("{{count}} members", { count: pin.direct_member_ids.length })}</p></div>
      {!readOnly && <Button variant="outline" size="sm" disabled={remove.isPending} aria-label={t("Remove {{name}}", { name: pin.name })} onClick={() => remove.mutate({ expected_revision: current.revision, skillsets: current.skillsets.filter((entry) => entry.skillset_id !== pin.skillset_id) })}>{t("Remove")}</Button>}
    </li>)}</ul>
    {remove.isError && <p role="alert" className="type-body text-destructive">{t("Could not remove this skillset. Refresh Skills and try again.")}</p>}
  </section>;
}
