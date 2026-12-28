import { WorkspaceArchiveEffects } from "@/components/shared/workspace-archive-effects";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { z } from "zod";
import { MissingRole, OwnerInput } from "./workspace-erasure-fields";
import { Label } from "@/components/ui/label";
import { NativeSelect } from "@/components/ui/native-select";
import { useAppForm } from "@/components/ui/form";
import { translateUi as t } from "@/i18n/use-ui-translation";
import { api, apiClient } from "@/lib/api-client";
import { memberId, workspaceId } from "@/schemas/assistant_workspaces";
import { FEATURE_FLAG, userHasFeature } from "@/lib/feature-flags";
import { usePublicConfig } from "@/hooks/use-public-config";
import { useAuthStore } from "@/stores/auth-store";

const option = z.object({ id: memberId, name: z.string() });
const place = z.object({
  workspace: workspaceId, member: memberId, name: z.string(), review: z.string(),
  group: z.enum(["leave", "handover", "alone"]),
  candidates: z.array(option), archive: z.boolean(),
});
const plan = z.object({ items: z.array(place), partial: z.boolean() });
type Place = z.infer<typeof place>;
type Draft = { choices: Record<string, string>; confirmed: boolean };

function selected(row: Place, draft: Draft) {
  return row.group === "leave" && row.candidates.length === 1
    ? row.candidates[0]!.id : draft.choices[row.review] ?? "";
}

export function useWorkspaceDeletion(open: boolean) {
  const client = useQueryClient();
  const user = useAuthStore(s => s.user);
  const eligible = !!user && userHasFeature(user, FEATURE_FLAG.ASSISTANT_WORKSPACES);
  const config = usePublicConfig({ enabled: eligible && open });
  const enabled = eligible && config.data?.workspace_erasure_enabled === true;
  const form = useAppForm<Draft>({ defaultValues: { choices: {}, confirmed: false } });
  const query = useQuery({
    queryKey: ["workspace-deletion", user?.id], enabled: open && enabled, gcTime: 0, staleTime: Infinity,
    retry: false, refetchOnWindowFocus: false, refetchOnReconnect: false,
    queryFn: async ({ signal }) => plan.parse(await api.get("/users/me/workspaces", { signal: AbortSignal.any([signal, AbortSignal.timeout(12000)]) })),
  });
  const draft = form.watch();
  const items = query.data?.items ?? [];
  const label = (p: Place) => items.some(other => other.workspace !== p.workspace && other.name.trim() === p.name.trim())
    ? `${p.name} · ${p.workspace}` : p.name;
  const alone = items.filter(p => p.group === "alone");
  const missing = items.some(p => p.group !== "alone" && (p.group === "handover" || p.candidates.length > 1) && !selected(p, draft));
  const partial = query.isError || query.data?.partial === true;
  const body = enabled && (items.length || partial) ? { workspaces: {
    partial,
    choices: items.map(p => {
      const id = selected(p, draft);
      const choice = p.group === "alone" ? "erase" : id === "archive" || id === "decide" ? id : p.group;
      return { workspace: p.workspace, member: p.member, review: p.review, choice,
        new_owner: p.candidates.some(o => o.id === id) ? id : undefined };
    }),
  } } : undefined;
  const busy = (eligible && open && config.isLoading) || (enabled && query.isPending);
  const group = (kind: Place["group"], title: string) => {
    const rows = items.filter(p => p.group === kind);
    if (!rows.length) return null;
    return <div className="space-y-2">
      <h4 className="type-body-strong">{title}</h4>
      {rows.map(p => <div key={p.workspace} className="min-w-0 space-y-1">
        <bdi>{label(p)}</bdi>
        {kind === "leave" && p.candidates.length === 1 && <> · {t("New owner")} <bdi>{p.candidates[0]!.name}</bdi></>}
        {(kind === "handover" || p.candidates.length > 1) && <NativeSelect aria-label={label(p)}
          value={selected(p, draft)} onChange={event => form.setValue("choices", { ...draft.choices, [p.review]: event.target.value })}>
          <option value="" disabled>{t("Choose what happens")}</option>
          {p.candidates.map(m => <option key={m.id} value={m.id}>{t("New owner")} · {m.name}
            {p.candidates.some(other => other.id !== m.id && other.name.trim() === m.name.trim()) ? ` · ${m.id}` : ""}</option>)}
          {p.archive && <option value="archive">{t("Archive it for everyone")}</option>}
          {kind === "handover" && <option value="decide">{t("Let NyxID’s administrators choose")}</option>}
        </NativeSelect>}
      </div>)}
    </div>;
  };
  const content = busy ? <p role="status">{t("Checking your workspaces…")}</p>
    : body && <section className="space-y-3 type-body [overflow-wrap:anywhere]">
      <h3 className="type-section-heading">{t("Workspaces")}</h3>
      {partial && <p role="status">{t("We couldn’t check every workspace. NyxID administrators will check the rest. You can still delete your account.")}</p>}
      {group("leave", t("You will leave"))}
      {group("handover", t("You’re the last owner"))}
      {items.some(p => p.candidates.length) && <p>{t("If a workspace belongs to you, its agents stop until the new owner turns them on and takes over their costs.")}</p>}
      {items.some(p => selected(p, draft) === "archive") && <>
        <p>{t("Archiving is reversible.")}</p>
        <WorkspaceArchiveEffects t={t} />
      </>}
      {group("alone", t("Each of these workspaces and all its work will be deleted with your account."))}
      {alone.length > 0 && <Label className="flex items-start gap-2">
        <input type="checkbox" {...form.register("confirmed")} />
        {t("I confirm deletion of all listed workspaces where I’m alone ({{total}}).", { total: alone.length })}
      </Label>}
      {items.some(p => p.group !== "alone") && <p>{t("Leaving, handing over or archiving a workspace still takes effect if account deletion fails.")}</p>}
    </section>;
  return { content, body, blocked: busy || (enabled && (missing || (!!alone.length && !draft.confirmed))), reset: () => {
    form.reset();
    client.removeQueries({ queryKey: ["workspace-deletion", user?.id] });
  } };
}

