import { useEffect } from "react";
import { useQueryClient, type QueryClient, type QueryKey } from "@tanstack/react-query";
import { nyxBotQueryKeys } from "@/hooks/use-nyxbot-agents";
import { nyxBotGroupKeys } from "@/hooks/use-nyxbot-groups";
import { notificationQueryKeys } from "@/hooks/use-assistant-notifications";
import { listenNyxAgentLive, type NyxAgentLiveEvent } from "@/lib/assistant/nyxagent-live";
import type { NyxAgentHistory } from "@/schemas/assistant-nyxagent";
import { useAuthStore } from "@/stores/auth-store";

/** The open thread or group refreshes this quickly after a change. */
const FAST_FLUSH_MS = 150;
const ACTIVITY_FLUSH_MS = 1000;
/** Lists (threads, agents, groups, channels) refresh at most this often. */
const LIST_FLUSH_MS = 2000;

export interface NyxAgentLiveRefresh {
  /** The thread or group transcript that changed. */
  readonly now: QueryKey[];
  /** Lists whose rows changed; refreshed at most every two seconds. */
  readonly lists: QueryKey[];
  readonly activity?: true;
}

/**
 * The queries a live event makes stale. `seen` remembers each thread's
 * running turn and message count, so a tool-activity write refreshes
 * the transcript and activity projection without reloading the rosters.
 */
export function nyxAgentLiveRefresh(
  userId: string,
  event: NyxAgentLiveEvent,
  seen: Map<string, string>,
): NyxAgentLiveRefresh {
  const groupList = [...nyxBotGroupKeys.all(userId), "list"];
  const actionCards = nyxBotQueryKeys.actionCards(userId);
  switch (event.type) {
    case "conversation": {
      const signature = `${event.turn_id ?? ""}:${String(event.messages)}`;
      const listsChanged = event.title_changed || seen.get(event.id) !== signature;
      seen.set(event.id, signature);
      if (event.group_id) {
        // A hidden group member thread: only its group shows it.
        return {
          now: [nyxBotGroupKeys.messages(userId, event.group_id)],
          activity: true,
          lists: listsChanged ? [groupList, nyxBotQueryKeys.agents(userId)] : [],
        };
      }
      return {
        now: [nyxBotQueryKeys.history(userId, event.id), nyxBotQueryKeys.proposals(userId, event.id)],
        activity: true,
        lists: listsChanged
          ? [nyxBotQueryKeys.threads(userId), nyxBotQueryKeys.agents(userId)]
          : [],
      };
    }
    case "workspace":
      return {
        now: [
          nyxBotQueryKeys.history(userId, event.id),
          nyxBotQueryKeys.proposals(userId, event.id),
          [...nyxBotQueryKeys.root(userId), "workspace-card", event.id],
          [...nyxBotQueryKeys.root(userId), "workspace-pending"],
        ],
        lists: [],
      };
    case "group":
      return {
        now: [nyxBotGroupKeys.messages(userId, event.id)],
        lists: [groupList, actionCards],
        activity: true,
      };
    case "channel_thread":
      return { now: [], lists: [nyxBotQueryKeys.channelChats(userId, event.channel_id), nyxBotQueryKeys.threads(userId)] };
    case "channels":
      return {
        now: [],
        lists: [nyxBotQueryKeys.channels(userId), nyxBotQueryKeys.agents(userId)],
      };
    case "settings":
      return { now: [nyxBotQueryKeys.settings(userId)], lists: [] };
    case "notification":
      // The bell and an open feed follow at once; identifiers only.
      return {
        now: [notificationQueryKeys.root(userId)],
        lists: [],
        activity: true,
      };
    case "approvals":
      return {
        now: [
          ["approvals", "requests"],
          ["approvals", "grants"],
          actionCards,
          nyxBotQueryKeys.histories(userId),
        ],
        lists: [],
      };
    case "ready":
    case "resync":
      // (Re)connected or events were missed: re-read everything.
      seen.clear();
      return { now: [nyxBotQueryKeys.root(userId)], lists: [], activity: true };
  }
}

/** One app-wide handler, however many components ask for live updates. */
let active:
  | { client: QueryClient; userId: string; users: number; stop: () => void }
  | undefined;

