import { organizationAgentLabel } from "@/lib/assistant/workspace-labels";
import { useEffect, useState } from "react";
import { useFeature } from "@/hooks/use-feature-flag";
import { useWorkspaceRead } from "@/hooks/use-assistant-workspaces";
import type { Scope } from "@/hooks/use-workspace-setup";
import { FEATURE_FLAG } from "@/lib/feature-flags";
import { translateUi as t } from "@/i18n/use-ui-translation";
import { WorkspaceStop } from "../workspace-stop";
import { directory, workspace as workspaceSchema } from "@/schemas/assistant_workspaces";
import type { Sharing } from "@/schemas/workspace-setup";
import { Label } from "@/components/ui/label";
import { NativeSelect } from "@/components/ui/native-select";
import { AssistantButton as Button } from "../ui/button";
import { WorkspaceAgentPicker } from "../workspace-agents";

export function SharingDraft({ draft, scope, onResult }: { draft: Sharing; scope: Scope; onResult: (text: string) => void }) {
  const org = useFeature(FEATURE_FLAG.ASSISTANT_WORKSPACE_ORG_AGENTS);
  const enabled = useFeature(FEATURE_FLAG.ASSISTANT_GUILD) && (!draft.organization_id || org);
  const [selected, select] = useState(draft.workspace_id ?? "");
  const [opener, open] = useState<HTMLButtonElement>();
  const [saved, setSaved] = useState(false);
  const expires = Date.parse(draft.expires_at);
  const [expired, expire] = useState(() => Date.now() >= expires);
  useEffect(() => {
    const timer = setTimeout(() => expire(true), Math.max(0, expires - Date.now()));
    return () => clearTimeout(timer);
  }, [expires]);
  const session = { user: scope.owner, revision: scope.revision };
  const list = useWorkspaceRead({ ...session, view: "mine" }, directory, { enabled: enabled && !expired && !saved });

  const places = list.data?.workspaces.filter(p => p.state === "active" && p.role !== "viewer" && (!draft.organization_id || (p.owner.type === "organization" && p.owner.id === draft.organization_id))) ?? [];
  const destinations = draft.workspace_id ? places.filter((p) => p.id === draft.workspace_id) : places;
  const workspace = destinations.find(p => p.id === selected);
  const info = useWorkspaceRead({ ...session, workspace: workspace?.id, view: "workspace" }, workspaceSchema,
    { enabled: enabled && !expired && !saved && !!workspace?.entered });
  if (!enabled || expired || saved) return null;
  const stopped = info.data?.stopped;
  return <section className="space-y-3 rounded-2xl border border-line bg-panel p-4 [overflow-wrap:anywhere]">
    <h3 className="type-section-heading">{t("Workspace sharing")} · {draft.organization_id ? organizationAgentLabel(draft.agent_name, list.data?.organizations[draft.organization_id]) : draft.agent_name}</h3>
    {draft.reconnect && <p className="type-body">{t("This agent is no longer connected to this workspace. Review sharing to reconnect it. NyxBot will then continue your request here.")}</p>}
    {draft.organization_id && <p>{t("{{organization}} pays for this agent’s work.", { organization: list.data?.organizations[draft.organization_id] || t("Organization") })}</p>}
    {draft.restricted_chat && <p>{t("Direct chat is restricted. Sharing can let more people give this agent work in this workspace.")}</p>}
    {!!draft.unavailable_skills?.length && <p className="[overflow-wrap:anywhere]">
      {t("Skills unavailable in workspaces")} · {draft.unavailable_skills.join(", ")}
    </p>}
    {draft.description !== null && (!draft.organization_id || draft.description) && <p className="whitespace-pre-wrap type-body">{draft.description || t("The default description is “Personal NyxID agent”.")}</p>}
    {list.isError ? <Button onClick={() => void list.refetch()}>{t("Retry")}</Button>
      : list.isPending ? <p role="status">{t("Loading…")}</p>
      : !places.length ? <p>{t("Join a workspace as a member to share your agent.")}</p>
      : !destinations.length ? <p>{t("This draft is out of date. Ask NyxBot for a new one.")}</p>
      : <Label className="block space-y-1">
          <span>{t("Workspace")}</span>
          <NativeSelect disabled={!!draft.workspace_id} value={workspace?.id ?? ""} onChange={e => select(e.target.value)}>
            <option value="">{t("Choose a workspace")}</option>
            {destinations.map(p => <option key={p.id} value={p.id}>{p.name} · {
              p.owner.type === "organization" ? (p.owner.id && list.data.organizations[p.owner.id]) || t("Organization") : t("Personal")
            }</option>)}
          </NativeSelect>
        </Label>}
    <WorkspaceStop stopped={stopped} />
    <Button disabled={!!stopped || !workspace || !list.isSuccess} aria-haspopup="dialog" onClick={event => open(event.currentTarget)}>{draft.reconnect ? t("Review reconnection") : t("Review sharing")}</Button>
    {!stopped && opener && workspace && <WorkspaceAgentPicker board={{ ...session, workspace: workspace.id }}
      workspace={workspace} places={places} opener={opener} suggestion={draft}
      close={done => { open(undefined); setSaved(!!done); if (done) onResult(t("Sharing settings saved.")); }} />}
  </section>;
}
