import { workspaceRead } from "@/hooks/workspace-read";
import { sha256 } from "@noble/hashes/sha2.js";
import { bytesToHex } from "@noble/hashes/utils.js";
import { useCallback, useEffect, useRef, useState } from "react";
import { useInfiniteQuery, useMutation, useQueryClient, type QueryClient } from "@tanstack/react-query";
import { z } from "zod";
import { useAppForm } from "@/components/ui/form";
import { accountKey, guard, type Board } from "@/hooks/use-assistant-workspaces";
import { translateUi as t } from "@/i18n/use-ui-translation";
import { ApiError } from "@/lib/api-error";
import { assistantJson, type AssistantHttpRequest } from "@/lib/assistant/assistant-http";
import { actor, workspaceId } from "@/schemas/assistant_workspaces";
import { safeCmaUrl } from "@/lib/assistant/cma-url";
import { connectionNotice, date, feedback } from "./workspace-cma-link";

import { cmaConsent } from "./cma-consent";

const base = "/assistant/nyxagent/workspaces/cma-creations";
const id = z.string().min(1).max(256);
const label = z.string().max(256);
const count = z.number().int().nonnegative();
const cursor = z.string().min(1).refine(s => !/\p{Cc}/u.test(s) && new TextEncoder().encode(s).length <= 1024).nullable();
const destination = z.strictObject({
  workspace: id, workspace_name: label, payer: z.literal("self"), connects: z.boolean(),
});
const choice = z.strictObject({
  consent: cmaConsent.optional(), label, blocked_by: z.array(id), review: id.nullable(),
  parent: z.strictObject({ kind: z.literal("new") }),
});
export const catalog = destination.extend({
  choices: z.tuple([choice]), slot: z.strictObject({ used: count, limit: count }),
  quota: z.strictObject({ used: count, limit: count, free: count }).nullable(),
  manage_url: z.string().refine(url => !!safeCmaUrl(url)),
  sandboxes: z.array(z.strictObject({
    id, name: label.nullable(), status: z.enum(["paused", "suspended", "active", "running", "ready"]),
  })), next_cursor: cursor,
});
export const places = destination.extend({
  choices: z.array(choice.extend({
    parent: z.strictObject({ kind: z.literal("workspace"), sandbox_id: id, workspace_id: id }),
  })),
});
const preset = z.enum(["guarded", "autonomous"]);
const duration = z.literal([1, 7, 14, 30]);
// Count Unicode characters like Form::wire. Keep obvious credentials and direction controls out of the request.
export function textProblem(value: string, field: "name" | "system_prompt") {
  if (field === "name" && (value.length > 80 || [...value].length > 64 || new TextEncoder().encode(value).length > 80))
    return t("Use a shorter name: up to 64 characters, about 26 in Chinese.");
  if (field === "system_prompt" && (value.length > 8192 * 2 || [...value].length > 8192))
    return t("Use at most {{limit}} characters.", { limit: 8192 });
  if ((field === "name" && (value.includes("whsec_") || /[\u2028\u2029]/u.test(value))) ||
      (value.trim() && /^[\s\p{Default_Ignorable_Code_Point}\u2800]+$/u.test(value)) ||
      /[\p{Cc}\p{Bidi_Control}]/u.test(field === "name" ? value : value.replace(/[\t\r\n]/g, "")) ||
      /(?:^|[^a-z0-9])sk-[a-z0-9_-]{16}|nyxid_ag_|nyx_nauth_|nyx_owk_|ghp_|github_pat_|xoxb-|-----begin|password:|api_key=/i.test(value))
    return t("Remove any secrets or hidden characters.");
}
export const submission = destination.omit({ workspace_name: true }).extend({
  consent_review: cmaConsent.shape.review.optional(),
  parent: z.union([choice.shape.parent, places.shape.choices.element.shape.parent]), review: id,
  name: z.string().trim().min(1).refine(s => !textProblem(s, "name")),
  system_prompt: z.string().refine(s => !!s.trim() && !textProblem(s, "system_prompt")),
  preset, duration_days: duration,
});
const sessionReview = z.strictObject({
  workspace: workspaceId, session_only: z.literal(true), review: id,
});
export const review = z.union([sessionReview, destination.extend({
  session_only: z.literal(false), owner: actor, role: z.enum(["admin", "owner", "member"]), place: label.nullable(),
  access: z.literal("owner"), agent_id: id.nullable(), name: label, preset, duration_days: duration,
  active_until: date.nullable(), can_confirm: z.boolean(), review: id,
})]);
const job = z.strictObject({
  job: id.regex(/^[\w-]+$/), name: label, started_at: date,
  status: z.enum(["running", "waiting", "failed", "cancelled", "ready"]),
});
export const openJobs = z.strictObject({
  limit: count.positive(), jobs: z.array(job.extend({ workspace: workspaceId, workspace_name: label, can_cancel: z.boolean() })),
});
export type OpenJob = z.infer<typeof openJobs>["jobs"][number];
export const history = z.strictObject({ jobs: z.array(job.extend({ check_first: z.boolean() })).max(20), next_cursor: cursor });
export const progress = job.extend({
  check_first: z.boolean(), slot_reason: z.literal("cma_sandbox_slot_held").nullable(),
  workspace: id, revision: count, elapsed_seconds: count, poll_after_seconds: count.nullable(),
  step: z.enum(["workspace", "cma_agent", "cma_permission", "cma_registration"]),
  phase: z.enum(["sandbox_creation", "sandbox_startup", "sandbox_ready", "workspace_creation",
    "agent_creation", "agent_startup", "desktop_preparation"]).nullable(),
  consent: cmaConsent.optional(),
  can_cancel: z.boolean(), action: z.enum(["sign_in", "review", "allow"]).nullable(), reason: label.nullable(),
  login_url: z.string().refine(url => safeCmaUrl(url)?.endsWith("/auth/login")).nullable(),
  agent_id: id.nullable(), registration_id: id.nullable(),
  permission: z.enum(["none", "unknown", "granted"]), expires_at: date.nullable(),
});
export type Progress = z.infer<typeof progress>;
export type Review = z.infer<typeof review>;

