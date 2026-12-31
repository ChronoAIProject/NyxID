import { translateApp } from "../../i18n/appTranslation";
import { formatRelativeTimeFromMs } from "../../lib/time";
import { notificationRunTarget, workspaceAskFromRefs, workspaceAskUrl } from "../../lib/notifications/notificationDestination";
import {
  isNotificationKind,
  type AssistantNotification,
  type NotificationKind,
  type NotificationFilter,
  type NotificationSourceType,
  type NotificationSummary,
} from "./notificationContracts";

export const NOTIFICATION_KIND_LABEL: Record<NotificationKind, string> = {
  get automation_result() {
    return translateApp("Automation finished");
  },
  get automation_problem() {
    return translateApp("Automation needs attention");
  },
  get needs_decision() {
    return translateApp("Needs your decision");
  },
  get agent_update() {
    return translateApp("Agent update");
  },
  get chat_update() {
    return translateApp("Chat update");
  },
  get group_mention() {
    return translateApp("Mentioned you");
  },
};

export type NotificationTone = "default" | "warning" | "danger" | "success";

/** Search the same human-readable content the feed presents, including identities. */
export function notificationMatchesSearch(item: AssistantNotification, query: string): boolean {
  const normalize = (value: string) => value.normalize("NFKC").toLowerCase();
  const terms = normalize(query).trim().split(/\s+/u).filter(Boolean);
  if (!terms.length) return true;
  const text = normalize([
    notificationTitle(item),
    notificationSentence(item).text,
    notificationPreview(item),
    item.source.label,
    item.actor?.name,
    item.actor?.display_name,
    ...(item.participants ?? []).flatMap(actor => [actor.name, actor.display_name]),
    notificationContextLabel(item),
    item.platform,
  ].filter(Boolean).join(" "));
  return terms.every(term => text.includes(term));
}

export function notificationTone(kind: NotificationKind): NotificationTone {
  switch (kind) {
    case "automation_problem":
      return "danger";
    case "needs_decision":
      return "warning";
    case "automation_result":
      return "success";
    default:
      return "default";
  }
}

export function notificationBellLabel(
  unread: number,
  needsDecision: number,
  truncated = false,
): string {
  return translateApp(
    needsDecision === 1 ? "Notifications, {{unread}} unread, {{count}} needs your decision"
      : needsDecision > 1 ? "Notifications, {{unread}} unread, {{count}} need your decision"
      : unread > 0 ? "Notifications, {{unread}} unread" : "Notifications",
    { unread: truncated && unread > 0 ? `${unread}+` : unread, count: needsDecision },
  );
}

export const NOTIFICATION_BADGE_CAP = 99;
/** Bell badge text: empty when nothing is unread, capped at "99+". */
export function notificationBadge(unread: number, truncated = false): string {
  if (!Number.isFinite(unread) || unread <= 0) return "";
  return unread > NOTIFICATION_BADGE_CAP
    ? `${NOTIFICATION_BADGE_CAP}+`
    : `${Math.floor(unread)}${truncated ? "+" : ""}`;
}

/** Coalesced rows say how many updates arrived since the row was opened. */
export function notificationCountLabel(count: number): string | null {
  return Number.isFinite(count) && count > 1
    ? translateApp("{{count}} new", { count: Math.floor(count) })
    : null;
}

export function notificationTitle(
  item: Pick<AssistantNotification, "title" | "kind" | "source">,
): string {
  const title = item.title.trim();
  if (title) return title;
  const label = item.source.label?.trim();
  return label || NOTIFICATION_KIND_LABEL[item.kind];
}

/** Completed runs can carry an empty-result marker in their stored reply. */
export function notificationPreview(item: AssistantNotification): string {
  if (item.reason?.startsWith("workspace_"))
    return workspaceQuestion(item.reason.slice("workspace_".length), item.preview);
  if (item.kind === "automation_result") {
    const preview = item.preview.trim();
    if (!preview || preview === "无（建设中，未发送）") return "";
  }
  return item.preview;
}

export function notificationTime(iso: string, now = Date.now()): string {
  const at = Date.parse(iso);
  return Number.isFinite(at) ? formatRelativeTimeFromMs(at, now, "") : "";
}

/** A decision card is still waiting for the owner. */
export function notificationPending(
  item: Pick<AssistantNotification, "kind" | "resolved">,
): boolean {
  return item.kind === "needs_decision" && !item.resolved;
}

export function notificationAccessibilityLabel(
  item: AssistantNotification,
  now = Date.now(),
): string {
  const parts = [
    item.actor ? notificationSentence(item).text : notificationTitle(item),
  ];
  const preview = notificationPreview(item);
  if (preview) parts.push(preview);
  const time = notificationTime(item.updated_at, now);
  if (time) parts.push(time);
  const count = notificationCountLabel(item.count);
  if (count) parts.push(count);
  if (notificationPending(item)) parts.push(translateApp("needs your decision"));
  if (!item.read) parts.push(translateApp("unread"));
  return parts.join(", ");
}

