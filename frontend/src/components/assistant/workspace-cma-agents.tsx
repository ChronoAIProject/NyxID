import { useState } from "react";
import { useInfiniteQuery, useMutation } from "@tanstack/react-query";
import { z } from "zod";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle, DialogTrigger } from "@/components/ui/dialog";
import { useAppForm } from "@/components/ui/form";
import { Label } from "@/components/ui/label";
import { NativeSelect } from "@/components/ui/native-select";
import { accountKey, guard, type Board } from "@/hooks/use-assistant-workspaces";
import { useFeature } from "@/hooks/use-feature-flag";
import { translateUi as t } from "@/i18n/use-ui-translation";
import { ApiError } from "@/lib/api-error";
import { assistantJson } from "@/lib/assistant/assistant-http";
import { FEATURE_FLAG } from "@/lib/feature-flags";
import { getFormattingLocale } from "@/lib/formatting-locale";

const path = "/assistant/nyxagent/workspaces/cma-agents";
const date = z.string().datetime({ offset: true });
const grant = z.object({
  state: z.enum(["active", "ended"]), expires_at: date,
  daily_limit: z.number().nullable(), total_limit: z.number().nullable(),
  used_today: z.number(), used_total: z.number(), resets_at: date,
  end: z.object({
    reason: z.enum(["expired", "revoked", "share_changed", "exhausted"]),
    phase: z.enum(["stopping", "done"]),
  }).nullable(),
});
const result = z.object({
  share: z.object({ state: z.enum(["active", "cancelled", "closed"]) }).nullable(),
  grant: grant.nullable(),
});
const row = result.extend({
  agent: z.string().max(256), name: z.string().max(256), review: z.string().length(64),
  preset: z.enum(["guarded", "autonomous"]).nullable(),
  renewable: z.boolean(), replaced: z.boolean().optional(),
  registration: z.object({
    name: z.string().max(256), state: z.string(), enabled: z.boolean(),
    may_start: z.object({ allowed: z.boolean(), obstacles: z.array(z.string()) }).nullable(),
  }).nullable(),
});
const page = z.object({ items: z.array(row).max(8), next_cursor: z.string().nullable(), now: date });
type Agent = z.infer<typeof row>;
type Action = "link" | "renew" | "stop" | "unlink";
type Props = { board: Board; name: string; stopped: boolean };

function when(time: string) {
  return new Date(time).toLocaleString(getFormattingLocale(), { dateStyle: "medium", timeStyle: "short" });
}

function renewalNotice(grant: NonNullable<Agent["grant"]>) {
  return t("Permission ends {{date}}. You can renew after it ends or after you choose Stop taking work. Stopping interrupts ongoing work.", { date: when(grant.expires_at) });
}

function status({ grant, share, registration, replaced }: Agent) {
  if (grant?.end?.phase === "stopping") return t("Being stopped");
  if (replaced) return t("Replaced by another agent in this workspace.");
  if (share?.state === "closed") return t("This agent can’t be linked to this workspace again. Choose another agent.");
  if (share?.state !== "active") return t("Not linked");
  if (grant?.end) {
    switch (grant.end.reason) {
      case "expired": return t("Ended · Permission expired");
      case "revoked": return t("Ended · Permission withdrawn");
      case "share_changed": return t("Ended · Link changed");
      case "exhausted": return t("Ended · Start limit reached");
    }
  }
  if (!registration) return t("Linked, waiting for CMA");
  const decision = registration.may_start;
  const obstacles = decision?.obstacles ?? [];
  if (registration.state === "paused" || obstacles.includes("paused")) return t("Linked but can’t take work yet");
  if (!registration.enabled || registration.state !== "active" || decision?.allowed === false)
    return t("The workspace doesn’t allow this agent to take work.");
  if (!decision || !grant || grant.state !== "active" || !grant.daily_limit || !grant.total_limit)
    return t("Linked but can’t take work yet");
  if (grant.used_today >= grant.daily_limit) return t("Daily limit reached. Resets {{date}}.", { date: when(grant.resets_at) });
  if (grant.used_total >= grant.total_limit) return t("No starts left");
  if (obstacles.includes("disconnected")) return t("Waiting for a workspace connection.");
  if (obstacles.includes("offline")) return t("The agent is offline. Work will wait.");
  if (obstacles.length) return t("Linked but can’t take work yet");
  return t("May start work until {{date}}", { date: when(grant.expires_at) });
}

