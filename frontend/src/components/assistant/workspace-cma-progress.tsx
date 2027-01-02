import { CmaConsentTerms, CmaSignInOption } from "./cma-consent";
import { useEffect, useRef, type ReactNode } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Button } from "@/components/ui/button";
import { accountKey, type Board } from "@/hooks/use-assistant-workspaces";
import { translateUi as t } from "@/i18n/use-ui-translation";
import { ApiError } from "@/lib/api-error";
import { CreationTerms, StepTitle } from "./workspace-cma-agent-terms";
import { canCreateAgain, catalog, creationKey, notice, options, progress, reason, request, review, statusLabel, usePages, useRetryAfter, type Progress, type Review } from "./workspace-cma-creation";
import { when } from "./workspace-cma-link";

function observed(row: Progress) {
  switch (row.step) {
    case "workspace": return t("Checking the CMA connection.");
    case "cma_permission": return t("Checking workspace permission.");
    case "cma_registration": return t("Waiting for the agent to appear in this workspace.");
    case "cma_agent": return t("Creating your agent in CMA.");
  }
}

function phaseLabel(phase: Progress["phase"]) {
  switch (phase) {
    case "sandbox_creation": return t("Creating the Sandbox.");
    case "sandbox_startup": return t("Starting the Sandbox.");
    // CMA names the step that it works on, not the last one that it finished.
    case "sandbox_ready": return t("Preparing the Sandbox.");
    case "workspace_creation": return t("Preparing a place in the Sandbox.");
    case "agent_creation": return t("Creating the agent.");
    case "agent_startup": return t("Starting the agent.");
    case "desktop_preparation": return t("Preparing the desktop.");
  }
}

function FailedStart({ board }: { board: Board }) {
  const { data } = usePages(board, "", catalog);
  const url = data?.pages[0]?.manage_url;
  return <>
    <p role="alert">{t("CMA couldn’t start this agent. It wasn’t linked to this workspace.")}</p>
    {url && <a className="inline-block text-violet-deep underline" href={url} target="_blank" rel="noreferrer">
      {t("Manage Sandboxes in CMA")}
    </a>}
  </>;
}

function deletedOnReview(error: unknown) {
  return error instanceof ApiError && error.status === 409 && error.errorResponse.error === "cma_agent_deleted";
}

function Permission({ board, row, busy, confirm }: {
  board: Board; row: Progress; busy: boolean; confirm: (details: Review) => void;
}) {
  const client = useQueryClient();
  const details = useQuery({
    ...options, queryKey: [...creationKey(board), row.job, "review", row.revision],
    queryFn: ({ client, signal }) => request(client, board, "/" + row.job + "/review", review, { signal }),
  });
  const limited = useRetryAfter(details.error);
  const deleted = deletedOnReview(details.error);
  useEffect(() => {
    if (deleted) void client.invalidateQueries({ queryKey: [...creationKey(board), row.job], exact: true });
  }, [client, board, row.job, deleted]);
  const current = details.data;
  if (details.error) return <div role="alert">
    <p>{notice(details.error)}</p>
    <Button disabled={limited} onClick={() => void details.refetch()}>{t("Refresh")}</Button>
  </div>;
  if (!current || details.isFetching) return <p role="status">{t("Loading…")}</p>;
  if (current.session_only) return <>
    <p>{t("Continue with this session to check the agent’s access. This won’t give new permission.")}</p>
    <Button variant="primary" disabled={busy} onClick={() => confirm(current)}>{t("Continue")}</Button>
  </>;
  const role = current.role === "owner" ? t("Owner") : current.role === "admin" ? t("Admin") : t("Member");
  return <>
    <p>{row.reason === "permission_expired" ? t("Your confirmation expired after 30 minutes. Review the agent to give access.")
      : t("Review the current details before giving access.")}</p>
    <p className="type-body-strong"><bdi>{current.name}</bdi> · <bdi>{current.workspace_name}</bdi></p>
    <p>{t("Owner")} · <bdi>{current.owner.id === board.user ? t("You") : current.owner.id}</bdi></p>
    <p>{t("Your role")} · {role}</p>
    {current.place && <p>{t("Where should it work?")} <bdi>{current.place}</bdi></p>}
    {!current.agent_id && <p>{t("Confirm to finish creating the agent and give it access. Your confirmation is valid for 30 minutes if these details stay the same.")}</p>}
    <CreationTerms connects={current.connects} days={current.duration_days} until={current.active_until} preset={current.preset} />
    {current.can_confirm ? <Button variant="primary" disabled={busy} onClick={() => confirm(current)}>
      {current.active_until ? t("Use existing permission") : t("Confirm")}
    </Button> : <div role="alert">
      <p>{t("The agent or its permission changed. Refresh and check again.")}</p>
      <Button disabled={limited} onClick={() => void details.refetch()}>{t("Refresh")}</Button>
    </div>}
  </>;
}

