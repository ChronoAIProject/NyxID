import { useContext, useState, type ReactNode } from "react";
import { useQueryClient } from "@tanstack/react-query";
import { z } from "zod";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { useAppForm } from "@/components/ui/form";
import { Label } from "@/components/ui/label";
import { NativeSelect } from "@/components/ui/native-select";
import { useWorkspaceRead, useWorkspaceChange, type Board, type Session } from "@/hooks/use-assistant-workspaces";
import { nyxBotQueryKeys } from "@/hooks/use-nyxbot-agents";
import { getAssistantIdentityRevision } from "@/lib/assistant/identity";
import { memberId, workspaceId } from "@/schemas/assistant_workspaces";
import { useAuthStore } from "@/stores/auth-store";
import { useCardTranslation } from "./card-language";
import { DecisionCardInteractionBlocked } from "./decision-card-presentation";

const role = z.enum(["owner", "admin", "member", "viewer"]);
const preview = z.object({
  workspace: workspaceId, name: z.string(), review: z.string().length(64),
  members: z.array(z.object({ id: memberId, name: z.string(), role, choices: z.array(role), owns: z.boolean() })),
  conversation: z.string().optional(), button: z.boolean().optional(), member: memberId.optional(), role: role.optional(),
});
type Preview = z.infer<typeof preview>;
type Member = Preview["members"][number];
type Decision = { onResult?: (message: string) => void; proposal: string; conversation?: string; disabled?: boolean; deny?: () => Promise<unknown> };

function useRoleLabels() {
  const { t } = useCardTranslation();
  return { owner: t("Owner"), admin: t("Admin"), member: t("Member"), viewer: t("Viewer") };
}

function display(view: Preview, member: Member) {
  return view.members.some(m => m.id !== member.id && m.name.trim() === member.name.trim())
    ? `${member.name} · ${member.id}` : member.name;
}

function Review({ session, view, member, proposal, busy, cancel, close, onResult }: {
  session: Session & { workspace?: string }; view: Preview; member: Member; proposal?: string;
  onResult?: (message: string) => void; busy: boolean; cancel?: ReactNode; close?: () => void;
}) {
  const { t } = useCardTranslation();
  const labels = useRoleLabels();
  const explanation = {
    owner: t("Owners manage the workspace, change roles and can archive it."),
    admin: t("Admins manage people, agents and workspace limits."),
    member: t("Members can give work to agents and share their own agents."),
    viewer: t("Viewers can only read. Their agents stop working here."),
  };
  const heirs = member.owns ? view.members.filter(m => m.role === "owner" && m.id !== member.id) : [];
  const form = useAppForm({ defaultValues: { role: view.role ?? "", heir: heirs.length === 1 ? heirs[0]!.id : "" } });
  const selected = role.safeParse(form.watch("role")).data;
  const heir = form.watch("heir");
  const client = useQueryClient();
  const submit = useWorkspaceChange(session, { onConfirmed: () => onResult?.(t("Role changed.")) });
  const disabled = busy || submit.isPending;
  if (submit.isSuccess) return <p role="status">{t("Role changed.")}</p>;
  if (submit.isError) return <div className="space-y-2">
    <p role="alert">{t("Check the current role in Workspace settings before trying again.")}</p>
    {cancel}
  </div>;
  return <form className="space-y-3 type-body [overflow-wrap:anywhere]" onSubmit={form.handleSubmit(() => {
    if (disabled || !selected || !member.choices.includes(selected) || (member.owns && !heirs.some(m => m.id === heir))) return;
    submit.mutate({ kind: "change_role", proposal, review: view.review, member: member.id, role: selected, new_owner: heir || undefined }, {
      onSuccess: () => {
        close?.();
        if (view.conversation && !view.button) {
          void client.invalidateQueries({ queryKey: nyxBotQueryKeys.history(session.user, view.conversation) });
          void client.invalidateQueries({ queryKey: nyxBotQueryKeys.threads(session.user) });
        }
      },
    });
  })}>
    <p className="type-body-strong"><bdi>{view.name}</bdi></p>
    <p><bdi>{display(view, member)}</bdi> · {labels[member.role]}{view.role && <> → <strong>{labels[view.role]}</strong></>}</p>
    {!proposal && <Label className="block space-y-1">
      <span>{t("New role")}</span>
      <NativeSelect {...form.register("role")} disabled={disabled}>
        <option value="" disabled>{t("Choose a role")}</option>
        {member.choices.map(r => <option key={r} value={r}>{labels[r]}</option>)}
      </NativeSelect>
    </Label>}
    {selected && <p>{explanation[selected]}</p>}
    {heirs.length === 1 && <p>{t("New owner")} · <bdi>{display(view, heirs[0]!)}</bdi></p>}
    {heirs.length > 1 && <Label className="block space-y-1">
      <span>{t("New owner")}</span>
      <NativeSelect {...form.register("heir")} disabled={disabled}>
        <option value="" disabled>{t("Choose an owner")}</option>
        {heirs.map(m => <option key={m.id} value={m.id}>{display(view, m)}</option>)}
      </NativeSelect>
    </Label>}
    {member.owns && <p>{t("Workspace agents will stop until the new owner turns them on and takes over their costs.")}</p>}
    <div className="flex flex-wrap gap-2">
      {!submit.isPending && cancel}
      <Button type="submit" disabled={disabled || !selected || (member.owns && !heir)}>{t("Change role")}</Button>
    </div>
  </form>;
}

