import { useEffect, useRef, useState } from "react";
import { useQuery, useMutation, useQueryClient } from "@tanstack/react-query";
import { z } from "zod";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { useAppForm } from "@/components/ui/form";
import { Label } from "@/components/ui/label";
import { api, apiClient } from "@/lib/api-client";
import { translateUi as t } from "@/i18n/use-ui-translation";
import { memberId, workspaceId } from "@/schemas/assistant_workspaces";
import { getAuthRevision } from "@/lib/auth-revision";
import { formatDateTime } from "@/lib/utils";
import { MissingRole, OwnerInput } from "@/components/shared/workspace-erasure-fields";
import { review, type RecordView } from "@/components/shared/workspace-account-deletion";

// Each step runs under the same interactive sign-in. Stop on navigation,
// sign-out or account switch, including during the delay between polls.
function useOperatorSteps() {
  const current = useRef<AbortController | undefined>(undefined);
  const revision = getAuthRevision();
  useEffect(() => () => current.current?.abort(), []);
  return () => {
    current.current?.abort();
    const controller = new AbortController();
    current.current = controller;
    return (body: unknown) => apiClient(endpoint, {
      method: "POST", body, signal: AbortSignal.any([controller.signal, AbortSignal.timeout(24000)]),
      authorityGuard: () => {
        controller.signal.throwIfAborted();
        if (revision !== getAuthRevision()) throw new Error("Session changed");
      },
    });
  };
}

const endpoint = "/admin/workspace-erasures";
const row = z.object({
  subject: z.string(), id: z.string(), deadline: z.number(), state: z.enum(["open", "check_needed"]),
  notice_open: z.boolean(), notice_due: z.boolean(), waiting: z.boolean(), choices: z.array(z.object({
    workspace: workspaceId, member: memberId, choice: z.enum(["archive", "decide", "erase", "leave", "handover"]),
    new_owner: z.string().nullish(), confirmed: z.boolean(),
  })),
});
const list = z.object({
  now: z.number(), notice_unchecked: z.string().nullable(), items: z.array(row), unchecked: z.number(), cannot_check: z.number(), oldest: z.number().nullable(), more: z.boolean(),
});
const outcome = review.extend({ closed: z.boolean().optional(), waiting: z.boolean().optional(), refused: z.boolean().optional() });
const day = 86400000;
type Row = z.infer<typeof row>;

