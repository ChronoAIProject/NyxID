import { useEffect } from "react";
import { useInfiniteQuery, useQueryClient } from "@tanstack/react-query";
import { z } from "zod";
import { cardLinesSchema } from "@/schemas/assistant-nyxagent";
import { useFeature } from "@/hooks/use-feature-flag";
import { nyxBotQueryKeys } from "@/hooks/use-nyxbot-agents";
import { useNyxAgentLiveConnected } from "@/hooks/use-nyxagent-live-status";
import { api } from "@/lib/api-client";
import { FEATURE_FLAG } from "@/lib/feature-flags";
import { useAuthStore } from "@/stores/auth-store";
import {
  useApprovalRequests,
  useNotificationSettings,
} from "@/hooks/use-approvals";
import {
  toAssistantApprovalEntry,
  type AssistantApprovalEntry,
} from "@/lib/assistant/approvals";

const PENDING_APPROVALS_PAGE_SIZE = 50;
const APPROVAL_HISTORY_PAGE_SIZE = 50;

function usePendingApprovalRequests() {
  return useApprovalRequests(1, PENDING_APPROVALS_PAGE_SIZE, "pending");
}

const actionCardPage = z.object({
  cards: z.array(z.object({
    id: z.string().uuid(),
    title: z.string(),
    lines: cardLinesSchema.optional(),
    agent: z.string(),
    status: z.enum(["pending", "approved", "denied", "expired"]),
    created_at: z.string(),
    expires_at: z.string(),
    decided_at: z.string().nullable(),
    review_path: z.string().regex(/^\/assistant\?c=(nyxa-[a-f0-9]{32}&card=[a-f0-9-]{36}|nyxg-[a-f0-9]{32})$/),
  })),
  next_cursor: z.string().nullable(),
});

function useActionCards(status: "pending" | "history") {
  const client = useQueryClient();
  const live = useNyxAgentLiveConnected();
  const userId = useAuthStore((state) => state.user?.id);
  const engine = useFeature(FEATURE_FLAG.NYXAGENT_ENGINE);
  const enabled = Boolean(userId && engine);
  const query = useInfiniteQuery({
    queryKey: [...nyxBotQueryKeys.actionCards(userId), status],
    enabled,
    initialPageParam: null as string | null,
    queryFn: async ({ pageParam }) => {
      const params = new URLSearchParams({ status });
      if (pageParam) params.set("cursor", pageParam);
      return actionCardPage.parse(await api.get(`/assistant/nyxagent/action-cards?${params}`));
    },
    getNextPageParam: (page) => page.next_cursor,
    refetchOnMount: "always",
    refetchInterval: live ? false : 30_000,
  });
  const entries = enabled ? (query.data?.pages ?? []).flatMap((page) => page.cards.map((card) => ({
    requestId: `chat:${card.id}`,
    reviewPath: card.review_path,
    lines: card.lines,
    requestedAt: card.created_at,
    decidedAt: card.decided_at ?? (card.status === "expired" ? card.expires_at : null),
    requesterLabel: card.agent,
    block: {
      body: card.title,
      expires_at: card.expires_at,
      decision: card.status === "pending" ? null : card.status,
    },
  }))) : [];
  // Waiting is earliest-first. Lazy expiry may have no database write to
  // trigger a live event, so refresh both lists at that deadline.
  const expiry = status === "pending" ? entries[0]?.block.expires_at : undefined;
  useEffect(() => {
    if (!expiry) return;
    const timer = setTimeout(() => {
      void client.invalidateQueries({ queryKey: nyxBotQueryKeys.actionCards(userId) }, { cancelRefetch: false });
    }, Math.max(1000, Date.parse(expiry) - Date.now() + 100));
    return () => clearTimeout(timer);
  }, [client, expiry, userId]);
  return {
    entries,
    isLoading: enabled && query.isLoading,
    isError: enabled && query.isError,
    refetch: () => { if (enabled) void query.refetch(); },
    more: enabled && query.hasNextPage ? () => void query.fetchNextPage() : undefined,
    fetching: query.isFetching,
  };
}

export type ApprovalEntry = AssistantApprovalEntry | ReturnType<typeof useActionCards>["entries"][number];

export function useAssistantApprovals() {
  const settings = useNotificationSettings();
  const pendingQuery = usePendingApprovalRequests();
  const historyQuery = useApprovalRequests(1, APPROVAL_HISTORY_PAGE_SIZE);
  const waitingCards = useActionCards("pending");
  const historyCards = useActionCards("history");
  const grantDurationSec = settings.data
    ? settings.data.grant_expiry_days * 86_400
    : null;
  const pending: AssistantApprovalEntry[] = (
    pendingQuery.data?.requests ?? []
  ).map((request) => toAssistantApprovalEntry(request, grantDurationSec));
  const history: AssistantApprovalEntry[] = (historyQuery.data?.requests ?? [])
    .filter((request) => request.status !== "pending")
    .map((request) => toAssistantApprovalEntry(request, grantDurationSec));

  return {
    pending: [...pending, ...waitingCards.entries],
    history: [...history, ...historyCards.entries],
    waitingCards,
    historyCards,
    isLoading: pendingQuery.isLoading || historyQuery.isLoading || waitingCards.isLoading || historyCards.isLoading,
    isError: pendingQuery.isError || historyQuery.isError || waitingCards.isError || historyCards.isError,
    refetch: () => {
      void pendingQuery.refetch();
      void historyQuery.refetch();
      waitingCards.refetch();
      historyCards.refetch();
    },
  };
}

export function useAssistantWorkspaceCounts() {
  const pendingQuery = usePendingApprovalRequests();
  const waitingCards = useActionCards("pending");
  return {
    data: {
      artifacts: 0,
      pendingApprovals: (pendingQuery.data?.total ?? 0) + waitingCards.entries.length,
      morePending: Boolean(waitingCards.more),
    },
  };
}