const record = z.object({
  workspace_id: workspaceId, member_id: memberId, active: z.boolean(),
  needs: z.enum(["removal", "new_owner", "whole_workspace", "unknown"]).nullish(),
});
export const review = z.object({
  items: z.array(record), partial: z.boolean(), missing_role: z.string().optional(),
  unavailable: z.boolean().optional(),
});
export type RecordView = z.infer<typeof record>;

export function useAdminWorkspaceDeletion(open: boolean, subject: string) {
  const client = useQueryClient();
  const actor = useAuthStore(s => s.user?.id);
  const config = usePublicConfig({ enabled: open });
  const enabled = config.data?.workspace_erasure_enabled === true;
  const checkingConfig = open && config.isLoading;
  const form = useAppForm<{ choices: Record<string, string> }>({ defaultValues: { choices: {} } });
  const choices = form.watch("choices");
  const query = useQuery({
    queryKey: ["admin", "workspace-review", actor, subject],
    enabled: open && enabled, gcTime: 0, staleTime: Infinity, retry: false, refetchOnWindowFocus: false,
    queryFn: async ({ signal }) => review.parse(await apiClient("/admin/workspace-erasures", {
      method: "POST", body: { action: "preview", subject }, signal: AbortSignal.any([signal, AbortSignal.timeout(12000)]),
    })),
  });
  const result = query.data;
  const owners = result?.items.filter(m => m.needs === "new_owner") ?? [];
  const partial = !result || result.partial;
  const body = { workspaces: {
    partial, choices: owners.flatMap(row => {
      const id = choices[row.member_id];
      return id && z.uuid().safeParse(id).success
        ? [{ workspace: row.workspace_id, member: row.member_id, choice: "decide", new_owner: id }] : [];
    }), evidence: !!result?.items.length,
  } };
  const content = query.isPending ? <p role="status">{t("Checking workspaces…")}</p>
    : (!!result?.items.length || partial) && <section className="space-y-2 type-body [overflow-wrap:anywhere]">
      <h3 className="type-section-heading">{t("Workspaces")}</h3>
      {result?.missing_role !== undefined && <MissingRole role={result.missing_role} />}
      {partial && <p>{t("You can still delete this account. Workspaces will need a separate check.")}</p>}
      {owners.map(row => <OwnerInput key={row.member_id} row={row} value={choices[row.member_id] ?? ""}
        change={id => form.setValue("choices", { ...choices, [row.member_id]: id })} />)}
      {result?.items.filter(m => m.needs !== "new_owner").map(m => <div key={m.member_id}>
        <bdi>{m.workspace_id}</bdi> · {m.needs === "removal" ? t("An owner of this workspace has to remove this person.")
          : m.needs === "whole_workspace" ? t("Nobody else is active. The whole workspace needs review.")
          : m.needs || m.active ? t("Check needed") : t("Erase the former member’s record.")}
      </div>)}
      <p>{t("Review and finish this cleanup in User Management after deletion.")}</p>
    </section>;
  return {
    content: checkingConfig || enabled ? content : null,
    body: enabled ? body : undefined,
    blocked: checkingConfig || (enabled && (query.isPending || owners.some(row =>
      choices[row.member_id] && !z.uuid().safeParse(choices[row.member_id]).success))),
    reset: () => { form.reset(); client.removeQueries({ queryKey: ["admin", "workspace-review", actor, subject] }); },
  };
}
