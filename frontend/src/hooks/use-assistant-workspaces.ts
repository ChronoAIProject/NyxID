import { sha256 } from "@noble/hashes/sha2.js";
import { bytesToHex } from "@noble/hashes/utils.js";
import { useEffect, useEffectEvent, useRef, useState } from "react";
import { queryOptions, useInfiniteQuery, useMutation, useQuery, useQueryClient, type InfiniteData } from "@tanstack/react-query";
import { z } from "zod";
import { ApiError } from "@/lib/api-error";
import { assistantHttp, assistantJson } from "@/lib/assistant/assistant-http";
import { CmaSseDecoder } from "@/lib/assistant/cma-session-events";
import { getAssistantIdentityRevision } from "@/lib/assistant/identity";
import { parseRedirectUris } from "@/lib/oauth";
import { useAuthStore } from "@/stores/auth-store";
import { FEATURE_FLAG, userHasFeature } from "@/lib/feature-flags";
import { workItem, type Item, agent, id, memberId, message, page, position, itemId, workspaceId, type Action, type Agent, type WorkspaceMessage } from "@/schemas/assistant_workspaces";
import { waitPage } from "@/schemas/workspace-map";
import { changes, workspaceRefresh } from "./workspace-refresh";
import { workspaceRead } from "./workspace-read";

const path = "/assistant/nyxagent/workspaces";
const workflowViews = ["contracts", "built_in_contracts", "contract", "contract_versions", "contract_version",
  "contract_run", "contract_graph", "contract_history", "contract_verification"] as const;
type WorkflowView = typeof workflowViews[number];
export type View = WorkflowView | "roles" | "workspace_action" | "agent_keys" | "github_issues" | "github_connections" | "start_limit" | "recurring" | "computer" | "leave" | "activity" | "usage" | "work_stats" | "period_use" | "team" | "work_tree" | "waits" | "departments" | "invitations" | "identity" | "mine" | "workspace" | "item" | "work" | "parts" | "runs" | "messages" | "comments" | "questions" | "members" | "agents" | "connections";
export type Session = { user: string; revision: number };
export type Board = Session & { workspace: string };
type Request = Session & { workspace?: string; item?: string; view: View; cacheScope?: "team" | "workflows"; filters?: Partial<
  Record<"contract" | "number" | "q" | "status" | "from_comment_id" | "ask" | "proposal" | "may_start_for" | "agent" | "root" | "kind" | "department" | "by" | "from" | "to" | "all" | "limit", string>
> };

export function accountKey({ user, revision }: Session) {
  return ["assistant-workspaces", user, revision] as const;
}

function sessionUser(session: Session) {
  const user = useAuthStore.getState().user;
  if (session.revision !== getAssistantIdentityRevision() || session.user !== user?.id) {
    throw new DOMException("Session ended", "AbortError");
  }
  return user;
}

export function guard(session: Session, workflows = false) {
  return () => {
    const user = sessionUser(session);
    if (!userHasFeature(user, FEATURE_FLAG.ASSISTANT_WORKSPACES) ||
        (workflows && !userHasFeature(user, FEATURE_FLAG.ASSISTANT_WORKSPACE_CONTRACTS))) {
      throw new DOMException("Session ended", "AbortError");
    }
  };
}

function key(request: Request) {
  const filters = Object.entries(request.filters ?? {}).filter(([, value]) => value);
  return [...accountKey(request), request.workspace, request.view, request.item,
    filters.length ? Object.fromEntries(filters) : undefined];
}

async function read<T>(request: Request, schema: z.ZodType<T>, signal?: AbortSignal, cursor?: string) {
  const params = new URLSearchParams({ view: request.view });
  if (request.workspace) params.set("workspace", request.workspace);
  if (request.item) params.set("item", request.item);
  for (const [name, value] of Object.entries(request.filters ?? {})) {
    if (value) params.set(name, value);
  }
  if (cursor) params.set("cursor", cursor);
  const authorityGuard = guard(request, workflowViews.some(view => view === request.view));
  const data = await workspaceRead(() => assistantJson(`${path}?${params}`, { signal, authorityGuard, reportErrors: false }), signal);
  authorityGuard();
  return schema.parse(data);
}