// The button and a replay after a lost reply must agree about this exact job.
export function canCreateAgain(row: Progress) {
  if (row.permission !== "none" || row.registration_id || row.expires_at) return false;
  if (row.reason === "cma_agent_start_failed") {
    return row.status === "failed" && row.step === "cma_agent" && !!row.agent_id &&
      !row.can_cancel && row.poll_after_seconds === null && !row.action;
  }
  return (row.status === "failed" || row.status === "cancelled") && !row.agent_id &&
    !row.check_first && !row.slot_reason && row.reason !== "creation_cancellation_unavailable";
}

export const options = { gcTime: 0, retry: false, refetchOnWindowFocus: false, refetchOnReconnect: false } as const;
export const creationKey = (board: Board) => [...accountKey(board), board.workspace, "cma-creations"];

export async function request<T>(client: QueryClient, board: Board, path: string, schema: z.ZodType<T>, init: AssistantHttpRequest) {
  const authorityGuard = guard(board);
  const send = () => assistantJson(base + path, { ...init, authorityGuard, reportErrors: false, onError: error => {
    if (error instanceof ApiError && error.errorResponse.error === "partial")
      void client.invalidateQueries({ queryKey: [...accountKey(board), undefined, "mine"] });
  } });
  const raw = init.method && init.method !== "GET" ? await send() : await workspaceRead(send, init.signal);
  authorityGuard();
  const data = schema.parse(raw);
  if (data && typeof data === "object" && "workspace" in data && data.workspace !== board.workspace)
    throw new Error("412");
  if (init.appApproval) {
    client.removeQueries({ queryKey: ["assistant", "cma", board.user, "sandboxes"], exact: true });
    client.removeQueries({ queryKey: ["assistant", "cma", board.user, "sandbox"] });
  }
  return data;
}