export function PeopleRoles({ board, children }: { board: Board; children: ReactNode }) {
  const { t } = useCardTranslation();
  const labels = useRoleLabels();
  const query = useWorkspaceRead({ ...board, view: "roles" }, preview);
  const view = query.data;
  const [editing, edit] = useState<{ member: Member; view: Preview }>();
  const close = () => edit(undefined);
  if (query.isError || !view || view.workspace !== board.workspace) return <>{children}
    {query.isError && <Button variant="ghost" onClick={() => void query.refetch()}>{t("Reload roles")}</Button>}
  </>;
  const names = new Set<string>();
  const duplicates = new Set<string>();
  for (const member of view.members) {
    const name = member.name.trim();
    if (names.has(name)) duplicates.add(name);
    names.add(name);
  }
  return <>
    {view.members.map(m => <div key={m.id} className="flex flex-wrap items-center justify-between gap-2 border-t border-hairline py-2">
      <span className="min-w-0"><bdi>{duplicates.has(m.name.trim()) ? `${m.name} · ${m.id}` : m.name}</bdi> · {labels[m.role]}</span>
      {!!m.choices.length && <Button variant="ghost" disabled={query.isFetching || query.isError}
        onClick={() => edit({ member: m, view })}>{t("Change role")}</Button>}
    </div>)}
    <Dialog open={!!editing} onOpenChange={open => { if (!open) close(); }}>
      <DialogContent aria-describedby={undefined}>
        <DialogHeader><DialogTitle>{t("Change role")}</DialogTitle></DialogHeader>
        {editing && (editing.view.review !== view.review || query.isError
          ? <p role="alert">{t("Settings changed. Reopen this dialog to review them.")}</p>
          : <Review session={board} view={view} member={editing.member} close={close} busy={query.isFetching}
            cancel={<Button type="button" variant="ghost" onClick={close}>{t("Back")}</Button>} />)}
      </DialogContent>
    </Dialog>
  </>;
}

function Card({ session, proposal, conversation, deny, disabled, onResult }: Decision & { session: Session }) {
  const { t } = useCardTranslation();
  const [declining, decline] = useState(false);
  const [failed, fail] = useState(false);
  const query = useWorkspaceRead({ ...session, view: "roles", filters: { proposal } }, preview, { staleTime: Infinity });
  const busy = useContext(DecisionCardInteractionBlocked) || !!disabled || declining || query.isFetching;
  const cancel = deny && <Button type="button" variant="secondary" disabled={busy} onClick={async () => {
    decline(true);
    try { await deny(); } catch { fail(true); } finally { decline(false); }
  }}>{t("Deny")}</Button>;
  const view = query.data;
  const member = view?.members.find(m => m.id === view.member);
  if (query.isPending) return <p role="status">{t("Loading…")}</p>;
  if (failed || query.isError || !member || !view?.role || !member.choices.includes(view.role) ||
      view.button !== !deny || !view.conversation || (conversation && view.conversation !== conversation)) {
    return <><p role="alert">{t("Check the current role in Workspace settings before trying again.")}</p>{cancel}</>;
  }
  return <Review key={view.review} session={session} proposal={proposal} view={view} member={member} busy={busy} cancel={cancel} onResult={onResult} />;
}

export function RoleDecision(props: Decision) {
  const { language } = useCardTranslation();
  const user = useAuthStore(state => state.user?.id);
  const revision = getAssistantIdentityRevision();
  if (!user) return null;
  return <div lang={language} className="space-y-3 rounded-xl border border-line bg-box p-4 type-body">
    <Card key={JSON.stringify([user, revision, props.proposal])} session={{ user, revision }} {...props} />
  </div>;
}
