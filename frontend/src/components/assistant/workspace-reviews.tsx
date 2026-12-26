import { organizationAgentLabel } from "@/lib/assistant/workspace-labels";
import { useEffect, useState } from "react";
import { useInfiniteQuery, useMutation, useQuery } from "@tanstack/react-query";
import { z } from "zod";
import { Button } from "@/components/ui/button";
import { useFeature } from "@/hooks/use-feature-flag";
import { guard, type Session } from "@/hooks/use-assistant-workspaces";
import { translateUi as t } from "@/i18n/use-ui-translation";
import { assistantHttp, assistantJson } from "@/lib/assistant/assistant-http";
import { getAssistantIdentityRevision } from "@/lib/assistant/identity";
import { FEATURE_FLAG } from "@/lib/feature-flags";
import { useAuthStore } from "@/stores/auth-store";

const base = "/assistant/nyxagent/workspaces/reviews";
const summary = z.object({ id: z.string().min(1), workspace_id: z.string(), item: z.string(),
  belongs_to: z.string().optional(), agent: z.string(), agent_id: z.string(), organization_id: z.string() });
const listing = summary.extend({ workspace_name: z.string().optional(), item_title: z.string().optional() });
const page = z.object({ items: z.array(listing), partial: z.boolean().optional(), next: z.string().nullish() });
const operation = z.object({ name: z.string().min(1), arguments: z.record(z.string(), z.unknown()) });
const details = summary.extend({
  summary: z.string(), version: z.string().min(1),
  request: z.string().refine(text => {
    try { return operation.safeParse(JSON.parse(text)).success; } catch { return false; }
  }),
});

export function WorkspaceReviews() {
  const enabled = useFeature(FEATURE_FLAG.ASSISTANT_WORKSPACE_ORG_AGENTS);
  const user = useAuthStore(s => s.user?.id);
  const revision = getAssistantIdentityRevision();
  return enabled && user ? <Waiting key={user + revision} session={{ user, revision }} /> : null;
}

function Waiting({ session }: { session: Session }) {
  const [chosen, choose] = useState<string>();
  const [notice, announce] = useState("");
  const list = useInfiniteQuery({
    queryKey: ["workspace-reviews", session], initialPageParam: "",
    queryFn: async ({ pageParam, signal }) => page.parse(await assistantJson(base +
      (pageParam ? "?after=" + encodeURIComponent(pageParam) : ""), { signal, authorityGuard: guard(session), reportErrors: false })),
    getNextPageParam: p => p.next, retry: false, gcTime: 0,
  });
  const items = list.data?.pages.flatMap(p => p.items) ?? [];
  const partial = list.data?.pages.some(p => p.partial);
  const { hasNextPage, isFetching, isError, fetchNextPage } = list;
  useEffect(() => {
    if (!items.length && !partial && !isError && hasNextPage && !isFetching) void fetchNextPage();
  }, [items.length, partial, isError, hasNextPage, isFetching, fetchNextPage]);
  if (!notice && !items.length && !list.isError && !partial) return null;
  return <section className="mb-6 space-y-3 break-words rounded-xl border border-line bg-panel p-4">
    <h2 className="type-section-heading">{t("Workspace approvals")}</h2>
    {notice && <p role="status">{notice}</p>}
    {partial && <p role="status">{t("Some workspace requests couldn’t be checked. Try again.")}</p>}
    {(partial || list.isError) && <Button disabled={list.isFetching} onClick={() => void list.refetch()}>{t("Retry")}</Button>}
    {items.map(item =>
      <div key={item.id} className="space-y-2 border-t border-line pt-2">
        <p>{[item.belongs_to ? organizationAgentLabel(item.agent, item.belongs_to) : item.agent, item.workspace_name, item.item_title].filter(Boolean).join(" · ")}</p>
        <Button aria-expanded={chosen === item.id} onClick={() => {
          announce("");
          choose(chosen === item.id ? undefined : item.id);
        }}>{chosen === item.id ? t("Close") : t("Review full request")}</Button>
        {chosen === item.id && <Request item={item} session={session} done={message => {
          choose(undefined);
          announce(message);
          void list.refetch();
        }} />}
      </div>)}
    {list.hasNextPage && <Button disabled={list.isFetching} onClick={() => void list.fetchNextPage()}>{t("Load more")}</Button>}
  </section>;
}

function Request({ item, session, done }: { item: z.infer<typeof summary>; session: Session; done: (message: string) => void }) {
  const path = base + "/" + encodeURIComponent(item.id);
  const detail = useQuery({
    queryKey: ["workspace-review", session, item.id], gcTime: 0, retry: false,
    refetchOnWindowFocus: false, refetchOnReconnect: false,
    queryFn: async ({ signal }) => details.parse(await assistantJson(path, { signal, authorityGuard: guard(session), reportErrors: false })),
  });
  const decision = useMutation({
    retry: false, gcTime: 0, networkMode: "always",
    mutationFn: ({ version, allow }: { version: string; allow: boolean }) => assistantHttp(path,
      { method: "POST", authorityGuard: guard(session), reportErrors: false, body: { version, allow } }),
    onSuccess: (_, { allow }) => done(allow ? t("Request approved") : t("Request denied")),
    onError: () => done(t("The request may have changed. Review the current list before trying again.")),
  });
  const data = detail.data;
  if (detail.isPending) return <p role="status">{t("Loading…")}</p>;
  if (detail.isError || !data || data.id !== item.id || data.workspace_id !== item.workspace_id ||
    data.agent_id !== item.agent_id || data.organization_id !== item.organization_id || data.item !== item.item)
    return <Button onClick={() => done(t("The request may have changed. Review the current list before trying again."))}>{t("Refresh")}</Button>;
  return <>
    {data.belongs_to && <p><bdi>{organizationAgentLabel(data.agent, data.belongs_to)}</bdi></p>}
    <p className="whitespace-pre-wrap">{data.summary}</p>
    <pre tabIndex={0} className="max-h-80 overflow-auto whitespace-pre-wrap rounded-lg bg-overlay p-3 type-secondary [overflow-wrap:anywhere]">{data.request}</pre>
    <div className="flex flex-wrap gap-2">
      <Button disabled={decision.isPending} onClick={() => decision.mutate({ version: data.version, allow: false })}>{t("Deny")}</Button>
      <Button variant="primary" disabled={decision.isPending} onClick={() => decision.mutate({ version: data.version, allow: true })}>{t("Allow")}</Button>
    </div>
  </>;
}
