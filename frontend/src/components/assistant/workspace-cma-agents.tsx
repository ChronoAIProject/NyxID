import { workspaceRead } from "@/hooks/workspace-read";
import { useState, type ComponentProps } from "react";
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
import { assistantJson } from "@/lib/assistant/assistant-http";
import { restorePanelFocus } from "@/lib/assistant/panel-focus";
import { FEATURE_FLAG } from "@/lib/feature-flags";
import { CmaTerms } from "./workspace-cma-agent-terms";
import { useCreation } from "./workspace-cma-creation";
import { NewCmaAgent } from "./workspace-cma-agent-form";
import { date, result, actions, connectionNotice, feedback, when, knownLink, ending } from "./workspace-cma-link";

export { CmaTerms };

const path = "/assistant/nyxagent/workspaces/cma-agents";
const row = result.extend({
  agent: z.string().max(256), name: z.string().max(256), review: z.string().length(64),
  preset: z.enum(["guarded", "autonomous"]).nullable(),
  renewable: z.boolean(), replaced: z.boolean().optional(), deleted: z.boolean().optional(),
  registration: z.object({
    name: z.string().max(256), state: z.string(), enabled: z.boolean(),
    may_start: z.object({ allowed: z.boolean(), obstacles: z.array(z.string()) }).nullable(),
  }).nullable(),
});
const page = z.object({
  items: z.array(row).max(8), next_cursor: z.string().nullable(), now: date, connection: z.string().nullish(),
});
const connected = z.object({ ok: z.literal(true) });
type Agent = z.infer<typeof row>;
type Action = "link" | "renew" | "stop" | "unlink";
type Props = { board: Board; name: string; stopped: boolean; hideTrigger?: boolean };
// A page that moves its button keeps the dialog in one place and opens it from there.
type Control = { open: boolean; onOpenChange: (open: boolean) => void };

function renewalNotice(grant: NonNullable<Agent["grant"]>) {
  return t("Permission ends {{date}}. You can renew after it ends or after you choose Stop taking work. Stopping interrupts ongoing work.", { date: when(grant.expires_at) });
}

function status(agent: Agent) {
  const { grant, share, registration, replaced } = agent;
  if (!knownLink(agent)) return t("Unavailable");
  if (grant?.end?.phase === "stopping") return t("Being stopped");
  if (agent.deleted) return t("This agent was deleted in CMA. Unlink it to remove it from this workspace.");
  const reason = ending(agent);
  if (reason) return reason;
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
  if (obstacles.includes("offline")) return t("The agent is offline. Unclaimed work may be reassigned or need a decision.");
  if (obstacles.length) return t("Linked but can’t take work yet");
  return t("May start work until {{date}}", { date: when(grant.expires_at) });
}

