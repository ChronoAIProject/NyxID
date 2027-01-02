import { workspaceRead } from "@/hooks/workspace-read";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { ApiError } from "@/lib/api-error";
import { assistantJson } from "@/lib/assistant/assistant-http";
import { getAssistantIdentityRevision } from "@/lib/assistant/identity";
import { FEATURE_FLAG, userHasFeature } from "@/lib/feature-flags";
import { isWorkspaceReturnTo } from "@/lib/oauth";
import { useAuthStore } from "@/stores/auth-store";
import type { NyxAgentConversation } from "@/schemas/assistant-nyxagent";
import { inventory, proposal, proposalList, type Plan, type Proposal, type Reference } from "@/schemas/workspace-setup";
import type { User } from "@/types/api";
import { nyxBotQueryKeys } from "./use-nyxbot-agents";

type Session = { owner: string; revision: number };
export type Scope = Session & { conversation: string; review?: boolean };
export type Change = { plan: Plan; daily_starts?: number; refresh_only?: true } | { agent_ref: string; confirm_instructions?: true; publication_version?: string; access?: import("@/schemas/workspace-setup").Assignment } | { confirm_coordinator: true; start_goal?: boolean; confirm_team?: true; confirm_hire_access?: true } | { resume: true; key_prefix?: string } | { stop: true } | { removal_review: string };

export class PlanIssue extends Error {
  readonly path: string;
  readonly reason: string;
  constructor(path: string, reason: string) {
    super("400");
    this.path = path;
    this.reason = reason;
  }
}
export function planIssue(body: unknown) {
  if (!body || typeof body !== "object") return;
  const { path, reason, error } = body as Record<string, unknown>;
  if (error !== "invalid" || typeof path !== "string" || typeof reason !== "string") return;
  if (!/^(plan|version|template_id|name|goal|coordinator|key_prefix|organization_id|daily_starts|agents|departments)(\[\d{1,5}\](\.(ref|kind|name|job|id|mode|model|department_id|services|skill_ids|machine_ids|lead|agents|description|instructions)(\[\d{1,5}\](\.(id|endpoint_ids)(\[\d{1,5}\])?)?)?)?)?$/.test(path)) return;
  if (/^[a-z_]{1,36}$/.test(reason)) return new PlanIssue(path, reason);
}

export function setupEnabled(user: User) {
  return userHasFeature(user, FEATURE_FLAG.ASSISTANT_WORKSPACE_SETUP) &&
    userHasFeature(user, FEATURE_FLAG.ASSISTANT_WORKSPACES) && userHasFeature(user, FEATURE_FLAG.NYXAGENT_ENGINE);
}

function answersEnabled(user: User) {
  return userHasFeature(user, FEATURE_FLAG.ASSISTANT_GUILD) &&
    userHasFeature(user, FEATURE_FLAG.ASSISTANT_WORKSPACES) && userHasFeature(user, FEATURE_FLAG.NYXAGENT_ENGINE);
}

export function workspaceSetupEnabled(user: User, thread: NyxAgentConversation) {
  if (!thread.agent || thread.agent.destroyed || thread.channel || thread.platform_thread) return false;
  if (thread.role === "subagent" && thread.agent.kind === "specialist") {
    // History only signals a possible card. The server verifies the live
    // appointment and private source before returning an answer draft.
    return answersEnabled(user);
  }
  return setupEnabled(user) && thread.role === "orchestrator" && thread.agent.kind === "nyxbot";
}

const base = "/assistant/nyxagent/workspaces/proposals";
const options = { meta: { workspaceSetup: true }, retry: false, staleTime: Infinity, gcTime: 0, refetchOnWindowFocus: false, refetchOnReconnect: false } as const;
const listKey = (s: Scope) => [...nyxBotQueryKeys.proposals(s.owner, s.conversation), s.revision];
export const pendingKey = (s: Scope) => [...nyxBotQueryKeys.root(s.owner), "workspace-pending", s.revision];
export const cardKey = (s: Scope, id: string, version?: number) =>
  [...nyxBotQueryKeys.root(s.owner), "workspace-card", s.conversation, s.revision, id, version ?? "current"];

export function guard(scope: Session, listing = false) {
  const user = useAuthStore.getState().user;
  if (!user || user.id !== scope.owner || (!setupEnabled(user) && !(listing && answersEnabled(user))) || getAssistantIdentityRevision() !== scope.revision)
    throw new Error("403");
}