const options = {
  gcTime: 0, retry: false, refetchOnWindowFocus: false, refetchOnReconnect: false,
  // A second observer (such as a dialog) shares the active snapshot.
  refetchOnMount: (query: { getObserversCount(): number; state: { isInvalidated: boolean } }) =>
    query.state.isInvalidated || query.getObserversCount() <= 1,
} as const;

// The way back is a session read, independent of workspace access and sharing flags.
export function useShareReturn(session: Session, client_id?: string, return_to?: string) {
  return useQuery({
    ...options,
    enabled: !!session.user && !!client_id && !!return_to,
    staleTime: 0,
    queryKey: ["workspace-share-return", session.user, session.revision, client_id, return_to],
    queryFn: async ({ signal }) => {
      const result = await assistantJson(`${path}/share-return`, {
        method: "POST", body: { client_id, return_to }, signal, reportErrors: false,
        authorityGuard: () => sessionUser(session),
      });
      const link = z.object({ client_name: z.string(), return_to: z.string() }).nullable().parse(result);
      if (!link || link.return_to !== return_to || parseRedirectUris(link.return_to).uris[0] !== link.return_to) return null;
      const url = new URL(link.return_to);
      return { name: link.client_name, href: link.return_to, host: url.host || url.protocol };
    },
  });
}

type ReadOptions = { enabled?: boolean; staleTime?: number };

// A retry replaces the error but keeps the cached data, even after a refusal.
export function useReadRefused(
  { error, isSuccess, isEnabled }: { error: unknown; isSuccess: boolean; isEnabled: boolean },
  { target = "", accessOnly = false }: { target?: string; accessOnly?: boolean } = {},
) {
  const [refused, setRefused] = useState<string>();
  const denied = error instanceof ApiError && (accessOnly ? error.status === 401 || error.status === 403
    : error.status >= 400 && error.status < 500 && error.status !== 429);
  const hidden = denied || (refused === target && !isSuccess);
  const next = hidden ? target : undefined;
  if (next !== refused) setRefused(next);
  return isEnabled && hidden;
}

export function workspaceReadOptions<T>(request: Request, schema: z.ZodType<T>, config?: ReadOptions) {
  return queryOptions({ ...options, ...config, queryKey: key(request), queryFn: ({ signal }) => read(request, schema, signal) });
}

export function useWorkspaceRead<T>(request: Request, schema: z.ZodType<T>, config?: ReadOptions) {
  return useQuery(workspaceReadOptions(request, schema, config));
}

export function useWorkspaceSnapshot<T extends { next_cursor?: string | null }>(
  request: Request, schema: z.ZodType<T>, enabled = true, config?: Pick<ReadOptions, "staleTime">,
) {
  const query = useInfiniteQuery({
    enabled,
    ...options,
    ...config,
    // Team and Workflows keep their own work pages. A cursor failure or
    // a long list of cached pages must stay in the view that requested it.
    queryKey: request.cacheScope ? [...key(request), request.cacheScope] : key(request),
    initialPageParam: undefined as string | undefined,
    queryFn: ({ signal, pageParam }) => read(request, schema, signal, pageParam),
    getNextPageParam: (last, _pages, _current, previous) =>
      last.next_cursor && !previous.includes(last.next_cursor) ? last.next_cursor : undefined,
  });
  const next = query.data?.pages.at(-1)?.next_cursor;
  return { ...query, interrupted: !!next && !!query.data?.pageParams.includes(next) };
}

export function useWorkspacePages<T>(request: Request, row: z.ZodType<T>, { enabled, ...config }: ReadOptions = {}) {
  const query = useWorkspaceSnapshot(request, page(row), enabled, config);
  return { ...query, rows: query.data?.pages.flatMap((p) => p.items) ?? [] };
}

export function useWorkspaceWaits(board: Board, enabled: boolean) {
  const waits = useWorkspaceSnapshot({ ...board, view: "waits" }, waitPage, enabled);
  const { fetchNextPage, isFetching, hasNextPage, isError } = waits;
  const pages = waits.data?.pages ?? [];
  const automatic = enabled && hasNextPage && !isError && pages.length < 5;
  useEffect(() => {
    if (automatic && !isFetching) void fetchNextPage({ cancelRefetch: false });
  }, [automatic, isFetching, pages.length, fetchNextPage]);
  return { ...waits, hasNextPage: hasNextPage && !automatic, rows: enabled ? pages.flatMap(p => p.items) : [] };
}