export function usePages<T extends { next_cursor: string | null }>(board: Board, path: string, schema: z.ZodType<T>) {
  return useInfiniteQuery({
    ...options, queryKey: [...creationKey(board), path], initialPageParam: undefined as string | undefined,
    // The owner can free a Sandbox in CMA and come straight back.
    refetchOnWindowFocus: path === "" ? "always" : false,
    queryFn: ({ client, signal, pageParam }) => {
      const params = new URLSearchParams({ workspace: board.workspace });
      if (pageParam) params.set("cursor", pageParam);
      return request(client, board, path + "?" + params, schema, { signal });
    },
    getNextPageParam: (page, _all, _current, previous) =>
      page.next_cursor && !previous.includes(page.next_cursor) ? page.next_cursor : undefined,
  });
}

export function reason(code: string | null) {
  switch (code) {
    case "cma_sandbox_slot_held": return t("An earlier creation still holds your Sandbox place. Choose an existing Sandbox, or check CMA.");
    case "cma_permission_absent": return t("The agent exists in CMA and has no active permission. Check its link in this workspace.");
    case "cma_agent_deleted": return t("This agent was deleted in CMA. Check your agents in CMA before creating another.");
    case "cma_link_changed": return t("The link changed after you confirmed. Check the agent’s link in this workspace.");
    case "cma_sandbox_account_slot_occupied": return t("NyxID has already created a Sandbox for you. Choose an existing Sandbox.");
    case "sandbox_limit_reached": return t("You’ve reached your CMA Sandbox limit.");
    case "cma_quota_unavailable": return t("We couldn’t check your CMA Sandbox limit.");
    case "cma_parent_unavailable": return t("This place is unavailable. Choose another place.");
    case "cma_refused": return t("CMA declined the request. Check your account in CMA.");
    case "cma_creation_failed": return t("Creation failed. Check CMA before trying again.");
    case "cma_permission_unknown": return t("We couldn’t verify permission. Check the agent’s link before trying again.");
    case "cma_registration_failed": return t("The agent didn’t appear here. Check its link before trying again.");
    case "expired": return t("The request expired. Check CMA before trying again.");
    case "invalid": return t("Check the name and instructions and try again.");
    case "cma_creation_idempotency_conflict": return t("This request already started. Check its progress below.");
    default: return connectionNotice(code ?? "");
  }
}

export function notice(error: unknown) {
  if (!(error instanceof ApiError) || error.errorResponse.error === "cma_refused") return feedback(error);
  return reason(error.errorResponse.error) ?? feedback(error);
}

export function statusLabel(status: Progress["status"]) {
  switch (status) {
    case "running": return t("Creating agent");
    case "waiting": return t("Waiting");
    case "ready": return t("Ready");
    case "failed": return t("Failed");
    case "cancelled": return t("Cancelled");
  }
}

export function durationLabel(days: number) {
  switch (days) {
    case 1: return t("1 day");
    case 7: return t("7 days");
    case 14: return t("14 days");
    case 30: return t("30 days");
  }
}

// Only the server can advance a job. This timeout just releases the Retry-After lock on manual actions.
export function useRetryAfter(error: unknown) {
  const [released, release] = useState<unknown>();
  useEffect(() => {
    if (!(error instanceof ApiError && error.retryAfter)) return;
    const timer = setTimeout(() => release(error), error.retryAfter * 1000);
    return () => clearTimeout(timer);
  }, [error]);
  return error instanceof ApiError && !!error.retryAfter && released !== error;
}

export type Target = "new" | { sandbox: string; place?: string } | undefined;

// Store only UUIDs and account-scoped digests, never the name, prompt or review.
function fingerprint(user: string, value: unknown) {
  return bytesToHex(sha256(new TextEncoder().encode(JSON.stringify([user, value]))));
}

function pendingKey(digest: string) {
  try {
    const saved = z.string().uuid().safeParse(sessionStorage.getItem(digest));
    if (saved.success) return saved.data;
  } catch { /* Storage is optional. */ }
  const key = crypto.randomUUID();
  try { sessionStorage.setItem(digest, key); } catch { /* The dialog keeps the UUID in memory. */ }
  return key;
}