async function request(scope: Session, path: string, signal?: AbortSignal, body?: unknown) {
  const listing = !body && path.startsWith("?conversation_id=");
  try {
    const send = () => assistantJson<unknown>(base + path, {
      signal, authorityGuard: () => guard(scope, listing), reportErrors: false,
      ...(body ? { method: "POST", body } : {}),
    });
    return await (body ? send() : workspaceRead(send, signal));
  } catch (error) {
    // Keep untrusted response text and request data out of UI and diagnostics.
    guard(scope, listing);
    if (error instanceof ApiError && error.status === 400) {
      const problem = planIssue(error.errorResponse);
      if (problem) throw problem;
    }
    throw new Error(error instanceof ApiError ? String(error.status) : "unavailable");
  }
}

export function useReturnToApp(scope: Scope, card: Proposal) {
  return useMutation({
    retry: false, gcTime: 0, networkMode: "always",
    mutationFn: async () => {
      if (!card.can_return || !card.progress || card.conversation_id !== scope.conversation) throw new Error("403");
      const link = await request(scope, "/" + card.proposal_id + "/return");
      if (!link || typeof link !== "object" || !("return_to" in link) || typeof link.return_to !== "string") throw new Error("unavailable");
      if (!isWorkspaceReturnTo(link.return_to)) throw new Error("unavailable");
      guard(scope);
      window.location.assign(link.return_to);
    },
  });
}

export function useProposals(scope: Scope, available: boolean) {
  const query = useQuery({
    ...options, queryKey: listKey(scope), enabled: available,
    // A thread can go from no cards to a new one between snapshots.
    staleTime: 0,
    queryFn: async ({ signal }) => {
      const data = proposalList.safeParse(await request(scope, "?conversation_id=" + encodeURIComponent(scope.conversation), signal));
      if (!data.success || data.data.proposals.some(p => p.conversation_id !== scope.conversation)) throw new Error("unavailable");
      return data.data;
    },
  });
  return available ? query : { data: undefined, error: null, refetch: query.refetch };
}

export function useInventory(scope: Scope) {
  return useQuery({
    ...options, queryKey: [...nyxBotQueryKeys.root(scope.owner), "workspace-inventory", scope.conversation, scope.revision],
    queryFn: async ({ signal }) => {
      const data = inventory.safeParse(await request(scope, "/inventory", signal));
      if (!data.success) throw new Error("unavailable");
      return data.data;
    },
  });
}

function parseCard(raw: unknown, reference: Reference, version?: number) {
  const result = proposal.safeParse(raw);
  if (!result.success) throw new Error("unavailable");
  const card = result.data;
  if (card.proposal_id !== reference.proposal_id || card.conversation_id !== reference.conversation_id ||
    card.turn_id !== reference.turn_id || card.version !== (version ?? card.current_version) ||
    (version !== undefined && version >= card.current_version))
    throw new Error("unavailable");
  return card;
}

export function useProposal(scope: Scope, reference: Reference, version?: number) {
  const id = reference.proposal_id;
  // Live conversation events refresh the small index. Only reload a resolved
  // plan on a new revision/decision, explicit retry or stream resync.
  return useQuery<Proposal>({
    ...options,
    refetchInterval: query => !version && query.state.data?.progress?.status === "running" ? 1500 : false,
    queryKey: [...cardKey(scope, id, version), reference.version, reference.status],
    queryFn: async ({ signal }) => {
      const path = "/" + id + (version ? "?version=" + version : "");
      const card = parseCard(await request(scope, path, signal), reference, version);
      if (!version && (card.version < reference.version ||
          (card.version === reference.version && card.digest !== reference.digest))) throw new Error("412");
      return card;
    },
  });
}

const reviewKey = (session: Session, id: string) =>
  [...nyxBotQueryKeys.root(session.owner), "workspace-review", session.revision, id];

export function usePlanReview(session: Session, id: string) {
  return useQuery({
    ...options, queryKey: reviewKey(session, id),
    queryFn: async ({ signal }) => {
      const result = proposal.safeParse(await request(session, "/" + id, signal));
      guard(session);
      if (!result.success) throw new Error("unavailable");
      const card = result.data;
      if (card.proposal_id !== id || !card.prepared_by || card.version !== card.current_version) throw new Error("404");
      return { card, saved: false };
    },
  });
}