const CONVERSATION_ID = /^nyxa-[a-f0-9]{32}$/;
const GROUP_ID = /^nyxg-[a-fA-F0-9]{32}$/;
const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
/** Agent ids are opaque to the app; only the shape of a query value is checked. */
const AGENT_ID = /^[A-Za-z0-9][A-Za-z0-9._:-]{0,127}$/;
const CARD_ID = /^[A-Za-z0-9][A-Za-z0-9._:-]{0,127}$/;

export type NotificationTarget =
  /** A thread (`conversationId`), optionally focused on one decision card,
   * or an agent's latest thread when only `agentId` is known. */
  | {
      kind: "chat";
      conversationId?: string;
      agentId?: string;
      acknowledgementId?: string;
      openLatest?: boolean;
    }
  | { kind: "group"; groupId: string }
  /** The agent's details page, where its Connected channels are listed. */
  | { kind: "agent"; agentId: string }
  | { kind: "automation"; triggerId: string }
  | { kind: "automationRun"; triggerId: string; runId: string }
  | { kind: "automations"; agentId?: string }
  | { kind: "workspaceAsk"; url: string }
  | { kind: "none" };

/**
 * Where a canonical server link points. Only a relative link or one on a
 * first-party frontend origin is read; anything else (another origin,
 * credentials, a fragment, an unknown page) yields null so the caller can
 * fall back to the row's own references. Mirrors `AssistantPage` on the
 * server: `?c=` names a thread or crew, `?card=` a decision card,
 * `?agent=&details=` an agent's details, `/assistant/automations` the
 * automations list.
 */
export function notificationLinkTarget(
  href: string | null | undefined,
  frontendUrls: string | readonly string[],
): NotificationTarget | null {
  if (!href) return null;
  const origins: string[] = [];
  for (const value of typeof frontendUrls === "string"
    ? [frontendUrls]
    : frontendUrls) {
    try {
      const origin = new URL(value).origin;
      if (
        /^https?:$/.test(new URL(value).protocol) &&
        !origins.includes(origin)
      )
        origins.push(origin);
    } catch {
      // Unset or malformed configured origins trust nothing.
    }
  }
  let url: URL;
  try {
    // Without a trusted origin only relative links can be read; an absolute
    // link then resolves to the placeholder origin and is rejected below.
    url = new URL(href, origins[0] ?? "https://native.nyxid.invalid/");
  } catch {
    return null;
  }
  if (
    !/^https?:$/.test(url.protocol) ||
    !origins.includes(url.origin) ||
    url.username ||
    url.password ||
    url.hash
  )
    return null;
  const search = url.searchParams;
  const ask = workspaceAskUrl(url.pathname, search, origins[0] ?? url.origin);
  if (ask) return { kind: "workspaceAsk", url: ask };
  if (/^\/(?:assistant\/)?automations\/?$/.test(url.pathname)) {
    const agentId = search.get("agent") ?? search.get("agentId");
    return agentId && AGENT_ID.test(agentId)
      ? { kind: "automations", agentId }
      : { kind: "automations" };
  }
  if (!/^\/assistant\/?$/.test(url.pathname)) return null;
  if (search.has("panel")) return null;
  const c = search.get("c");
  const agentId = search.get("agent");
  if (c) {
    if (GROUP_ID.test(c)) return { kind: "group", groupId: c };
    if (!CONVERSATION_ID.test(c)) return null;
    const card = search.get("card");
    return {
      kind: "chat",
      conversationId: c,
      ...(agentId && AGENT_ID.test(agentId) ? { agentId } : {}),
      ...(card && CARD_ID.test(card) ? { acknowledgementId: card } : {}),
    };
  }
  const g = search.get("g");
  if (g) return GROUP_ID.test(g) ? { kind: "group", groupId: g } : null;
  if (!agentId || !AGENT_ID.test(agentId)) return null;
  if (search.has("details")) return { kind: "agent", agentId };
  return { kind: "chat", agentId, openLatest: true };
}