function Erase({ data, done, actor }: { data: Row; actor: string; done: () => void }) {
  const form = useAppForm<{ owners: Record<string, string>; whole: boolean }>({ defaultValues: { owners: {}, whole: false } });
  const start = useOperatorSteps();
  const preview = useQuery({
    queryKey: ["admin", "workspace-erasures", "review", actor, data.id], retry: false, gcTime: 0, refetchOnWindowFocus: false,
    queryFn: async () => review.parse(await api.post(endpoint, { action: "preview", subject: data.subject })),
  });
  const erase = useMutation({
    retry: false, gcTime: 0,
    mutationFn: async ({ reviewed, ...values }: { reviewed: RecordView[]; owners: Record<string, string>; whole: string[] }) => {
      const post = start();
      const send = async (body: unknown) => outcome.parse(await post(body));
      // Each step handles at most eight records. Poll the saved operations
      // before starting another batch of the same reviewed choices.
      let batch = reviewed;
      for (;;) {
        let result = await send({ action: "erase", id: data.id, ...values });
        for (let n = 1; result.waiting && !result.refused; n++) {
          await new Promise(resolve => setTimeout(resolve, Math.min(n, 5) * 1000));
          result = await send({ action: "continue", id: data.id });
        }
        if (result.closed || result.partial || result.refused || !result.items.length ||
            batch.length - result.items.length < 8) return result;
        const seen = new Map(batch.map(m => [m.member_id, m]));
        if (result.items.some(m => {
          const old = seen.get(m.member_id);
          return !old || old.workspace_id !== m.workspace_id || old.needs !== m.needs || old.active !== m.active;
        })) return result;
        batch = result.items;
      }
    },
    onSuccess: result => {
      form.reset();
      if (result.closed) done();
    },
  });
  const active = erase.data ?? preview.data;
  const draft = form.watch();
  if (preview.isPending) return <p role="status">{t("Checking workspaces…")}</p>;
  if (active?.missing_role !== undefined) return <MissingRole role={active.missing_role} />;
  if (preview.isError || !active || active.partial) return <p role="alert">{t("Workspaces is unavailable. The request stays open.")}</p>;
  const whole = active.items.filter(m => m.needs === "whole_workspace" &&
    !data.choices.some(c => c.member === m.member_id && c.workspace === m.workspace_id && c.confirmed && c.choice === "erase"));
  const owners = Object.fromEntries(active.items.flatMap(m => {
    const id = draft.owners[m.member_id];
    return m.needs === "new_owner" && id && z.uuid().safeParse(id).success ? [[m.member_id, id]] : [];
  }));
  const invalid = Object.values(draft.owners).some(v => v && !z.uuid().safeParse(v).success);
  return <form className="space-y-3 type-body [overflow-wrap:anywhere]" onSubmit={form.handleSubmit(() => {
    if (!invalid && !erase.isPending) erase.mutate({ reviewed: active.items, owners, whole: draft.whole ? whole.map(m => m.member_id) : [] });
  })}>
    <p>{t("Deleted account")} · <bdi>{data.subject}</bdi></p>
    {active.items.map(m => {
      const saved = data.choices.find(c => c.member === m.member_id && c.workspace === m.workspace_id);
      return <div className="space-y-1 border-t border-hairline pt-2" key={m.member_id}>
        {m.needs !== "new_owner" && <bdi>{m.workspace_id}</bdi>}
        {saved?.choice === "archive" && <p>{t("The person chose to archive this workspace for everyone.")}</p>}
        {saved?.new_owner && <p>{saved.confirmed ? t("Chosen successor") : t("Unverified choice")} · <bdi>{saved.new_owner}</bdi></p>}
        {m.needs === "removal" ? <p>{t("An owner of this workspace has to remove this person.")}</p>
          : m.needs === "new_owner" ? <OwnerInput row={m} value={draft.owners[m.member_id] ?? ""}
            change={id => form.setValue("owners", { ...draft.owners, [m.member_id]: id })} />
          : m.needs === "whole_workspace" ? <p>{t("The entire workspace and its work will be erased.")}</p>
          : m.needs || m.active ? <p>{t("Check needed")}</p> : <p>{t("Erase the former member’s record.")}</p>}
      </div>;
    })}
    {whole.length > 0 && <Label className="flex items-start gap-2">
      <input type="checkbox" {...form.register("whole")} />
      {t("I confirm erasure of the listed workspaces without another active member ({{total}}).", { total: whole.length })}
    </Label>}
    {erase.isError && <p role="alert">{t("Workspaces is unavailable. The request stays open.")}</p>}
    {erase.data?.refused && <p role="alert">{t("Workspaces refused the change. Check the member and their sign-in access.")}</p>}
    {erase.isPending && <p role="status">{t("Checking erasure progress…")}</p>}
    {!erase.isPending && (erase.data?.waiting ?? data.waiting) && <p role="status">{t("Erasure is in progress. Check again to confirm completion.")}</p>}
    <Button variant="destructive" type="submit" disabled={invalid || erase.isPending || (!!whole.length && !draft.whole)}>
      {t("Erase in workspaces")}
    </Button>
  </form>;
}