export function useProposalChange(scope: Scope, card: Proposal) {
  const client = useQueryClient();
  return useMutation({
    retry: false, gcTime: 0, networkMode: "always",
    mutationFn: async (change: Change) => {
      const { version, digest, proposal_id } = card;
      const resume = "resume" in change;
      const stop = "stop" in change;
      const remove = "removal_review" in change;
      const status = card.progress?.status;
      const hire = !!card.plan.workspace_id;
      const allowed = remove ? hire && status === "paused" && !!change.removal_review && change.removal_review === card.progress?.removal_review
        : stop ? status === "paused" || status === "running" || ((hire || scope.review) && card.status === "draft")
        : resume ? status === "paused" : card.status === "draft";
      if (version !== card.current_version || !allowed) throw new Error("412");
      if (Date.parse(card.expires_at) <= Date.now()) throw new Error("410");
      const action = remove ? "remove" : stop ? "stop" : resume ? "resume" : "start_goal" in change ? "create" : "plan" in change ? "edit" : "agent_ref" in change ? "confirm" : "approve";
      const fields = resume ? { key_prefix: change.key_prefix }
        : stop ? scope.review ? { draft_only: true } : {}
        : "plan" in change && hire ? { ...change, plan: { ...change.plan, agents: change.plan.agents.map(a =>
          a.kind === "workspace_agent" ? { ref: a.ref, kind: a.kind, id: a.id, job: a.job } : a) } }
        : change;
      const raw = await request(scope, "/" + proposal_id + "/" + action, undefined, { version, digest, ...fields });
      const next = parseCard(raw, card);
      const revised = action === "edit" || (resume && change.key_prefix !== undefined);
      if (next.version !== (revised ? version + 1 : version) || (!revised && next.digest !== digest)) throw new Error("412");
      return next;
    },
    onError: async (error, change) => {
      if (!("removal_review" in change) || error.message !== "400") return;
      const detail = [...cardKey(scope, card.proposal_id), card.version, card.status];
      await client.refetchQueries({ queryKey: detail });
      const latest = client.getQueryData<Proposal>(detail);
      const progress = latest?.progress;
      // A legacy server can also answer the GET. Keep the entire reviewed
      // card for a manual retry. Never attach its review to another list.
      if (latest?.digest === card.digest && progress?.status === "paused" && !progress.removal_review &&
          !progress.coordinator_unavailable && !progress.steps.some(step => step.live_coordinator)) {
        client.setQueryData(detail, card);
      }
    },
    onSuccess: async (next, change) => {
      if (scope.review) {
        guard(scope);
        const saved = next.status === "approved" && !!next.progress && (
          ("start_goal" in change && next.progress.status !== "stopped") ||
          ("stop" in change && next.progress.status === "stopped")
        );
        client.setQueryData(reviewKey(scope, next.proposal_id), { card: next, saved });
        return;
      }
      const index = listKey(scope);
      const detail = [...cardKey(scope, next.proposal_id), next.version, next.status];
      const pending = pendingKey(scope);
      await Promise.all([index, detail, pending].map(queryKey => client.cancelQueries({ queryKey })));
      guard(scope);
      client.setQueryData<Proposal>(detail, current =>
        current && current.confirmed_agents.length > next.confirmed_agents.length ? current : next);
      client.setQueryData<ReturnType<typeof proposalList.parse>>(index, data => data && ({
        ...data,
        proposals: data.proposals.map(row =>
          row.proposal_id === next.proposal_id && (row.version < next.version || (row.version === next.version && row.status !== "approved"))
            ? { ...row, version: next.version, status: next.status, digest: next.digest, expires_at: next.expires_at, creating: next.creating } : row),
      }));
      if (next.progress) {
        client.setQueryData<Reference[]>(pending, rows => rows?.flatMap(row => {
          if (row.proposal_id !== next.proposal_id) return [row];
          if (next.progress?.status === "stopped" || next.progress?.status === "complete") return [];
          return [{ ...row, version: next.version, digest: next.digest, progress: next.progress }];
        }));
      }
      void client.invalidateQueries({ queryKey: index });
    },
  });
}

export function usePendingSetups(scope: Scope) {
  const user = useAuthStore(s => s.user);
  return useQuery<Reference[]>({
    ...options, queryKey: pendingKey(scope),
    enabled: !!user && setupEnabled(user) && user.id === scope.owner,
    refetchInterval: q => q.state.data?.some(p => p.progress?.status === "running") ? 3000 : false,
    queryFn: async ({ signal }) => proposalList.parse(await request(scope, "/pending", signal)).proposals,
  });
}