export function CreationProgress({ board, view, back, existing, fromList, releaseReady }: {
  releaseReady: (job: string) => void;
  board: Board; fromList: boolean; view: string | Progress; back: (again: boolean, clear: boolean) => void; existing: ReactNode;
}) {
  const client = useQueryClient();
  const job = typeof view === "string" ? view : view.job;
  const path = "/" + job;
  const key = [...creationKey(board), job];
  const schema = progress.refine(data => data.job === job);
  const held = useRef<{ job: string; start: number } | null>(null);
  const action = useMutation({
    retry: false, gcTime: 0,
    onMutate: () => client.cancelQueries({ queryKey: key, exact: true }),
    mutationFn: (data: Review | string | null) => typeof data === "string"
      ? request(client, board, path + "/consent", schema, { method: "POST", appApproval: true, body: { review: data } })
      : request(client, board, path + (data ? "/review" : "/cancel"), schema, {
      method: "POST", body: data ? { review: data.review, ...(!data.session_only && !data.active_until && { duration_days: data.duration_days }) } : {},
    }),
    onSuccess: data => { client.setQueryData(key, data); },
    // A deleted agent has no review to refresh. Read the final job instead.
    onError: error => client.invalidateQueries({ queryKey: key, exact: deletedOnReview(error) }),
  });
  const query = useQuery({
    ...options, queryKey: key, staleTime: Infinity, enabled: !action.isPending,
    initialData: typeof view === "string" ? undefined : view,
    refetchOnMount: typeof view === "string" ? "always" : false,
    queryFn: ({ signal }) => request(client, board, path, schema, { signal }),
    refetchIntervalInBackground: true,
    refetchInterval: ({ state }) => {
      const { data } = state;
      if (!data) return false;
      let delay = data.poll_after_seconds;
      // Recovery can bind the Sandbox one pass before it finds the agent.
      const awaitingAgent = held.current?.job === job && data.check_first && !data.agent_id;
      if ((data.slot_reason === "cma_sandbox_slot_held" || awaitingAgent) &&
        (data.status === "cancelled" || (data.status === "failed" && data.reason === "expired"))) {
        // Count completed reads, including failures, from cancellation or expiry.
        const reads = state.dataUpdateCount + state.errorUpdateCount;
        if (held.current?.job !== job) held.current = { job, start: reads };
        if (reads - held.current.start >= 15) return false;
        delay = 60;
      }
      if (delay == null) return false;
      return Math.max(delay, state.error instanceof ApiError ? state.error.retryAfter ?? 0 : 0) * 1000;
    },
  });
  const row = query.data;
  useEffect(() => {
    if (row?.status === "ready") releaseReady(job);
  }, [job, row?.status, releaseReady]);
  const done = row && row.status !== "running" && row.status !== "waiting";
  const retryable = !!row && canCreateAgain(row);
  const failedStart = retryable && !!row.agent_id;
  const checkFirst = !failedStart && !!(row?.check_first || row?.slot_reason || row?.reason === "creation_cancellation_unavailable" ||
    (row?.agent_id && row.status !== "ready" && done));
  const again = !fromList && retryable;
  const expired = row?.status === "failed" && row.reason === "expired" && !checkFirst;
  const { user, revision, workspace } = board;
  useEffect(() => {
    if (!done) return;
    for (const list of ["agents", "connections", "cma-agents"])
      void client.invalidateQueries({ queryKey: [...accountKey({ user, revision }), workspace, list] });
  }, [client, done, row?.agent_id, user, revision, workspace]);
  const refusedCancel = action.error instanceof ApiError && action.error.status === 409 && action.variables === null;
  const error = query.error ?? (row?.reason === "cma_agent_deleted" && deletedOnReview(action.error) ? null : action.error);
  const limited = useRetryAfter(error);
  const busy = query.isFetching || action.isPending || limited;
  return <section className="space-y-3 type-body [overflow-wrap:anywhere]">
    {row ? <>
      <StepTitle key={[row.status, row.action].join()}>
        {row.reason === "session_review_required" ? t("Continue") : row.action === "review" ? t("Review permission") : row.action === "sign_in" ? t("Sign in to CMA") : statusLabel(row.status)}
      </StepTitle>
      <p className="type-body-strong"><bdi>{row.name}</bdi></p>
      {(row.status === "failed" || row.status === "cancelled") && row.agent_id && <p>{t("CMA agent ID")} · <bdi>{row.agent_id}</bdi></p>}
      <div role="status" className="space-y-1">
        {!done && <p>{observed(row)} {phaseLabel(row.phase)}</p>}
        {row.status === "ready" && <p className="text-done">{t("Your agent is ready to take work.")}</p>}
        {expired && <p>{t("Request expired")}</p>}
        {row.status === "cancelled" && <p>{row.agent_id ? t("CMA reported an agent. Linking stopped.")
          : row.reason === "creation_cancellation_unavailable" ? t("Linking stopped. Creation may still finish in CMA.") : t("Cancelled")}</p>}
        {row.expires_at && row.permission === "granted" && <p>{row.reason === "expired"
          ? t("Access was granted until {{date}}.", { date: when(row.expires_at) })
          : t("Permission ends {{date}}.", { date: when(row.expires_at) })}</p>}
        {done && row.permission === "unknown" && row.reason !== "cma_link_changed" && row.reason !== "cma_agent_deleted"
          && <p>{t("We couldn’t verify access. Check the agent’s link.")}</p>}
        {row.slot_reason && <p>{reason(row.slot_reason)}</p>}
      </div>
      <p className="tabular-nums">{t("Time elapsed · {{seconds}} s", { seconds: row.elapsed_seconds })}</p>
      {failedStart ? <FailedStart board={board} /> : row.status === "failed" && !expired && <p role="alert">{row.reason === "expired" && row.agent_id
        ? t("{{name}} exists in CMA. Setup timed out.", { name: row.name })
        : reason(row.reason) ?? t("Check CMA before trying again.")}</p>}
      {row.status === "waiting" && row.action === "allow" && (row.consent || row.login_url) && <div className="space-y-2">
        {row.consent ? <>
          <CmaConsentTerms consent={row.consent} />
          <Button variant="primary" disabled={busy || !!query.error}
            onClick={() => row.consent && action.mutate(row.consent.review)}>
            {row.consent.replaces_all ? t("Allow only these") : t("Allow")}
          </Button>
        </> : <div role="alert">
          <p>{t("We couldn’t verify the services for this Sandbox. Refresh to review access.")}</p>
          <Button disabled={busy} onClick={() => void query.refetch()}>{t("Refresh")}</Button>
        </div>}
        <CmaSignInOption login={row.login_url} consent={row.consent} />
      </div>}
      {row.status === "waiting" && row.action === "sign_in" && <div className="space-y-2">
        <p>{t("CMA continues automatically after you sign in.")}</p>
        {row.login_url ? <Button asChild variant="primary">
          <a href={row.login_url} target="_blank" rel="noreferrer">{t("Sign in to CMA")}</a>
        </Button> : <div role="alert">
          <p>{t("Couldn’t confirm the status with CMA. Refresh before trying again.")}</p>
          <Button disabled={busy} onClick={() => void query.refetch()}>{t("Refresh")}</Button>
        </div>}
      </div>}
      {row.action === "review" && <Permission board={board} row={row} busy={busy} confirm={action.mutate} />}
    </> : !error && <p role="status">{t("Loading…")}</p>}
    {error && <div role="alert">
      <p>{notice(error)}</p>
      <Button disabled={busy} onClick={() => { action.reset(); void query.refetch(); }}>{t("Refresh")}</Button>
    </div>}
    {checkFirst && (!row?.agent_id || row.reason === "cma_creation_failed" || row.reason === "sandbox_limit_reached") &&
      <p className="text-ask">{t("An agent may already exist in CMA. Check “Use one I already have” before creating another.")}</p>}
    <div className="flex flex-wrap justify-end gap-2">
      {row?.can_cancel && <Button disabled={action.isPending || limited} variant="secondary" onClick={() => action.mutate(null)}>{t("Cancel")}</Button>}
      <Button disabled={action.isPending} onClick={() => back(again, !again)}>{again ? t("Create again") : t("Back")}</Button>
    </div>
    {(checkFirst || refusedCancel) && existing}
  </section>;
}
