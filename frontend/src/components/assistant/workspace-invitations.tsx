import { workspaceLimit } from "@/lib/assistant/workspace-limit";
import { useEffect, useRef, useState } from "react";
import { useNavigate } from "@tanstack/react-router";
import { useQueryClient } from "@tanstack/react-query";
import { z } from "zod";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { Label } from "@/components/ui/label";
import { NativeSelect } from "@/components/ui/native-select";
import { translateUi as t } from "@/i18n/use-ui-translation";
import { ApiError } from "@/lib/api-error";
import { getFormattingLocale } from "@/lib/formatting-locale";
import { clearWorkspaceInvite, pendingWorkspaceInvite, workspaceInviteEvent, workspaceLink } from "@/lib/workspace-invite";
import { accountKey, sendInvitation, useWorkspacePages, type Board, type Session } from "@/hooks/use-assistant-workspaces";
import { createdInvitation, invitation, invitationPreview, invitationRole, type InviteRole } from "@/schemas/assistant_workspaces";

const done = z.object({ ok: z.literal(true) });
const caption = "type-secondary text-text-secondary";

function roleName(role: string) {
  if (role === "admin") return t("Admin");
  if (role === "owner") return t("Owner");
  return role === "member" ? t("Member") : t("Viewer");
}

function expiry(iso: string) {
  return t("Expires {{date}}", { date: new Date(iso).toLocaleString(getFormattingLocale()) });
}

function message(error: unknown) {
  if (error instanceof ApiError) {
    const limit = workspaceLimit(error.errorResponse.error);
    if (limit) return limit;
    if (error.errorResponse.error === "workspace_stopped") return t("This workspace is stopped by a platform administrator.");
    if (error.status === 404) return t("This invitation is invalid, expired or already used.");
    if (error.status === 403) return t("Your role does not allow this invitation. Ask a workspace administrator for help.");
    if (error.errorResponse.error === "already_exists") return t("You’re already a member of this workspace.");
    if (error.errorResponse.error === "limit_reached") return t("Revoke an unused invitation before creating another.");
    if (error.status === 429) return t("Too many requests. Wait a moment and try again.");
  }
  return t("Workspaces cannot be reached right now");
}

export function InvitationManager({ board, owner, stopped }: { board: Board; owner: boolean; stopped: boolean }) {
  const [open, setOpen] = useState(false);
  return <>
    <Button size="sm" onClick={() => setOpen(true)}>{t("Invitations")}</Button>
    <Dialog open={open} onOpenChange={setOpen}>
      {open && <DialogContent className="max-h-[90dvh] overflow-y-auto">
        <DialogHeader>
          <DialogTitle>{stopped ? t("Invitations") : t("Invite people")}</DialogTitle>
          <DialogDescription>{stopped ? t("This workspace is stopped by a platform administrator.") : t("Each link works once and expires in seven days. Share it privately.")}</DialogDescription>
        </DialogHeader>
        <Links key={String(owner)} board={board} owner={owner} stopped={stopped} />
      </DialogContent>}
    </Dialog>
  </>;
}

function Links({ board, owner, stopped }: { board: Board; owner: boolean; stopped: boolean }) {
  const query = useWorkspacePages({ ...board, view: "invitations" }, invitation);
  const client = useQueryClient();
  const [role, setRole] = useState<InviteRole>("viewer");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [copied, setCopied] = useState(false);
  const [link, setLink] = useState<{ id: string; url: string }>();
  const creation = useRef<{ role: InviteRole; key: string } | null>(null);
  async function save(revoke?: string) {
    setBusy(true);
    setError("");
    setCopied(false);
    try {
      if (revoke) {
        await sendInvitation(board, crypto.randomUUID(), { kind: "revoke_invitation", invitation: revoke }, done);
        if (link?.id === revoke) setLink(undefined);
      } else {
        setLink(undefined);
        if (creation.current?.role !== role) creation.current = { role, key: crypto.randomUUID() };
        const created = await sendInvitation(board, creation.current.key, { kind: "create_invitation", role }, createdInvitation);
        creation.current = null;
        setLink({ id: created.invitation.id, url: workspaceLink(board.workspace, created.invitation.id, created.token) });
      }
      await query.refetch();
    } catch (reason) {
      setError(message(reason));
      void client.invalidateQueries({ queryKey: accountKey(board) });
    } finally { setBusy(false); }
  }
  return <div className="space-y-4">
    {!stopped && <div className="flex flex-wrap items-end gap-2">
      <Label className="flex-1 space-y-2"><span>{t("Invitation role")}</span>
        <NativeSelect value={role} disabled={busy} onChange={(event) => {
          setRole(invitationRole.parse(event.target.value));
          setLink(undefined);
          creation.current = null;
        }}>
          {invitationRole.options.filter((r) => owner || r !== "admin").map((r) =>
            <option key={r} value={r}>{roleName(r)}</option>)}
        </NativeSelect>
      </Label>
      <Button variant="primary" disabled={busy} onClick={() => void save()}>{t("Create link")}</Button>
    </div>}
    {link && <div className="space-y-2 rounded-lg bg-overlay p-3">
      <p className={caption}>{t("Copy this link now. You won’t be able to see it again.")}</p>
      <input readOnly autoComplete="off" className="w-full rounded-md border border-hairline bg-background p-2 type-secondary"
        aria-label={t("Invitation link")} value={link.url} onFocus={(event) => event.target.select()} />
      <Button size="sm" onClick={async () => {
        try { await navigator.clipboard.writeText(link.url); setCopied(true); }
        catch { setError(t("Select the link and copy it manually.")); }
      }}>{copied ? t("Copied") : t("Copy link")}</Button>
    </div>}
    {error && <p role="alert" className={caption}>{error}</p>}
    <h3 className="type-section-heading">{t("Open invitations")}</h3>
    {query.isPending && <p className={caption}>{t("Loading…")}</p>}
    {query.isError && <div role="alert" className={caption}>{message(query.error)}
      <Button variant="ghost" onClick={() => void query.refetch()}>{t("Retry")}</Button></div>}
    {query.isSuccess && !query.rows.length && <p className={caption}>{t("No open invitations.")}</p>}
    {query.rows.map((entry) => <div className="flex items-center justify-between gap-3 border-t border-hairline pt-3" key={entry.id}>
      <div><p className="type-secondary-emphasis">{roleName(entry.role)} · {entry.id.slice(-6)}</p>
        <p className={caption}>{expiry(entry.expires_at)}</p></div>
      <Button disabled={busy} size="sm" onClick={() => void save(entry.id)}>{t("Revoke")}</Button>
    </div>)}
    {query.hasNextPage && <Button disabled={query.isFetchingNextPage} onClick={() => void query.fetchNextPage()}>{t("Load more")}</Button>}
  </div>;
}

