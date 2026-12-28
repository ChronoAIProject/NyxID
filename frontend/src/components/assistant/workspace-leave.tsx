import { usePublicConfig } from "@/hooks/use-public-config";
import { WorkspaceArchiveEffects } from "@/components/shared/workspace-archive-effects";
import { useContext, useState } from "react";
import { useNavigate } from "@tanstack/react-router";
import { useQueryClient } from "@tanstack/react-query";
import { z } from "zod";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { Label } from "@/components/ui/label";
import { NativeSelect } from "@/components/ui/native-select";
import { useWorkspaceRead, useWorkspaceChange, type Board, type Session } from "@/hooks/use-assistant-workspaces";
import { nyxBotQueryKeys } from "@/hooks/use-nyxbot-agents";
import { DecisionCardInteractionBlocked } from "./decision-card-presentation";
import { useCardTranslation } from "./card-language";
import { ApiError } from "@/lib/api-error";
import { getAssistantIdentityRevision } from "@/lib/assistant/identity";
import { memberId, workspaceId } from "@/schemas/assistant_workspaces";
import { useAuthStore } from "@/stores/auth-store";

const preview = z.object({
  conversation: z.string().optional(), button: z.boolean().optional(),
  workspace: workspaceId, name: z.string(), review: z.string().length(64),
  candidates: z.array(z.object({ id: memberId, name: z.string() })).optional(),
  archive: z.boolean().optional(), alone: z.boolean().optional(),
  organization: z.boolean(), last_owner: z.boolean(), owners: z.array(z.object({ id: memberId, name: z.string() })),
});
type Props = {
  session: Session & { workspace?: string };
  onResult?: (text: string) => void;
  proposal?: string; conversation?: string;
  deny?: () => Promise<unknown>; disabled?: boolean;
  close?: () => void; left?: () => void;
};
function Review({ session, proposal, conversation, deny, disabled, close, left, onResult }: Props) {
  const { t } = useCardTranslation();
  const lastOwner = t("You’re the last owner. Make someone else an owner first.");
  const [choice, select] = useState<{ review: string; id: string }>();
  const [declining, decline] = useState(false);
  const [failed, fail] = useState(false);
  const client = useQueryClient();
  const query = useWorkspaceRead({ ...session, view: "leave", filters: { proposal } }, preview, { staleTime: Infinity });
  const submit = useWorkspaceChange(session, {
    leave: query.data, onConfirmed: () => onResult?.(query.data?.archive && query.data.alone ? t("Workspace archived.") : t("You left the workspace.")),
  });
  const row = query.data;
  const busy = useContext(DecisionCardInteractionBlocked) || disabled || declining || submit.isPending || query.isFetching;
  const cancel = deny ? <Button variant="secondary" disabled={busy} onClick={async () => {
    decline(true);
    try { await deny(); } catch { fail(true); } finally { decline(false); }
  }}>{t("Deny")}</Button> : close && <Button variant="ghost" disabled={busy} onClick={close}>{t("Back")}</Button>;
  const archive = row?.alone && row.archive && row.last_owner;
  if (submit.isSuccess) return <p role="status">{submit.variables?.kind === "leave" && submit.variables.archive
    ? t("Workspace archived.") : t("You left the workspace.")}</p>;
  if (submit.isError) {
    const code = submit.error instanceof ApiError ? submit.error.errorResponse.error : "";
    const changed = submit.error instanceof ApiError && submit.error.status >= 400 && submit.error.status < 500 && submit.error.status !== 408;
    return <div className="space-y-2">
      <p role="alert">{archive ? t("We couldn’t confirm the archive. Check your workspaces before trying again.")
        : code === "owner_added_leave_unconfirmed" ? t("The new owner was added. We couldn’t confirm that you left. Check your workspaces before trying again.")
        : code === "last_owner" ? lastOwner
        : changed ? t("The workspace changed. Review it again before leaving.")
        : t("We couldn’t confirm that you left. Check your workspaces before trying again.")}</p>
      {changed && <Button disabled={busy || query.isFetching} onClick={async () => {
        await query.refetch();
        submit.reset();
      }}>{t("Refresh")}</Button>}
      {cancel}
    </div>;
  }
  if (failed || query.isError || (row && (proposal
    ? row.button !== !deny || !row.conversation || (conversation && row.conversation !== conversation)
    : row.workspace !== session.workspace || row.button !== undefined))) {
    return <div className="space-y-2">
      <p role="alert">{t("The workspace changed. Review it again before leaving.")}</p>
      {cancel}
      <Button disabled={busy} onClick={() => { fail(false); void query.refetch(); }}>{t("Refresh")}</Button>
    </div>;
  }
  if (!row) return <p role="status">{t("Loading…")}</p>;
  const onSuccess = () => {
    left?.();
    if (row.conversation && deny) {
      void client.invalidateQueries({ queryKey: nyxBotQueryKeys.history(session.user, row.conversation) });
      void client.invalidateQueries({ queryKey: nyxBotQueryKeys.threads(session.user) });
    }
  };
  if (archive) return <section className="space-y-3 type-body [overflow-wrap:anywhere]">
    <h3 className="type-section-heading"><bdi>{row.name}</bdi></h3>
    <p>{t("You’re the only person here. You can restore this workspace later.")}</p>
    <WorkspaceArchiveEffects t={t} />
    <div className="flex flex-wrap gap-2">
      {cancel}
      <Button variant="destructive" disabled={busy} onClick={() =>
        submit.mutate({ kind: "leave", proposal, review: row.review, archive: true }, { onSuccess })
      }>{t("Archive workspace")}</Button>
    </div>
  </section>;
  if (row.last_owner && !row.candidates?.length) return <div className="space-y-2"><p><bdi>{row.name}</bdi> · {lastOwner}</p>{cancel}</div>;
  const owners = row.last_owner ? row.candidates ?? [] : row.owners;
  const ownerNames = new Set(owners.map(owner => owner.name.trim()));
  const successor = owners.length === 1 ? owners[0]?.id : choice?.review === row.review ? choice.id : undefined;
  return <section className="space-y-3 type-body [overflow-wrap:anywhere]">
    <h3 className="type-section-heading"><bdi>{row.name}</bdi></h3>
    {deny && <p>{t("Leave this workspace?")}</p>}
    <p>{t("Your agents will be archived here. Their running work will stop, and your triggers will be disabled.")}</p>
    {row.last_owner && <p>{t("You’re the last owner. Give someone else the owner role before you leave.")}</p>}
    {owners.length === 1 && <p>{t("New owner")} · <bdi>{owners[0]?.name}</bdi></p>}
    {owners.length > 1 && <Label className="block space-y-1">
      <span>{t("New owner")}</span>
      <NativeSelect disabled={busy} value={successor ?? ""} onChange={event => select({ review: row.review, id: event.target.value })}>
        <option value="" disabled>{t("Choose an owner")}</option>
        {owners.map(owner => <option key={owner.id} value={owner.id}>{ownerNames.size === owners.length ? owner.name : `${owner.name} · ${owner.id}`}</option>)}
      </NativeSelect>
    </Label>}
    {!row.organization && owners.length > 0 && <p>{t("Workspace agents will stop until the new owner turns them on and takes over their costs.")}</p>}
    <div className="flex flex-wrap gap-2">
      {cancel}
      <Button variant="destructive" disabled={busy || (!!owners.length && !successor)} onClick={() =>
        submit.mutate({ kind: "leave", proposal, review: row.review, new_owner: successor }, { onSuccess })
      }>{row.last_owner ? t("Hand over and leave") : t("Leave workspace")}</Button>
    </div>
  </section>;
}