export function useItemAgents(board: Board, item?: string) {
  const query = useWorkspacePages({ ...board, view: "agents", filters: { may_start_for: item } },
    agent, { enabled: !!item, staleTime: 0 });
  const refused = useReadRefused(query, { target: item });
  return refused ? { ...query, rows: [] } : query;
}

export type WorkspacePages = Pick<ReturnType<typeof useWorkspacePages>,
  "isPending" | "isError" | "error" | "refetch" | "hasNextPage" |
  "isFetchingNextPage" | "isFetchNextPageError" | "fetchNextPage">;

export function retryWorkspaceRead(query: WorkspacePages | { refetch: () => Promise<unknown> }) {
  if ("isFetchNextPageError" in query && query.isFetchNextPageError) void query.fetchNextPage();
  else void query.refetch();
}

// Invitation secrets stay out of query keys, mutation variables, retries
// and cached results. Only non-secret projections may enter the list cache.
type InvitationAction =
  | { kind: "create_invitation"; role: string }
  | { kind: "revoke_invitation"; invitation: string }
  | { kind: "preview_invitation" | "accept_invitation"; invitation: string; token: string };

export async function sendInvitation<T>(
  board: Board, key: string, action: InvitationAction, schema: z.ZodType<T>, signal?: AbortSignal,
): Promise<T> {
  const authorityGuard = guard(board);
  const raw = await assistantJson(path, {
    method: "POST", body: { workspace: board.workspace, key, action },
    authorityGuard, signal, reportErrors: false,
  });
  authorityGuard();
  const parsed = schema.safeParse(raw);
  if (!parsed.success) throw new Error("Invalid invitation response");
  return parsed.data;
}

// Setup can return a one-time manual secret. Keep the response out of the
// query and mutation caches, persisted request identities and error reports.
const setupResult = z.union([z.object({ deleted: z.literal(true) }), z.object({
  id: id("trg"), enabled: z.boolean(), revision: z.number().positive(),
  manual: z.object({ url: z.string(), secret: z.string().startsWith("whsec_") }).optional(),
})]);
export async function sendGithubSetup(board: Board, key: string, action: {
  kind: "recurring"; connection: string; proposal?: string; review?: string; command?: object;
}) {
  const authorityGuard = guard(board);
  const raw = await assistantJson(path, { method: "POST", body: { workspace: board.workspace, key, action },
    authorityGuard, reportErrors: false });
  authorityGuard();
  const result = setupResult.safeParse(raw);
  if (!result.success) throw new Error("Invalid setup response");
  return "manual" in result.data ? result.data.manual : undefined;
}

// A reload resets the in-memory identity revision. Bind the key to the
// signed-in account and exact work request, never persist the body itself.
const pendingWork = "nyxid:pending-work:v1";
const lifetime = 10 * 60_000;
const maxPending = 16;
const receipt = z.object({ digest: z.string().regex(/^[a-f0-9]{64}$/), key: z.string().uuid(), until: z.number() });
type Receipt = z.infer<typeof receipt>;

function openWork(now: number) {
  try {
    const rows = receipt.array().max(maxPending).parse(JSON.parse(sessionStorage.getItem(pendingWork) ?? "[]"));
    return rows.filter(row => row.until > now && row.until <= now + lifetime);
  } catch { return []; }
}

function saveWork(rows: Receipt[]) {
  try {
    if (rows.length) sessionStorage.setItem(pendingWork, JSON.stringify(rows.slice(-maxPending)));
    else sessionStorage.removeItem(pendingWork);
  } catch { /* Keep the in-memory key if the tab blocks storage. */ }
}

function createDigest(board: Session & { workspace?: string }, action: Extract<Action, { kind: "create" | "copy" }>) {
  return bytesToHex(sha256(new TextEncoder().encode(JSON.stringify([board.user, board.workspace, action]))));
}

function reserveWork(digest: string) {
  const now = Date.now();
  const rows = openWork(now);
  const previous = rows.find(r => r.digest === digest);
  if (previous) return previous;
  const row = { digest, key: crypto.randomUUID(), until: now + lifetime };
  saveWork([...rows, row]);
  return row;
}