export function InvitationLanding({ session }: { session: Session }) {
  const [generation, setGeneration] = useState(0);
  useEffect(() => {
    const refresh = () => setGeneration((value) => value + 1);
    window.addEventListener(workspaceInviteEvent, refresh);
    return () => window.removeEventListener(workspaceInviteEvent, refresh);
  }, []);
  return <InvitationPreview key={generation} session={session} />;
}

function InvitationPreview({ session }: { session: Session }) {
  const [invite, setInvite] = useState(pendingWorkspaceInvite);
  const [preview, setPreview] = useState<z.infer<typeof invitationPreview>>();
  const [error, setError] = useState("");
  const [attempt, setAttempt] = useState(0);
  const [joining, setJoining] = useState(false);
  const [key] = useState(() => crypto.randomUUID());
  const navigate = useNavigate();
  const client = useQueryClient();
  const { user, revision } = session;
  useEffect(() => {
    if (!invite) return;
    clearWorkspaceInvite();
    const controller = new AbortController();
    const { workspace, invitation, token } = invite;
    void sendInvitation({ user, revision, workspace }, crypto.randomUUID(),
      { kind: "preview_invitation", invitation, token }, invitationPreview, controller.signal)
      .then((result) => { if (!controller.signal.aborted) setPreview(result); })
      .catch((reason) => { if (!controller.signal.aborted) setError(message(reason)); });
    return () => controller.abort();
  }, [invite, attempt, user, revision]);
  if (!invite) return null;
  const { workspace, invitation, token } = invite;
  async function join() {
    if (!preview) return;
    setJoining(true);
    try {
      if (!preview.current_role) {
        await sendInvitation({ ...session, workspace }, key, { kind: "accept_invitation", invitation, token }, done);
      }
      setInvite(null);
      void client.invalidateQueries({ queryKey: accountKey(session) });
      void navigate({ to: "/assistant/workspaces", search: { workspace } });
    } catch (reason) { setError(message(reason)); }
    finally { setJoining(false); }
  }
  return <section className="space-y-3 rounded-xl border border-hairline bg-overlay p-5">
    <h2 className="type-section-heading">{t("Workspace invitation")}</h2>
    {preview ? <>
      <p className="type-card-title">{preview.workspace_name}</p>
      <p className={caption}>{roleName(preview.current_role ?? preview.role)} · {expiry(preview.expires_at)}</p>
      {preview.current_role && <p className={caption}>{t("You’re already a member of this workspace.")}</p>}
    </> : !error && <p role="status" className={caption}>{t("Loading…")}</p>}
    {error && <p role="alert" className={caption}>{error}</p>}
    <div className="flex flex-wrap gap-2">
      {preview && <Button variant="primary" disabled={joining} onClick={() => void join()}>
        {preview.current_role ? t("Open workspace") : t("Join workspace")}
      </Button>}
      {error && !preview && <Button onClick={() => {setError(""); setAttempt(attempt + 1);}}>{t("Retry")}</Button>}
      <Button variant="ghost" disabled={joining} onClick={() => setInvite(null)}>{t("Dismiss")}</Button>
    </div>
  </section>;
}