function Review({ agent, now, action, send, pending, back, connects }: {
  connects: boolean;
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
        <CmaTerms preset={agent.preset} connects={connects} />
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
        <Label className="flex items-start gap-2">
          <Checkbox disabled={!agent.preset || pending} checked={watch("accept")}
            onCheckedChange={value => setValue("accept", value === true)} />
          <span>{t("Use these rules in this workspace.")}</span>
        </Label>
      </> : <p>{action === "unlink" ? t("Unlinking stops current work and removes the link to this workspace. The agent stays in CMA.")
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
      const data = await workspaceRead(() => assistantJson(path + "?" + params, { signal, authorityGuard, reportErrors: false }), signal);
      return page.parse(data);
    },
    getNextPageParam: (last, _pages, _current, previous) =>
      last.next_cursor && !previous.includes(last.next_cursor) ? last.next_cursor : undefined,
  });
  const change = useMutation({
    retry: false, gcTime: 0,
    mutationFn: async (body: object) => {
      const response = await assistantJson(path, {
        method: "POST", authorityGuard, reportErrors: false, body: { workspace: board.workspace, ...body },
      });
      return "action" in body && body.action === "connect" ? connected.parse(response) : result.parse(response);
    },
    onSuccess: async () => { choose(undefined); await query.refetch(); },
  });
  const error = change.error ?? query.error;
  const refresh = () => { change.reset(); choose(undefined); void query.refetch(); };
  if (error) return <div role="alert" className="space-y-3">
    <p>{feedback(error)}</p><Button variant="secondary" onClick={refresh}>{t("Refresh")}</Button>
  </div>;
  if (query.isPending || change.isPending || (query.isFetching && !query.isFetchingNextPage))
    return <p role="status">{t("Loading…")}</p>;
  const connection = query.data?.pages.at(-1)?.connection;
  if (choice) return <Review {...choice} connects={connection === "connect"} pending={change.isPending} back={() => choose(undefined)} send={change.mutate} />;
  const blocked = connection && connection !== "connect";
  return <div className="space-y-4">
    {blocked && <p role="status" className="type-body">{connectionNotice(connection) ?? t("Unavailable")}</p>}
    {!stopped && connection === "connect" && <div className="space-y-2">
      <p className="type-body">{t("Linking an agent connects CMA to this workspace. You can also connect CMA for agents already linked.")}</p>
      <Button variant="secondary" size="sm" onClick={() => change.mutate({ action: "connect" })}>{t("Connect CMA")}</Button>
    </div>}
    {query.data?.pages.map(({ items, now }) => items.map(agent => {
      const { share, grant } = agent;
      const known = knownLink(agent);
      const linked = share?.state === "active";
      const active = known && grant?.state === "active";
      const controls: Action[] = [];
      if (!agent.replaced) {
        if (known && !agent.deleted && !stopped && !blocked && share?.state !== "closed" &&
          (!grant || (grant.end?.phase === "done" && agent.renewable))) controls.push(linked && grant ? "renew" : "link");
        if (grant?.state === "active") controls.push("stop");
        if (linked) controls.push("unlink");
      }
      return <section className="space-y-2 border-b border-hairline pb-4" key={agent.agent}>
        <h3 className="type-secondary-emphasis [overflow-wrap:anywhere]"><bdi>{agent.name}</bdi></h3>
        {linked && agent.registration && agent.registration.name !== agent.name && <p className="type-secondary text-text-secondary [overflow-wrap:anywhere]">
          {t("Name in this workspace")} · <bdi>{agent.registration.name}</bdi>
        </p>}
        <p className="type-body">{status(agent)}</p>
        {linked && grant && <div className="type-secondary text-text-secondary">
          {active && !agent.renewable && !agent.deleted &&
            <p>{renewalNotice(grant)}</p>}
          {grant.daily_limit !== null && <p>{t("{{used}} of {{limit}} starts used today", { used: grant.used_today, limit: grant.daily_limit })}</p>}
        </div>}
        <div className="flex flex-wrap gap-2">
          {controls.map(action => <Button key={action} variant={action === "link" ? "default" : "secondary"} size="sm"
            onClick={() => choose({ agent, action, now })}>{actions()[action]}</Button>)}
        </div>
      </section>;
    }))}
    {!query.hasNextPage && !query.data?.pages.some(p => p.items.length) && <p>{t("No CMA agents found.")}</p>}
    <div className="flex flex-wrap gap-2">
      {query.hasNextPage && <Button variant="secondary" disabled={query.isFetchingNextPage} onClick={() => void query.fetchNextPage()}>{t("Load more")}</Button>}
      <Button variant="secondary" onClick={refresh}>{t("Refresh")}</Button>
    </div>
  </div>;
}

export function CmaAgentsButton(props: ComponentProps<typeof Button>) {
  return <Button className="mb-3" variant="secondary" size="sm" {...props}>{t("CMA agent")}</Button>;
}

export function WorkspaceCmaAgents(props: Props & { control?: Control }) {
  const enabled = useFeature(FEATURE_FLAG.ASSISTANT_WORKSPACE_CMA_AGENTS);
  const setup = useFeature(FEATURE_FLAG.ASSISTANT_WORKSPACE_SETUP);
  const engine = useFeature(FEATURE_FLAG.NYXAGENT_ENGINE);
  if (!enabled) return null;
  const { board } = props;
  return <CmaDialog key={JSON.stringify([accountKey(board), board.workspace])} {...props}
    create={setup && engine && !props.stopped} />;
}

function CmaDialog({ create, hideTrigger, control, ...props }: Props & { create: boolean; control?: Control }) {
  const [own, setOwn] = useState(false);
  const open = control?.open ?? own;
  const setOpen = control?.onOpenChange ?? setOwn;
  const creation = useCreation(props.board);
  return <Dialog open={open} onOpenChange={next => {
    // Also on close: a page that opens the dialog by its own state does not pass here.
    creation.reopen();
    setOpen(next);
  }}>
    {!hideTrigger && !control && <DialogTrigger asChild><CmaAgentsButton /></DialogTrigger>}
    <DialogContent onCloseAutoFocus={event => {
      if (!hideTrigger && !control) return;
      event.preventDefault();
      restorePanelFocus(document.querySelector<HTMLElement>("[data-workspace-cma], [data-workspace-share]"));
    }}>
      <DialogHeader>
        <DialogTitle>{t("CMA agent")}</DialogTitle>
        <DialogDescription className="[overflow-wrap:anywhere]"><bdi>{creation.focus?.workspace_name ?? props.name}</bdi></DialogDescription>
      </DialogHeader>
      {open && (create ? <NewCmaAgent {...creation}>
        <Inventory {...props} board={creation.focus ? { ...props.board, workspace: creation.focus.workspace } : props.board} />
      </NewCmaAgent> : <Inventory {...props} />)}
    </DialogContent>
  </Dialog>;
}