export function WorkspaceErasures({ actor }: { actor: string }) {
  const client = useQueryClient();
  const [after, page] = useState<string>();
  const [selected, choose] = useState<Row>();
  const key = ["admin", "workspace-erasures", actor] as const;
  const queue = useQuery({
    queryKey: [...key, after], retry: false, gcTime: 0,
    queryFn: async () => list.parse(await api.get(after ? endpoint + "?after=" + encodeURIComponent(after) : endpoint)),
  });
  const refresh = () => { page(undefined); void client.invalidateQueries({ queryKey: key }); };
  const start = useOperatorSteps();
  const check = useMutation({
    retry: false, gcTime: 0,
    mutationFn: async (count: number) => {
      const send = start();
      const step = z.object({ checked: z.number().int().min(0).max(8).optional(), missing_role: z.string().optional() });
      for (let remaining = count; remaining > 0;) {
        const result = step.parse(await send({ action: "check" }));
        if (!result.checked || result.missing_role !== undefined) return result;
        remaining -= result.checked;
        if (remaining > 0) await client.invalidateQueries({ queryKey: key });
      }
      return undefined;
    },
    onSettled: refresh,
  });
  const acknowledge = useMutation({
    retry: false,
    mutationFn: (values: { id: string; notice: "opened" | "due" | "unchecked" }) =>
      api.post(endpoint, { action: "acknowledge", ...values }),
    onSuccess: () => client.invalidateQueries({ queryKey: key }),
  });
  const notice = (id: string, kind: "opened" | "due" | "unchecked", message: string) =>
    <div role="status" className="flex flex-wrap items-center gap-1">
      <span className={kind === "opened" ? "type-body-strong" : "text-warning"}>{message}</span>
      <Button variant="ghost" disabled={acknowledge.isPending}
        onClick={() => acknowledge.mutate({ id, notice: kind })}>{t("Mark as read")}</Button>
    </div>;
  const data = queue.data;
  if (queue.isError) return <p role="alert">{t("Couldn’t load workspace erasure requests.")}</p>;
  if (!data || (!after && !data.items.length && !data.unchecked && !data.cannot_check)) return null;
  const age = data.oldest === null ? 0 : Math.max(0, Math.floor((data.now - data.oldest) / day));
  return <section className="space-y-3 rounded-xl border border-line p-4 type-body [overflow-wrap:anywhere]">
    <h2 className="type-section-heading">{t("Workspace erasure requests")}</h2>
    {data.unchecked > 0 && <div className="space-y-1">
      <p>{t("{{total}} deleted accounts not checked yet", { total: data.unchecked })}</p>
      <p>{t("Days since the oldest deletion: {{days}}", { days: age })}</p>
      {data.notice_unchecked && notice(data.notice_unchecked, "unchecked", t("The oldest unchecked account has seven days or less left."))}
      <Button disabled={check.isPending} onClick={() => check.mutate(data.unchecked)}>{t("Check deleted accounts")}</Button>
    </div>}
    {acknowledge.isError && <p role="alert">{t("Couldn’t mark this notice as read.")}</p>}
    {check.data?.missing_role !== undefined && <MissingRole role={check.data.missing_role} />}
    {check.isError && <p role="alert">{t("Workspaces is unavailable. Your progress is saved.")}</p>}
    {data.cannot_check > 0 && <p>{t("{{total}} accounts cannot be checked because their IDs are missing.", { total: data.cannot_check })}</p>}
    {data.items.map(item => <div key={item.id} className="flex flex-wrap items-center justify-between gap-2 border-t border-hairline pt-2">
      <div className="min-w-0">
        <p>{item.state === "check_needed" ? t("Check needed") : t("Workspace erasure requested")} · <bdi>{item.subject}</bdi></p>
        <p>{t("Due by {{date}}", { date: formatDateTime(new Date(item.deadline).toISOString()) })}</p>
        {item.notice_open && notice(item.id, "opened", t("New workspace erasure request"))}
        {item.notice_due && notice(item.id, "due", t("Seven days or less left to erase workspace records."))}
      </div>
      <Button onClick={() => choose(item)}>{t("Erase in workspaces")}</Button>
    </div>)}
    {after && <Button variant="ghost" onClick={() => page(undefined)}>{t("Back")}</Button>}
    {data.more && <Button onClick={() => page(data.items.at(-1)?.id)}>{t("Next")}</Button>}
    <Dialog open={!!selected} onOpenChange={open => { if (!open) { choose(undefined); refresh(); } }}>
      <DialogContent aria-describedby={undefined}>
        <DialogHeader><DialogTitle>{t("Erase in workspaces")}</DialogTitle></DialogHeader>
        {selected && <Erase key={selected.id} data={selected} actor={actor} done={() => { choose(undefined); refresh(); }} />}
      </DialogContent>
    </Dialog>
  </section>;
}