// The dialog owns the draft and receipt. Closing unmounts its reads, never the submission.
export function useCreation(board: Board) {
  const client = useQueryClient();
  const form = useAppForm({ defaultValues: { name: "", system_prompt: "", preset: "", days: "7" } });
  const [target, select] = useState<Target>();
  const [view, show] = useState<Progress | string | null>();
  const [repeatedJob, setRepeatedJob] = useState<string>();
  const [focus, focusJob] = useState<OpenJob>();
  const viewed = typeof view === "string" ? view : view?.job;
  const repeat = useRef<{ job: string; ready: boolean } | null>(null);
  const last = useRef<{ digest: string; key: string; job?: string } | null>(null);
  const releaseJob = useCallback((job: string) => {
    if (last.current?.job === job) last.current = null;
    try {
      const receipt = "nyxid:cma-job:" + fingerprint(board.user, job);
      const saved = sessionStorage.getItem(receipt);
      if (!saved) return;
      const [digest, key] = saved.split("|");
      // A later submission of the same text can already own a different key.
      if (digest && /^nyxid:cma-create:[a-f0-9]{64}$/.test(digest) && sessionStorage.getItem(digest) === key)
        sessionStorage.removeItem(digest);
      sessionStorage.removeItem(receipt);
    } catch { /* Storage is optional. */ }
  }, [board.user]);
  const releaseReady = useCallback((job: string) => {
    releaseJob(job);
    // A history entry alone doesn't show that the person saw the result.
    if (job === viewed && !focus) repeat.current = { job, ready: true };
  }, [releaseJob, viewed, focus]);
  const submit = useMutation({
    retry: false, gcTime: 0,
    mutationFn: async (body: z.infer<typeof submission>) => {
      const digest = "nyxid:cma-create:" + fingerprint(board.user, { ...body, consent_review: undefined });
      const previous = repeat.current;
      repeat.current = null;
      const send = async () => {
        if (last.current?.digest !== digest) last.current = { digest, key: pendingKey(digest) };
        const pending = last.current;
        const data = await request(client, board, "", progress, {
          method: "POST", headers: { "Idempotency-Key": pending.key }, body,
          appApproval: Boolean(body.consent_review),
        });
        pending.job = data.job;
        try {
          const receipt = "nyxid:cma-job:" + fingerprint(board.user, data.job);
          sessionStorage.setItem(receipt, digest + "|" + pending.key);
        } catch { /* The dialog still has the pending job. */ }
        return data;
      };
      let data = await send();
      // If the first confirmation was lost, replay its key before honoring a
      // new submission after Ready or Create again. Never guess by name.
      if (previous && data.job === previous.job && (previous.ready
        ? data.status === "ready" && !data.check_first && !data.slot_reason
        : canCreateAgain(data))) {
        releaseJob(data.job);
        data = await send();
      }
      if (data.status === "ready") releaseJob(data.job);
      return data;
    },
    onSuccess: data => { setRepeatedJob(undefined); show(data); },
    onError: error => {
      const changed = error instanceof ApiError && ["changed", "partial", "cma_not_available", "cma_parent_unavailable", "cma_quota_unavailable",
        "sandbox_limit_reached", "cma_sandbox_slot_held", "cma_sandbox_account_slot_occupied"].includes(error.errorResponse.error);
      void client.invalidateQueries({ queryKey: changed ? creationKey(board) : [...creationKey(board), "/jobs"] });
    },
  });
  const back = (again: boolean, clear: boolean) => {
    if (focus) {
      focusJob(undefined);
      show(null);
      return;
    }
    if (clear) {
      form.reset();
      select(undefined);
    }
    if (again && viewed) {
      releaseJob(viewed);
      setRepeatedJob(viewed);
      repeat.current = { job: viewed, ready: false };
    } else if (repeat.current?.job !== viewed) {
      repeat.current = null;
    }
    submit.reset();
    show(null);
  };
  const reopen = () => show(previous => previous && typeof previous !== "string" ? previous.job : previous);
  const conflict = submit.error instanceof ApiError && submit.error.errorResponse.error === "cma_creation_idempotency_conflict";
  const atLimit = submit.error instanceof ApiError && submit.error.errorResponse.error === "cma_creation_limit_reached";
  return { board, form, target, select, submit, view, show, back, reopen, releaseReady, repeatedJob, focus, focusJob, conflict, atLimit, limited: useRetryAfter(submit.error) };
}