function feedback(error: unknown) {
  if (error instanceof ApiError) {
    if (error.errorResponse.error === "cma_not_available" || error.status === 404) return t("Linking CMA agents isn’t available yet.");
    if (error.errorResponse.error === "cma_replaced") return t("Replaced by another agent in this workspace.");
    if (error.errorResponse.error === "workspace_stopped") return t("This workspace is stopped.");
    if (error.status === 403) return t("You don’t have access to this workspace or action.");
    if (error.status === 412) return t("The agent or its permission changed. Refresh and check again.");
    if (error.errorResponse.error === "cma_refused") return t("CMA couldn’t complete the request. Try again later.");
  }
  return t("Couldn’t confirm the status with CMA. Refresh before trying again.");
}

function actions() {
  return { link: t("Link agent"), renew: t("Renew"), stop: t("Stop taking work"), unlink: t("Unlink") };
}

function Review({ agent, now, action, send, pending, back }: {
  agent: Agent; now: string; action: Action; send: (body: object) => void; pending: boolean; back: () => void;
}) {
  const { register, watch, setValue, handleSubmit } = useAppForm({ defaultValues: { days: "30", accept: false } });
  const giving = action === "link" || action === "renew";
  const expires = new Date(Date.parse(now) + Number(watch("days")) * 86_400_000).toISOString();
  return <form className="space-y-4 type-body" onSubmit={handleSubmit(({ accept }) => {
    if (pending || (giving && (!accept || !agent.preset))) return;
    send({ agent: agent.agent, review: agent.review, action: action === "link" && agent.grant ? "renew" : action,
      ...(giving && { preset: agent.preset, expires_at: expires }) });
  })}>
    <p className="type-secondary-emphasis [overflow-wrap:anywhere]"><bdi>{agent.name}</bdi></p>
    {giving ? <>
        <div className="space-y-1">
          <p>{agent.preset === "guarded" ? t("Guarded · Starts read-only and asks when an action needs more.")
            : agent.preset === "autonomous" ? t("Full access · Never asks.") : t("CMA hasn’t reported this agent’s rules.")}</p>
          <p className="type-secondary text-text-secondary">{t("Change these rules in the agent’s settings in CMA. Auto and Ask every time aren’t available for CMA agents.")}</p>
        </div>
        <p>{t("Only you can give this agent work.")}</p>
        <Label className="block space-y-1">
          <span>{t("Permission lasts for")}</span>
          <NativeSelect {...register("days")}>
            <option value="30">{t("30 days")}</option>
            <option value="14">{t("14 days")}</option>
            <option value="7">{t("7 days")}</option>
            <option value="1">{t("1 day")}</option>
          </NativeSelect>
        </Label>
        <p>{t("Permission ends {{date}}.", { date: when(expires) })}</p>
        <div className="space-y-2 rounded-xl border border-line p-3">
          <p>{t("Earlier chats with this agent can influence its work. Later chats can see it. Consider using a separate agent.")}</p>
          <p>{t("People in this workspace can read the agent’s final answers.")}</p>
        </div>
        <Label className="flex items-start gap-2">
          <Checkbox disabled={!agent.preset || pending} checked={watch("accept")}
            onCheckedChange={value => setValue("accept", value === true)} />
          <span>{t("Use these rules in this workspace.")}</span>
        </Label>
      </> : <p>{action === "unlink" ? t("Unlinking stops current work and removes this agent from the workspace.")
        : t("This stops current work. The agent stays linked until you unlink it.")}</p>}
    <div className="flex flex-wrap justify-end gap-2">
      <Button type="button" variant="secondary" disabled={pending} onClick={back}>{t("Back")}</Button>
      <Button type="submit" variant={giving ? "primary" : "destructive"} disabled={pending || (giving && (!agent.preset || !watch("accept")))}>{actions()[action]}</Button>
    </div>
  </form>;
}