export function LeaveDecision(props: Omit<Props, "session" | "left" | "close"> & { proposal: string }) {
  const { language } = useCardTranslation();
  const user = useAuthStore(state => state.user?.id);
  const revision = getAssistantIdentityRevision();
  if (!user) return null;
  return <div lang={language} className="space-y-3 rounded-xl border border-line bg-box p-4 type-body">
    <Review key={JSON.stringify([user, revision, props.proposal])} session={{ user, revision }} {...props} />
  </div>;
}

export function LeaveWorkspace({ board, solo }: { board: Board; solo: boolean }) {
  const { t } = useCardTranslation();
  const [open, show] = useState(false);
  const navigate = useNavigate();
  const config = usePublicConfig({ enabled: solo });
  const offerArchive = solo && config.data?.workspace_erasure_enabled === true;
  const previewQuery = useWorkspaceRead({ ...board, view: "leave" }, preview, { enabled: offerArchive });
  const label = offerArchive && previewQuery.data?.alone && previewQuery.data.archive ? t("Archive workspace") : t("Leave workspace");
  return <>
    <Button variant="ghost" onClick={() => show(true)}>{label}</Button>
    <Dialog open={open} onOpenChange={show}>
      <DialogContent aria-describedby={undefined}>
        <DialogHeader><DialogTitle>{label}</DialogTitle></DialogHeader>
        {open && <Review session={board} close={() => show(false)}
          left={() => void navigate({ to: "/assistant/workspaces", search: {}, replace: true })} />}
      </DialogContent>
    </Dialog>
  </>;
}
