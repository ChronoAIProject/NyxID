import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useEffect, useEffectEvent } from "react";
import { ApiError } from "@/lib/api-error";
import { assistantJson } from "@/lib/assistant/assistant-http";
import { getAssistantIdentityRevision } from "@/lib/assistant/identity";
import { FEATURE_FLAG, userHasFeature } from "@/lib/feature-flags";
import { isWorkspaceReturnTo } from "@/lib/oauth";
import { isSpecialistRequest, workspaceRequest, type WorkspaceDecision, type WorkspaceRequest } from "@/schemas/workspace-request";
import { useAuthStore } from "@/stores/auth-store";

export function useWorkspaceRequest(id: string, popup = false) {
  const owner = useAuthStore(state => state.user?.id);
  const revision = getAssistantIdentityRevision();
  const client = useQueryClient();
  const queryKey = ["assistant", "workspace-request", owner, revision, id];
  const path = "/assistant/nyxagent/workspaces/requests/" + encodeURIComponent(id);

  function authorityGuard() {
    const { user, isAuthenticated } = useAuthStore.getState();
    if (!isAuthenticated || !user || user.id !== owner || revision !== getAssistantIdentityRevision()
      || !userHasFeature(user, FEATURE_FLAG.ASSISTANT_WORKSPACE_REQUESTS)) {
      throw new DOMException("Session ended", "AbortError");
    }
  }

  async function request(signal?: AbortSignal, body?: WorkspaceDecision) {
    const data = await assistantJson<unknown>(body ? path + "/decide" : path, {
      signal, authorityGuard, reportErrors: false,
      ...(body && { method: "POST", body }),
    });
    authorityGuard();
    const result = workspaceRequest.safeParse(data);
    if (!result.success || result.data.id !== id) throw new Error("Invalid review");
    return result.data;
  }

  const review = useQuery<WorkspaceRequest>({
    queryKey, gcTime: 0, retry: false, staleTime: Infinity,
    refetchInterval: query => !query.state.error && ((!popup && query.state.data?.status === "sending")
      || query.state.data?.status === "saved") ? 1500 : false,
    queryFn: async ({ signal }) => {
      const previous = client.getQueryData<WorkspaceRequest>(queryKey);
      const next = await request(signal);
      if (previous?.status === "waiting" && next.status === "waiting") {
        const sharing = next.requests.find(isSpecialistRequest);
        if (sharing && (previous.digest !== next.digest || previous.requests.find(isSpecialistRequest)?.changed)) {
          sharing.changed = true;
        }
      }
      return next;
    },
  });
  const decision = useMutation({
    mutationKey: queryKey, gcTime: 0, retry: false, networkMode: "always",
    mutationFn: (body: WorkspaceDecision) => request(undefined, body),
    onSuccess: async (next, input) => {
      if (next.status === "waiting" && input.decision !== "preview") await review.refetch();
      else client.setQueryData<WorkspaceRequest>(queryKey, current => current && next);
    },
    onError: async error => {
      if (error instanceof ApiError && error.status !== 404) await review.refetch();
    },
  });

  const deadline = review.data?.status === "waiting" ? review.data.expires_at : undefined;
  const refresh = useEffectEvent(() => {
    if (!client.isMutating({ mutationKey: queryKey })) void review.refetch({ cancelRefetch: false });
  });
  useEffect(() => {
    if (!deadline) return;
    window.addEventListener("focus", refresh);
    let timer = window.setTimeout(function checkDeadline() {
      refresh();
      timer = window.setTimeout(checkDeadline, 30_000);
    }, Math.max(0, Date.parse(deadline) - Date.now()));
    return () => {
      window.removeEventListener("focus", refresh);
      window.clearTimeout(timer);
    };
  }, [deadline]);

  function decide(body: WorkspaceDecision) {
    const current = review.data;
    if (!current || current.status !== "waiting" || client.isFetching({ queryKey })
      || client.isMutating({ mutationKey: queryKey }) || client.getQueryData(queryKey) !== current) return;
    decision.mutate(body);
  }

  const returnToApp = useMutation({
    retry: false, gcTime: 0, networkMode: "always",
    mutationFn: async () => {
      const expected = review.data?.return_to;
      const latest = await request();
      if (!expected || latest.return_to !== expected || latest.status === "waiting" ||
          latest.status === "expired" || !isWorkspaceReturnTo(expected)) throw new Error("unavailable");
      window.location.assign(expected);
    },
  });

  return { review, decision, decide, returnToApp };
}