function Inventory({ board, stopped }: Props) {
  const [choice, choose] = useState<{ agent: Agent; action: Action; now: string }>();
  const authorityGuard = guard(board);
  const query = useInfiniteQuery({
    queryKey: [...accountKey(board), board.workspace, "cma-agents"],
    initialPageParam: undefined as string | undefined,
    gcTime: 0, retry: false, refetchOnWindowFocus: false, refetchOnReconnect: false,
    queryFn: async ({ signal, pageParam }) => {
      const params = new URLSearchParams({ workspace: board.workspace });
      if (pageParam) params.set("cursor", pageParam);
      const data = await assistantJson(path + "?" + params, { signal, authorityGuard, reportErrors: false });
      return page.parse(data);
    },
    getNextPageParam: (last, _pages, _current, previous) =>
      last.next_cursor && !previous.includes(last.next_cursor) ? last.next_cursor : undefined,
  });
  const change = useMutation({
    retry: false, gcTime: 0,
    mutationFn: async (body: object) => result.parse(await assistantJson(path, {
      method: "POST", authorityGuard, reportErrors: false, body: { workspace: board.workspace, ...body },
    })),
    onSuccess: async () => { choose(undefined); await query.refetch(); },
  });
  const error = change.error ?? query.error;
  const refresh = () => { change.reset(); choose(undefined); void query.refetch(); };
  if (error) return <div role="alert" className="space-y-3">
    <p>{feedback(error)}</p><Button variant="secondary" onClick={refresh}>{t("Refresh")}</Button>
  </div>;
  if (query.isPending || change.isPending || (query.isFetching && !query.isFetchingNextPage))
    return <p role="status">{t("Loading…")}</p>;
  if (choice) return <Review {...choice} pending={change.isPending} back={() => choose(undefined)} send={change.mutate} />;
  return <div className="space-y-4">
    {query.data?.pages.map(({ items, now }) => items.map(agent => {
      const { share, grant } = agent;
      const linked = share?.state === "active";
      const active = grant?.state === "active";
      const controls: Action[] = [];
      if (!agent.replaced && share?.state !== "closed" && grant?.end?.phase !== "stopping") {
        if (!stopped && (!grant || agent.renewable)) controls.push(linked && grant ? "renew" : "link");
        if (active) controls.push("stop");
        if (linked) controls.push("unlink");
      }
      return <section className="space-y-2 border-b border-hairline pb-4" key={agent.agent}>
        <h3 className="type-secondary-emphasis [overflow-wrap:anywhere]"><bdi>{agent.name}</bdi></h3>
        {linked && agent.registration && agent.registration.name !== agent.name && <p className="type-secondary text-text-secondary [overflow-wrap:anywhere]">
          {t("Name in this workspace")} · <bdi>{agent.registration.name}</bdi>
        </p>}
        <p className="type-body">{status(agent)}</p>
        {linked && grant && <div className="type-secondary text-text-secondary">
          {active && !agent.renewable &&
            <p>{renewalNotice(grant)}</p>}
          {grant.daily_limit !== null && <p>{t("{{used}} of {{limit}} starts used today", { used: grant.used_today, limit: grant.daily_limit })}</p>}
        </div>}
        <div className="flex flex-wrap gap-2">
          {controls.map(action => <Button key={action} variant={action === "link" ? "default" : "secondary"} size="sm"
            onClick={() => choose({ agent, action, now })}>{actions()[action]}</Button>)}
        </div>
      </section>;
    }))}
    {!query.data?.pages.some(p => p.items.length) && <p>{t("No CMA agents found.")}</p>}
    <div className="flex flex-wrap gap-2">
      {query.hasNextPage && <Button variant="secondary" disabled={query.isFetchingNextPage} onClick={() => void query.fetchNextPage()}>{t("Load more")}</Button>}
      <Button variant="secondary" onClick={refresh}>{t("Refresh")}</Button>
    </div>
  </div>;
}

export function WorkspaceCmaAgents(props: Props) {
  const enabled = useFeature(FEATURE_FLAG.ASSISTANT_WORKSPACE_CMA_AGENTS);
  const [open, setOpen] = useState(false);
  if (!enabled) return null;
  return <Dialog open={open} onOpenChange={setOpen}>
    <DialogTrigger asChild><Button className="mb-3" variant="secondary" size="sm">{t("CMA agent")}</Button></DialogTrigger>
    <DialogContent>
      <DialogHeader>
        <DialogTitle>{t("CMA agent")}</DialogTitle>
        <DialogDescription className="[overflow-wrap:anywhere]"><bdi>{props.name}</bdi></DialogDescription>
      </DialogHeader>
      {open && <Inventory {...props} />}
    </DialogContent>
  </Dialog>;
}