// Keep only a non-secret action identity here, including for invitation acceptance.
export function useWorkspaceKey() {
  const pending = useRef<{ payload: string; key: string; until?: number; retained?: boolean } | null>(null);
  return async <T>(payload: string, send: (key: string) => Promise<T>, workDigest?: string, retryPayload?: (result: T) => string | undefined) => {
    if (pending.current?.payload !== payload || (pending.current.until ?? Infinity) <= Date.now()) {
      const key = workDigest ? reserveWork(workDigest) : { key: crypto.randomUUID() };
      pending.current = { payload, ...key };
    }
    const attempt = pending.current;
    function forget() {
      if (pending.current === attempt) pending.current = null;
      if (workDigest) saveWork(openWork(Date.now()).filter(r => r.digest !== workDigest || r.key !== attempt.key));
    }
    try {
      const result = await send(attempt.key);
      const retry = retryPayload?.(result);
      if (retry) {
        attempt.payload = retry;
        attempt.retained = true;
      } else forget();
      return result;
    } catch (error) {
      if (!attempt.retained && error instanceof ApiError && error.status >= 400 && error.status < 500 &&
          error.status !== 401 && error.status !== 408 && error.status !== 429 &&
          !["person_required", "idempotency_in_flight", "workspace_stopped"].includes(error.errorResponse.error)) {
        forget();
      }
      throw error;
    }
  };
}

// The creation review is local. If the grant succeeds and the role reply
// is lost, refreshing the agent removes the review from the same request.
function requestIdentity(action: Action) {
  if (action.kind === "create_department" || action.kind === "edit_department")
    return { ...action, grant: undefined };
  if (action.kind === "settings" && action.coordinator?.action === "appoint")
    return { ...action, coordinator: { ...action.coordinator, grant: undefined } };
  return action;
}

type LeaveReview = { workspace: string; organization: boolean };