/** The destination a row's own references name, without reading its link. */
export function notificationRefsTarget(
  source: AssistantNotification["source"],
  frontend?: string,
): NotificationTarget {
  if (source.type === "workspace_ask") {
    const url = frontend && source.ask_id &&
      workspaceAskFromRefs(source.id, source.ask_id, source.work_item_id, frontend);
    return url ? { kind: "workspaceAsk", url } : { kind: "none" };
  }
  // Conversation and channel-chat rows are keyed by their thread id.
  const conversationId =
    source.conversation_id ??
    (source.type === "conversation" || source.type === "channel_chat"
      ? source.id
      : null);
  if (conversationId && CONVERSATION_ID.test(conversationId))
    return {
      kind: "chat",
      conversationId,
      agentId: source.agent_id ?? undefined,
    };
  if (source.type === "group" || source.type === "collaboration_group") {
    const groupId = source.group_id ?? source.id;
    if (GROUP_ID.test(groupId)) return { kind: "group", groupId };
  }
  if (source.type === "trigger") {
    const triggerId = source.trigger_id ?? source.id;
    return UUID.test(triggerId)
      ? { kind: "automation", triggerId }
      : { kind: "automations" };
  }
  return { kind: "none" };
}

/**
 * An automation run takes precedence over its thread. Otherwise the server's
 * canonical link decides first, so a row
 * whose references name nothing the app can open (an organization bot's
 * public transcript, keyed by a hidden thread) still lands on its exact
 * page. The references remain the fallback for links the app cannot read
 * and refine a generic automations link to the run's own trigger.
 */
export function notificationTarget(
  item: Pick<AssistantNotification, "source"> & {
    kind?: NotificationKind;
    url?: string | null;
  },
  frontendUrls: string | readonly string[] = [],
): NotificationTarget {
  const { source, kind } = item;
  if (source.type === "trigger") {
    const run = notificationRunTarget(kind, source.trigger_id ?? source.id, source.run_id);
    if (run) return run;
  }
  const refs = notificationRefsTarget(source, typeof frontendUrls === "string" ? frontendUrls : frontendUrls[0]);
  const link = notificationLinkTarget(item.url, frontendUrls);
  if (!link || link.kind === "none") return refs;
  if (link.kind === "automations" && refs.kind === "automation") return refs;
  if (
    link.kind === "chat" &&
    !link.agentId &&
    refs.kind === "chat" &&
    refs.agentId
  )
    return { ...link, agentId: refs.agentId };
  return link;
}

const GROUP_TYPES: readonly NotificationSourceType[] = [
  "group",
  "collaboration_group",
];

/** Unread counts per visible thread and crew, derived once from a summary. */
export type NotificationMarkers = {
  conversations: Readonly<Record<string, number>>;
  groups: Readonly<Record<string, number>>;
};
export const EMPTY_NOTIFICATION_MARKERS: NotificationMarkers = Object.freeze({
  conversations: Object.freeze({}),
  groups: Object.freeze({}),
});

/**
 * The summary attributes unread rows to sources. A thread owns its own rows
 * plus the channel and automation rows that name it as their
 * `conversation_id`, matching what a source read on that thread clears; a
 * crew owns its group and collaboration rows. Built once per summary so
 * every sidebar row reads a map instead of scanning.
 */
export function notificationMarkers(
  summary: Pick<NotificationSummary, "by_source"> | undefined,
): NotificationMarkers {
  if (!summary?.by_source.length) return EMPTY_NOTIFICATION_MARKERS;
  const conversations: Record<string, number> = {};
  const groups: Record<string, number> = {};
  const add = (map: Record<string, number>, id: string, unread: number) => {
    if (unread > 0) map[id] = (map[id] ?? 0) + unread;
  };
  for (const entry of summary.by_source) {
    if (GROUP_TYPES.includes(entry.source_type)) {
      add(groups, entry.id, entry.unread);
      continue;
    }
    if (entry.conversation_id)
      add(conversations, entry.conversation_id, entry.unread);
    if (
      entry.source_type === "conversation" &&
      entry.id !== entry.conversation_id
    )
      add(conversations, entry.id, entry.unread);
  }
  return { conversations, groups };
}

/** Unread rows the summary attributes to one visible thread or group. */
export function unreadForSource(
  summary: Pick<NotificationSummary, "by_source"> | undefined,
  type: "conversation" | "group",
  id: string,
): number {
  const markers = notificationMarkers(summary);
  return (type === "group" ? markers.groups : markers.conversations)[id] ?? 0;
}

function asNonEmptyString(value: unknown): string | null {
  if (typeof value !== "string") return null;
  const trimmed = value.trim();
  return trimmed.length > 0 ? trimmed : null;
}

/** The closed kind a push payload names, or null for every other push. */
export function notificationKindFromPushData(
  data: unknown,
): NotificationKind | null {
  if (!data || typeof data !== "object") return null;
  const type = asNonEmptyString((data as { type?: unknown }).type);
  return isNotificationKind(type) ? type : null;
}

/** The notification a push tap identifies, so the app can mark it read. */
export function notificationIdFromPushData(data: unknown): string | null {
  if (!data || typeof data !== "object") return null;
  const payload = data as {
    notification_id?: unknown;
    notificationId?: unknown;
  };
  return (
    asNonEmptyString(payload.notification_id) ??
    asNonEmptyString(payload.notificationId)
  );
}