function start(client: QueryClient, userId: string) {
  const seen = new Map<string, string>();
  const activityKey = nyxBotQueryKeys.activity(userId);
  let activityTimer: ReturnType<typeof setTimeout> | undefined;
  let retryUnavailable = false;
  let deferredActivity: Promise<unknown> | undefined;
  const deferredFetches = new WeakSet<Promise<unknown>>();
  let stopped = false;
  type Refresh = { key: QueryKey; skipSetup: boolean };
  const pending = { now: new Map<string, Refresh>(), lists: new Map<string, Refresh>() };
  // Connections can alternate between replicas. Each cursor is valid
  // only until that replica sees another change for this owner.
  const workspaceCursors = new Set<string>();
  const wake = new Set<string>();
  function queue(batch: Map<string, Refresh>, key: QueryKey, skipSetup = false) {
    const id = JSON.stringify(key);
    if (!skipSetup || !batch.has(id)) batch.set(id, { key, skipSetup });
  }
  const timers: { now?: ReturnType<typeof setTimeout>; lists?: ReturnType<typeof setTimeout> } =
    {};
  const scheduleActivity = () => {
    if (stopped) return;
    activityTimer ??= setTimeout(flushActivity, ACTIVITY_FLUSH_MS);
  };
  function flushActivity() {
    activityTimer = undefined;
    const activity = client
      .getQueryCache()
      .find({ queryKey: activityKey, exact: true });
    const inFlight =
      activity?.state.fetchStatus === "fetching" ? activity.promise : undefined;
    if (inFlight) {
      if (deferredActivity !== inFlight) {
        deferredActivity = inFlight;
        const refresh = () => {
          if (stopped || deferredActivity !== inFlight) return;
          deferredActivity = undefined;
          scheduleActivity();
        };
        void inFlight.then(refresh, refresh);
      }
      return;
    }
    const shouldRetry = retryUnavailable;
    retryUnavailable = false;
    if (activity?.state.data === null) {
      if (shouldRetry)
        void client.resetQueries({ queryKey: activityKey, exact: true });
      return;
    }
    void client.invalidateQueries(
      { queryKey: activityKey, exact: true },
      { cancelRefetch: false },
    );
  }
  const scheduleFlush = (which: "now" | "lists") => {
    if (stopped) return;
    timers[which] ??= setTimeout(
      () => flush(which),
      which === "now" ? FAST_FLUSH_MS : LIST_FLUSH_MS,
    );
  };
  const flush = (which: "now" | "lists") => {
    timers[which] = undefined;
    const batch = [...pending[which].values()];
    pending[which].clear();
    for (const { key, skipSetup } of batch) {
      const filters = {
        queryKey: key,
        ...(key.length === 3
          ? { predicate: (query: { queryKey: QueryKey; meta?: Record<string, unknown>; state: { status: string } }) =>
              query.queryKey[3] !== activityKey[3] && !(skipSetup && query.meta?.workspaceSetup && query.state.status === "success") }
          : {}),
      };
      // If a matching query is already mid-flight (e.g. a pre-decision history
      // poll), do not cancel it — defer one follow-up refresh until it settles.
      if (which === "now") {
        for (const query of client.getQueryCache().findAll(filters)) {
          const inFlight = query.state.fetchStatus === "fetching" ? query.promise : undefined;
          if (inFlight && !deferredFetches.has(inFlight)) {
            deferredFetches.add(inFlight);
            const retry = () => {
              if (stopped) return;
              queue(pending.now, key, skipSetup);
              scheduleFlush("now");
            };
            void inFlight.then(retry, retry);
          }
        }
      }
      // Never cancel a refresh already on its way: bursts would starve it.
      void client.invalidateQueries(filters, { cancelRefetch: false });
    }
    if (which === "now") {
      // Enable a dormant list after invalidation so a new button starts
      // one read without waiting for the history request to settle.
      for (const id of wake) {
        client.setQueriesData<NyxAgentHistory>(
          { queryKey: nyxBotQueryKeys.history(userId, id) },
          page => page?.workspace_cards === false ? { ...page, workspace_cards: true } : page,
        );
      }
      wake.clear();
    }
  };
  const stop = listenNyxAgentLive((event) => {
    if (event.type === "workspace") wake.add(event.id);
    const refresh = nyxAgentLiveRefresh(userId, event, seen);
    if (event.type === "ready" || event.type === "resync")
      retryUnavailable = true;
    if (refresh.activity) scheduleActivity();
    const resumed = event.type === "ready" && !!event.workspace_cursor && workspaceCursors.has(event.workspace_cursor);
    if (event.type === "resync" || event.type === "workspace" ||
        (event.type === "ready" && (!event.workspace_cursor || (!resumed && workspaceCursors.size >= 16)))) {
      workspaceCursors.clear();
    }
    if ((event.type === "ready" || event.type === "workspace") && event.workspace_cursor) {
      workspaceCursors.add(event.workspace_cursor);
    }
    for (const key of refresh.now) queue(pending.now, key, resumed);
    for (const key of refresh.lists) queue(pending.lists, key);
    if (pending.now.size) scheduleFlush("now");
    if (pending.lists.size) scheduleFlush("lists");
  });
  return () => {
    stopped = true;
    stop();
    if (timers.now) clearTimeout(timers.now);
    if (timers.lists) clearTimeout(timers.lists);
    if (activityTimer) clearTimeout(activityTimer);
  };
}

/** Refresh NyxBot views when NyxID says something changed. */
export function useNyxAgentLive(enabled: boolean) {
  const queryClient = useQueryClient();
  const userId = useAuthStore((state) => state.user?.id);
  useEffect(() => {
    if (!enabled || !userId) return;
    if (active && (active.client !== queryClient || active.userId !== userId)) {
      active.stop();
      active = undefined;
    }
    active ??= { client: queryClient, userId, users: 0, stop: start(queryClient, userId) };
    const mine = active;
    mine.users += 1;
    return () => {
      mine.users -= 1;
      if (mine.users === 0 && active === mine) {
        mine.stop();
        active = undefined;
      }
    };
  }, [enabled, userId, queryClient]);
}