export function useWorkspaceChange(board: Session & { workspace?: string }, { leave, onGuidance, onConfirmed, onWorkChanged, editKey }: {
  editKey?: string;
  onWorkChanged?: (current?: Item | ApiError) => void;
  leave?: LeaveReview;
  onGuidance?: (row: WorkspaceMessage) => void;
  onConfirmed?: (value: string | undefined) => void;
} = {}) {
  const client = useQueryClient();
  const withKey = useWorkspaceKey();
  const payload = (action: Action) => JSON.stringify([board, requestIdentity(action)]);
  const refresh = () => client.invalidateQueries({ queryKey: accountKey(board) });
  return useMutation({
    retry: false, gcTime: 0,
    mutationFn: (action: Action) => withKey(payload(action), async requestKey => {
      const authorityGuard = guard(board);
      const editing = action.kind === "edit_work" || (action.kind === "workspace_action" && action.expected === "edit_work");
      let response: unknown;
      try {
        response = await assistantJson(path, {
          method: "POST", body: { workspace: board.workspace, key: editing && editKey ? editKey : requestKey, action },
          authorityGuard, reportErrors: false,
        });
        authorityGuard();
        if (editing) {
          const { agent, reason, effect } = z.object({
            ok: z.literal(true), agent: z.enum(["none", "told", "not_told"]), reason: z.string().optional(),
            effect: z.enum(["woken", "told", "restarted", "next_start"]).optional().catch(undefined),
          }).parse(response);
          if (agent === "told" && effect) return "effect:" + effect;
          return agent === "not_told" && reason === "cannot_hear" ? reason : agent;
        }
        if (action.kind === "guidance") {
          const sent = message.safeParse(response);
          if (!sent.success || sent.data.text !== action.text) throw new Error("Invalid message response");
          onGuidance?.(sent.data);
        }
        if (action.kind === "add_computer") {
          const added = z.object({ id: id("agt"), workspace: workspaceId }).parse(response);
          if (board.workspace && board.workspace !== added.workspace) throw new Error("Invalid workspace");
          return added.id;
        }
        if (action.kind === "link_agent_key" || action.kind === "remove_agent_key") {
          z.object({ ok: z.literal(true) }).parse(response);
        }
        if (action.kind === "recurring") {
          z.union([z.object({ deleted: z.literal(true) }), z.object({ enabled: z.boolean(), revision: z.number().positive() })]).parse(response);
        }
        if (action.kind === "confirm_answer") {
          const { outcome, reason } = z.object({
            outcome: z.enum(["sent", "settled", "changed", "refused"]), reason: z.string().optional(),
          }).parse(response);
          return outcome === "refused" && reason === "person_required" ? reason : outcome;
        }
        if (action.kind === "remove_agent" || action.kind === "restore_agent" || action.kind === "change_role" || action.kind === "leave" || action.kind === "start_limit" || action.kind === "archive" ||
          action.kind === "restore" || (action.kind === "workspace_action" && action.expected !== "copy")) z.object({ ok: z.literal(true) }).parse(response);
      } catch (error) {
        // A lost browser reply needs a read, never a second submission.
        // The server already checked an explicitly unconfirmed outcome.
        if (action.kind !== "leave" || !leave || (error instanceof ApiError &&
          ((error.status >= 400 && error.status < 500 && error.status !== 408) ||
            error.errorResponse.error === "leave_unconfirmed"))) throw error;
        authorityGuard();
        const member = await read({ ...board, workspace: leave.workspace, view: "identity" },
          memberId.nullable()).catch(() => undefined);
        // Loss of organization access can also hide a membership.
        if (member !== null || leave.organization) throw error;
      }
      if (action.kind === "switch_agent") {
        const updated = agent.parse(response);
        const revision = updated.revision;
        if (updated.id !== action.agent || !revision) throw new Error("Invalid switch response");
        // A successful request may uncover another reason. Show the actual
        // switch even if the subsequent eligibility refresh is unavailable.
        client.setQueriesData<InfiniteData<{ items: Agent[] }>>(
          { queryKey: [...accountKey(board), board.workspace, "agents"] },
          data => data && ({ ...data, pages: data.pages.map(page => ({
            ...page, items: page.items.map(row => row.id === updated.id && (row.revision ?? 0) <= revision
              ? { ...row, revision, enabled: updated.enabled, switched_off: updated.switched_off, may_start: undefined }
              : row),
          })) }),
        );
      }
      if (action.kind === "continue_now") {
        const { item } = z.object({ ok: z.literal(true), item: workItem }).parse(response);
        const revision = item.revision;
        if (item.id !== action.item || !revision || revision < action.revision) throw new Error("Invalid continuation response");
        type WorkPages = InfiniteData<{ items: Item[] }>;
        const detail = key({ ...board, view: "item", item: item.id });
        const lists = client.getQueriesData<WorkPages>({
          queryKey: [...accountKey(board), board.workspace],
          predicate: q => q.queryKey[4] === "work" || q.queryKey[4] === "parts",
        });
        // A live move can reach another list before the continuation reply.
        if ((client.getQueryData<Item>(detail)?.revision ?? 0) > revision ||
            lists.some(([, data]) => data?.pages.some(page =>
              page.items.some(row => row.id === item.id && (row.revision ?? 0) > revision)))) return;

        // Only the Board's loaded status list can take a missing row.
        const contains = (data: WorkPages) => data.pages.some(page => page.items.some(row => row.id === item.id));
        const destination = key({ ...board, view: "work", filters: { status: item.status } });
        const loaded = client.getQueryData<WorkPages>(destination);
        if (loaded?.pages[0] && !contains(loaded)) {
          const first = loaded.pages[0];
          client.setQueryData(destination, { ...loaded, pages: [{ ...first, items: [item, ...first.items] }, ...loaded.pages.slice(1)] });
        }
        for (const [queryKey, data] of lists) {
          if (!data || !contains(data)) continue;
          const filters = queryKey[6] as Request["filters"];
          const moved = loaded?.pages[0] && filters?.status && filters.status !== item.status;
          client.setQueryData(queryKey, { ...data, pages: data.pages.map(page => ({
            ...page, items: moved
              ? page.items.filter(row => row.id !== item.id)
              : page.items.map(row => row.id === item.id ? item : row),
          })) });
        }
        client.setQueryData(detail, item);
      }
      return action.kind === "create" || action.kind === "copy" || (action.kind === "workspace_action" && action.expected === "copy") ? z.object({ id: itemId }).parse(response).id
        : action.kind === "new_workspace" ? z.object({ id: workspaceId }).parse(response).id : undefined;
    }, action.kind === "create" || action.kind === "copy" ? createDigest(board, action) : undefined,
      result => {
        if (action.kind !== "edit_work") return;
        if (result === "not_told") return payload(action);
        // The save is identical and no message used the delivery key.
        if (result === "cannot_hear") return payload({ ...action, restart: true });
      }),
    onSuccess: (value, action) => {
      onConfirmed?.(value);
      if (action.kind === "link_agent_key" || action.kind === "remove_agent_key") {
        return client.invalidateQueries({ queryKey: [...accountKey(board), board.workspace, "agent_keys"] });
      }
      if (action.kind === "guidance") {
        void refresh();
        return;
      }
      if (action.kind === "workspace_action" || (action.kind === "recurring" && "proposal" in action)) {
        // The review page already shows the result. Refresh the board, excluding the link itself.
        return client.invalidateQueries({ queryKey: accountKey(board), predicate: q => q.queryKey.at(-1) === undefined || q.queryKey[4] === "agents" });
      }
      if (action.kind === "change_role") {
        return client.invalidateQueries({ queryKey: accountKey(board), predicate: q => q.queryKey[4] !== "roles" || !!q.queryKey[3] });
      }
      if (action.kind === "leave") {
        // Refresh membership only. A workspace read could enter an open workspace.
        void client.invalidateQueries({ queryKey: [...accountKey(board), undefined, "mine"] });
        return;
      }
      if (action.kind === "add_computer") {
        if (board.workspace) void client.invalidateQueries({ queryKey: [...accountKey(board), board.workspace] });
        return;
      }
      return refresh();
    },
    onError: (error, action) => {
      if (action.kind === "leave") return;
      if (action.kind === "continue_now" && error instanceof ApiError && [403, 409].includes(error.status)) {
        onWorkChanged?.(error);
      }
      if (onWorkChanged && error instanceof ApiError && error.status === 412 &&
        (action.kind === "start" || action.kind === "assign" || action.kind === "cancel" || action.kind === "resume" || action.kind === "continue_now")) {
        const request = { ...board, item: action.item, view: "item" as const };
        // Live updates can unmount the dialog. Keep the result on the board.
        return read(request, workItem).then(item => {
          if (item.id !== action.item) return onWorkChanged();
          client.setQueryData(key(request), item);
          onWorkChanged(item);
        }, () => {
          try { guard(board)(); } catch { return; }
          onWorkChanged();
        }).finally(() => void client.invalidateQueries({ queryKey: [...accountKey(board), board.workspace, "work"] }));
      }
      if (error instanceof ApiError && error.status < 500 && error.status !== 429) void refresh();
    },
  });
}