export function workspaceNames(
  sender: string, title: string,
  source: { sender_fallback?: boolean; title_fallback?: boolean },
  t = translateApp,
) {
  const actor = !source.sender_fallback ? sender
    : sender === "A workspace agent" ? t("A workspace agent")
    : sender === "A workspace member" ? t("A workspace member")
    : t("The workspace");
  const target = source.title_fallback ? title.replace(/^Workspace/, t("Workspace")) : title;
  return { actor, target };
}

export function workspaceQuestion(kind: string, question: string, t = translateApp) {
  if (kind === "unavailable") return t("Workspace details unavailable");
  if (kind === "review") return t("Review the result");
  if (kind === "routing") return t("Choose a worker");
  if (kind === "decision") return t("Decision needed");
  return question;
}

/** One client-owned action vocabulary for rows, accessibility and tests. */
export function notificationSentence(item: AssistantNotification) {
  const name =
    item.actor?.display_name?.trim() ||
    item.actor?.name ||
    item.title ||
    "NyxID";
  const { actor, target } = workspaceNames(name, item.source.label?.trim() || "", item.source);
  let action: string;
  let showTarget = true;
  switch (item.kind) {
    case "automation_result":
      action = translateApp("finished");
      showTarget = false;
      break;
    case "automation_problem":
      action =
        item.outcome === "paused"
          ? translateApp("was paused")
          : item.outcome === "delivery_failed" ||
              item.reason === "result_delivery_failed"
            ? translateApp("could not deliver its result")
            : item.outcome === "skipped"
              ? translateApp("was skipped")
              : "failed";
      showTarget = false;
      break;
    case "needs_decision":
      action = item.resolved
        ? translateApp("closed a decision in")
        : translateApp("needs your decision in");
      break;
    case "agent_update":
      action =
        item.outcome === "failed"
          ? translateApp("could not finish in")
          : item.actor?.kind === "specialist" && !item.source.group_id
            ? translateApp("reported back in")
            : translateApp("replied in");
      break;
    case "chat_update":
      action = translateApp("replied in");
      break;
    case "group_mention":
      action = translateApp("mentioned you in");
      break;
  }
  // Old servers have no actor field. Preserve their complete title during rollout.
  if (!item.actor) {
    const title = notificationTitle(item);
    return { actor: title, action: "", target: "", platform: "", text: title };
  }
  const platform =
    item.kind === "chat_update" && item.platform
      ? notificationPlatformLabel(item.platform)
      : "";
  const shownTarget = showTarget ? target : "";
  if (!shownTarget && item.kind === "needs_decision")
    action = item.resolved ? translateApp("closed a decision")
      : translateApp("needs your decision");
  const suffix = platform ? translateApp("on {{platform}}", { platform: platform })
    : "";
  return {
    actor,
    action,
    target: shownTarget,
    platform: suffix,
    text: [actor, action, shownTarget, suffix].filter(Boolean).join(" "),
  };
}

export function notificationPlatformLabel(platform: string): string {
  const names: Record<string, string> = {
    lark: "Lark",
    telegram: "Telegram",
    discord: "Discord",
    slack: "Slack",
    whatsapp: "WhatsApp",
    feishu: "Feishu",
    wecom: "WeCom",
    dingtalk: "DingTalk",
    teams: "Teams",
  };
  return names[platform] ?? platform;
}

/** Extra source context, never a second copy of the sentence target. */
export function notificationContextLabel(item: AssistantNotification): string | null {
  if (item.source.type === "workspace_ask") return null;
  const target = notificationSentence(item).target;
  const agent = item.actor?.type === "agent" ? item.actor : undefined;
  const agentName = agent?.display_name?.trim() || agent?.name.trim() || "";
  let context = item.source.label?.trim() || "";
  if (item.kind === "chat_update") {
    // Channel titles already contain the live bot label followed by the exact chat label.
    const suffix = context ? ` · ${context}` : "";
    context = item.source.channel_id && suffix && item.title.endsWith(suffix)
      ? item.title.slice(0, -suffix.length).trim()
      : agentName;
  } else if (item.kind === "automation_result" || item.kind === "automation_problem") {
    // An automation identity names the trigger, not the agent that ran it.
    context = agentName;
  }
  return context && context !== target ? context : null;
}

export function notificationFilterCount(
  summary: NotificationSummary | undefined,
  filter: NotificationFilter,
): number {
  if (filter === "all") return summary?.unread_count ?? 0;
  if (filter === "needs_you") return summary?.needs_decision_count ?? 0;
  const kinds: NotificationKind[] =
    filter === "automations"
      ? ["automation_result", "automation_problem"]
      : ["agent_update", "chat_update", "group_mention"];
  return kinds.reduce(
    (total, kind) => total + (summary?.by_kind?.[kind] ?? 0),
    0,
  );
}