export type LiveState = "connecting" | "live" | "reconnecting" | "limited" | "refused";
export function useWorkspaceStream({ user, revision, workspace }: Board, initial?: string | null, snapshotOnly = false) {
  const onlySnapshot = useEffectEvent(() => snapshotOnly);
  const client = useQueryClient();
  const [state, setState] = useState<LiveState>("connecting");
  const [start] = useState(initial);
  useEffect(() => {
    if (snapshotOnly) return;
    const queryKey = key({ user, revision, workspace, view: "work" });
    if (client.getQueryState(queryKey)?.isInvalidated) {
      void client.refetchQueries({ queryKey, exact: true }, { cancelRefetch: false });
    }
  }, [client, user, revision, workspace, snapshotOnly]);
  useEffect(() => {
    const session = { user, revision };
    const authorityGuard = guard(session);
    const controller = new AbortController();
    const { signal } = controller;
    let retry: number | undefined;
    const refresh = workspaceRefresh(client, accountKey(session), workspace, onlySnapshot);
    let after = start;
    let missedCapacity = false;
    let reconnectPending = false;
    let catchUp = false;
    let limitDelay = 0;
    let delay = 1000;
    function visibilityChanged() {
      if (signal.aborted) return;
      if (document.hidden) {
        refresh.clear();
        window.clearTimeout(retry);
      } else if (reconnectPending) {
        catchUp = true;
        void connect();
      } else {
        refresh.request(undefined, true);
      }
    }
    document.addEventListener("visibilitychange", visibilityChanged);
    function refused() {
      refresh.clear();
      document.removeEventListener("visibilitychange", visibilityChanged);
      setState("refused");
    }
    async function connect() {
      if (signal.aborted) return;
      reconnectPending = document.hidden;
      if (reconnectPending) return;
      const requested = performance.now();
      let live = false;
      let retryAfter = 0;
      let renewalFailed = false;
      const params = new URLSearchParams({ workspace });
      if (after) params.set("after", after);
      // Limit only the handshake. An established workspace may be quiet indefinitely.
      const attempt = new AbortController();
      const stream = AbortSignal.any([signal, attempt.signal]);
      const deadline = window.setTimeout(() => attempt.abort(), 15_000);
      try {
        const response = await assistantHttp(`${path}/events?${params}`, {
          headers: { Accept: "text/event-stream" }, signal: stream, authorityGuard, reportErrors: false,
        });
        const reader = response.body?.getReader();
        if (!reader) throw new Error();
        const cancel = () => { void reader.cancel().catch(() => undefined); };
        stream.addEventListener("abort", cancel, { once: true });
        const decoder = new TextDecoder();
        const frames = new CmaSseDecoder();
        try {
          while (!stream.aborted) {
            const chunk = await reader.read();
            if (chunk.done || stream.aborted) break;
            authorityGuard();
            for (const frame of frames.push(decoder.decode(chunk.value, { stream: true }))) {
              if (frame.event === "refused") return refused();
              if (frame.event === "retry") {
                renewalFailed = true;
                retryAfter = Number(frame.data) || 0;
                throw new Error();
              }
              if (frame.event === "live") {
                window.clearTimeout(deadline);
                setState("live");
                delay = 1000;
                // In-place renewals keep both the cursor and the capacity
                // subscription. A browser disconnect loses local hints.
                if (catchUp || !after || missedCapacity || limitDelay > 0) {
                  refresh.request(undefined, catchUp, catchUp || !after || limitDelay > 0);
                  catchUp = false;
                }
                missedCapacity = false;
                limitDelay = 0;
                live = true;
              } else if (frame.event === "capacity") {
                // Local waits have no position in the workspace history.
                refresh.request(undefined, false, false);
              } else if (frame.event === "changed" || frame.event === "gap") {
                after = frame.data === "none" ? undefined : position.parse(frame.data);
                if (frame.event === "gap") refresh.request(undefined, true);
                else refresh.request(changes(frame.id));
              } else if (frame.event === "progress") {
                after = position.parse(frame.data);
                refresh.request([{ kind: "run.progressed" }]);
              }
            }
          }
        } finally {
          stream.removeEventListener("abort", cancel);
          cancel();
        }
      } catch (error) {
        if (signal.aborted) return;
        if (error instanceof ApiError && [401, 403, 404].includes(error.status)) {
          return refused();
        }
        if (error instanceof ApiError && error.status === 429 && error.errorResponse.error === "stream_limit") {
          setState("limited");
          reconnectPending = true;
          limitDelay = Math.min(300_000, limitDelay ? limitDelay * 2 : 30_000);
          const wait = Math.max((error.retryAfter ?? 0) * 1000, limitDelay * (1 + Math.random() / 4));
          if (!document.hidden) retry = window.setTimeout(() => void connect(), wait);
          return;
        }
        if (error instanceof ApiError && error.retryAfter) retryAfter = error.retryAfter * 1000;
      } finally {
        window.clearTimeout(deadline);
      }
      if (!signal.aborted) {
        missedCapacity ||= live;
        setState("reconnecting");
        // Only consecutive failed handshakes increase the delay. A live
        // stream can end normally as often as the upstream token expires.
        const ended = live && !renewalFailed;
        const wait = ended ? Math.max(0, 1000 - (performance.now() - requested)) : Math.max(delay, retryAfter);
        if (!ended) delay = Math.min(30000, delay * 2);
        reconnectPending = true;
        if (!document.hidden) retry = window.setTimeout(() => void connect(), wait);
      }
    }
    void connect();
    return () => {
      document.removeEventListener("visibilitychange", visibilityChanged);
      controller.abort();
      window.clearTimeout(retry);
      refresh.clear();
    };
  }, [client, user, revision, workspace, start]);
  return state;
}
