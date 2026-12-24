import type { ChannelBotNotice } from "@/schemas/assistant-nyxagent";
import { translateUi } from "@/i18n/use-ui-translation";
import { passReason, workspaceQuestionPath } from "./workspace-question";
import { getProviderBrand } from "@/lib/provider-branding";
import type {
  AssistantAgent,
  AssistantGroup,
  AssistantGroupMember,
  AssistantAgentKind,
  NyxAgentAccessMode,
  NyxAgentActionConfirmation,
  NyxAgentModel,
} from "@/schemas/assistant-nyxagent";
import type { Conversation } from "@/types/assistant";

export const GALLERY_SKILL_NOTICE = "Started a skill from the NyxBot template gallery.";

const PLATFORM_NAMES: Readonly<Record<string, string>> = {
  "telegram-new": "Telegram",
  whatsapp: "WhatsApp",
  x: "X",
  get aurinko() { return translateUi("Email"); },
};

/** Display name of a channel platform id ("telegram" -> "Telegram"). */
export function channelPlatformName(platform: string): string {
  const known = PLATFORM_NAMES[platform] ?? getProviderBrand(platform).label;
  if (known) return known;
  return platform ? platform.charAt(0).toUpperCase() + platform.slice(1) : translateUi("Channel");
}

/** A channel chat's name, or what kind of chat it is when unnamed. */
export function channelChatTitle(
  kind: string | null | undefined,
  title: string | null | undefined,
  platform: string,
): string {
  if (title) return title;
  const name = channelPlatformName(platform);
  if (kind === "private") return translateUi("Private {{name}} chat", { name });
  if (kind === "channel") return translateUi("{{name}} channel", { name });
  return kind === "group" ? translateUi("{{name}} group", { name }) : translateUi("{{name}} chat", { name });
}

/** An agent's threads through one channel bot, newest first. */
export interface ChannelThreadGroup {
  /** The channel bot connection, or `platform:<id>` for older threads. */
  readonly key: string;
  readonly platform: string;
  readonly label: string;
  readonly threads: readonly Conversation[];
}

/**
 * Split an agent's threads (newest first) into its own threads and one group
 * per channel bot, ordered by each bot's newest thread.
 */
export function splitChannelThreads(threads: readonly Conversation[]): {
  readonly own: readonly Conversation[];
  readonly bots: readonly ChannelThreadGroup[];
} {
  const own: Conversation[] = [];
  const bots = new Map<string, { platform: string; label?: string; threads: Conversation[] }>();
  for (const thread of threads) {
    const channel = thread.channel;
    if (!channel) {
      own.push(thread);
      continue;
    }
    const key = channel.channel_agent_id ?? `platform:${channel.platform}`;
    const group = bots.get(key) ?? { platform: channel.platform, threads: [] };
    group.label ??= channel.bot_label ?? undefined;
    group.threads.push(thread);
    bots.set(key, group);
  }
  return {
    own,
    bots: [...bots].map(([key, group]) => ({
      key,
      platform: group.platform,
      label: group.label ?? translateUi("{{platform}} bot", { platform: channelPlatformName(group.platform) }),
      threads: group.threads,
    })),
  };
}

export const AGENT_STATUS_LABEL = {
  get running() { return translateUi("Working"); },
  get idle() { return translateUi("Idle"); },
  get destroyed() { return translateUi("Destroyed"); },
} as const;

// "NyxID events (authored by NyxID; ...):" -- the parenthetical has changed
// wording over time, so any NyxID events header is stripped.
const EVENT_HEADER = /^NyxID events[^:\n]*:\s*/;

/**
 * The individual notices of a server-authored `event` message. The server
 * indents continuation lines, leaving unindented `- ` lines as boundaries.
 * Old rows use quote balancing, with known event openers recovering from
 * excerpts whose closing quote was truncated by the server.
 * Text without the events header (an automation's instruction) is one notice.
 */
export function eventNotices(text: string): string[] {
  if (!EVENT_HEADER.test(text)) return [text.trim()];
  const indented = text.match(EVENT_HEADER)?.[0].includes("continuation lines are indented");
  const notices: string[] = [];
  const lines = text.replace(EVENT_HEADER, "").split("\n");
  let remainingQuotes = (lines.join("\n").match(/"/g) ?? []).length;
  for (const line of lines) {
    const current = notices.at(-1);
    const insideQuote = current !== undefined && (current.match(/"/g)?.length ?? 0) % 2 === 1;
    const knownEvent = /^- (?:Specialist |The user |NyxBot |Asynchronous service operation|Skill |The owner |The \S+ channel bot )/.test(line);
    if (/^- /.test(line) && (indented || !insideQuote || (knownEvent && remainingQuotes === 0))) notices.push(line.slice(2).trim());
    else if (current === undefined) notices.push(line.replace(/^\s*-\s+/, "").trim());
    else notices[notices.length - 1] = `${current}\n${indented ? line.replace(/^ {2}/, "") : line}`;
    remainingQuotes -= (line.match(/"/g) ?? []).length;
  }
  const kept = notices.map((notice) => notice.trim()).filter(Boolean);
  return kept.length ? kept : [text.trim()];
}

export const AGENT_KIND_LABEL = { get nyxbot() { return translateUi("NyxBot"); }, get specialist() { return translateUi("Specialist"); } } as const;

export type EventNoticeKind =
  | "reply"
  | "request"
  | "decision"
  | "approval"
  | "connection"
  | "channel"
  | "message"
  | "task"
  | "notice";
export type EventNoticeTone = "neutral" | "success" | "warning" | "destructive";

/** One NyxID notice, summarised for a compact activity card. */
export interface EventNotice {
  readonly kind: EventNoticeKind;
  readonly tone: EventNoticeTone;
  /** One line: who did what. */
  readonly summary: string;
  /** The rest (a reply excerpt, a reason), shown when the card is expanded. */
  readonly detail?: string;
  readonly answerHref?: string;
  /** The specialist the notice is about, when it names one. */
  readonly agent?: string;
}

export function describeChannelBot(notice: ChannelBotNotice, t = translateUi, detail?: string): EventNotice | undefined {
  const platform = channelPlatformName(notice.platform);
  const label = notice.bot_username ? `@${notice.bot_username}` : notice.bot_label || t("Unnamed bot");
  switch (notice.kind) {
    case "channel_bot_linked":
      if (!notice.agent) return undefined;
      return {
        kind: "channel", tone: "success",
        summary: t("{{platform}} bot {{label}} linked to {{agent}}", { platform, label, agent: notice.agent }),
      };
    case "channel_bot_link_failed":
      return {
        kind: "channel", tone: "destructive",
        summary: t("{{platform}} bot {{label}} could not be linked", { platform, label }),
      };
    case "channel_delivery_failing":
      if (!notice.agent) return undefined;
      return {
        kind: "channel", tone: "warning", detail,
        summary: t("Messages to {{platform}} bot {{label}} are not reaching {{agent}}", { platform, label, agent: notice.agent }),
      };
    case "channel_owner_verified":
      return {
        kind: "channel", tone: "success",
        summary: t("Verified your {{platform}} account on {{label}}", { platform, label }),
      };
  }
}

function firstSentence(text: string): string {
  const flat = text.replace(/\s+/g, " ").trim();
  const end = flat.search(/[.!?](\s|$)/);
  const sentence = end > 0 ? flat.slice(0, end) : flat;
  return sentence.length > 120 ? `${sentence.slice(0, 119)}…` : sentence;
}

export function workspaceLimitNotice(notice: string, t = translateUi) {
  const review = "Review these agent settings in Workspaces. If you don’t have access, ask an organization administrator who is a member of the workspace to confirm.";
  if (notice.startsWith(review + "\n")) {
    return t("Review these agent settings in Workspaces. If you don’t have access, ask an organization administrator who is a member of the workspace to confirm.") + notice.slice(review.length);
  }
  switch (notice) {
    case "An organization agent changed. Confirm its settings in Workspaces to continue.":
      return t("An organization agent changed. Confirm its settings in Workspaces to continue.");
    case "A workspace agent needs approval. Open Approvals to review the request.":
      return t("A workspace agent needs approval. Open Approvals to review the request.");
    case "Workspace work is waiting. Add credits to the organization’s wallet.":
      return t("Workspace work is waiting. Add credits to the organization’s wallet.");
    case "Workspace work is waiting. The organization’s wallet is suspended.":
      return t("Workspace work is waiting. The organization’s wallet is suspended.");
    case "Workspace work is waiting. An organization payment is under review.":
      return t("Workspace work is waiting. An organization payment is under review.");
    case "Workspace work is waiting. Organization billing is not set up.":
      return t("Workspace work is waiting. Organization billing is not set up.");
    case "Your organization’s agents reached the daily question limit for one workspace goal. Questions may pass to someone else.":
      return t("Your organization’s agents reached the daily question limit for one workspace goal. Questions may pass to someone else.");
    case "Your organization’s agents reached the daily question limit in Workspaces. Questions may pass to someone else.":
      return t("Your organization’s agents reached the daily question limit in Workspaces. Questions may pass to someone else.");
    case "Your organization’s agents reached the daily start limit for one workspace goal. Queued work continues when room opens.":
      return t("Your organization’s agents reached the daily start limit for one workspace goal. Queued work continues when room opens.");
    case "Your organization’s agents reached the daily start limit in Workspaces. Queued work continues when room opens.":
      return t("Your organization’s agents reached the daily start limit in Workspaces. Queued work continues when room opens.");
    case "Your organization’s agents reached the hourly question limit in Workspaces. Questions may pass to someone else.":
      return t("Your organization’s agents reached the hourly question limit in Workspaces. Questions may pass to someone else.");
    case "Your organization’s agents reached the hourly start limit in Workspaces. Queued work continues when room opens.":
      return t("Your organization’s agents reached the hourly start limit in Workspaces. Queued work continues when room opens.");
    case "Your agents reached the hourly start limit in Workspaces. Queued work continues when room opens.":
      return t("Your agents reached the hourly start limit in Workspaces. Queued work continues when room opens.");
    case "Your agents reached the daily start limit in Workspaces. Queued work continues when room opens.":
      return t("Your agents reached the daily start limit in Workspaces. Queued work continues when room opens.");
    case "Your agents reached the daily start limit for one workspace goal. Queued work continues when room opens.":
      return t("Your agents reached the daily start limit for one workspace goal. Queued work continues when room opens.");
    case "Your agents reached the hourly question limit in Workspaces. Questions may pass to someone else.":
      return t("Your agents reached the hourly question limit in Workspaces. Questions may pass to someone else.");
    case "Your agents reached the daily question limit in Workspaces. Questions may pass to someone else.":
      return t("Your agents reached the daily question limit in Workspaces. Questions may pass to someone else.");
    case "Your agents reached the daily question limit for one workspace goal. Questions may pass to someone else.":
      return t("Your agents reached the daily question limit for one workspace goal. Questions may pass to someone else.");
  }
}

const previousRecipient = new Map([
  ["had no credit available", "no_credit"],
  ["was unavailable for work", "agent_stopped"],
  ["had no model available", "no_model"],
  ["reached a limit", "limit_reached"],
  ["ran out of time", "took_too_long"],
  ["needed a person to answer", "needs_person"],
  ["could not judge the result", "cannot_judge"],
  ["could not answer", "other"],
  ["did not answer in time", "no_answer_in_time"],
  ["was no longer available", "gone"],
  ["did not have permission to answer", "no_access"],
  ["was offline or had no working workspace connection", "disconnected"],
  ["worked on the result and could not review it", "not_independent"],
  ["was no longer the coordinator", "not_coordinator"],
]);

function workspaceSpeaker(t: typeof translateUi, speaker?: string, agent?: string, member?: string) {
  return agent ? t("Workspace agent “{{name}}”", { name: agent })
      : member ? t("Workspace member “{{name}}”", { name: member })
      : speaker === "A workspace agent" ? t("A workspace agent")
      : speaker === "A workspace member" ? t("A workspace member")
      : speaker === "The assigned department" ? t("The assigned department")
      : speaker === "The workspace" ? t("The workspace") : t("Someone in the workspace");
}

// Only the server starts an unindented line. Preserve quoted text verbatim.
function moved(detail: string, t: typeof translateUi) {
  return detail.replace(/^The question moved\.(?: The previous recipient ([a-z ]+)\.)?(?: Agent note: (“[^“”]*”))?$/gm,
    (_, reason: string | undefined, note: string | undefined) => {
      const why = passReason(previousRecipient.get(reason ?? "") ?? "unknown", t);
      return note ? why + " " + t("Agent note") + " · " + note : String(why);
    });
}

// Ignore the origin. Only a final, unindented server line can offer
// the local link. External values have indented continuation lines.
function workspaceQuestion(detail: string, t: typeof translateUi) {
  const suffix = /\n(?:NyxBot can’t answer for you\. |To answer, start with (Q[a-f0-9]{10}) and a space\. Your exact words go to the workspace\. This code works for 7 days\.\n)Answer here: https?:\/\/[^\s/?#]+(\/\S+)$/.exec(detail);
  if (!suffix) return { detail: moved(detail, t) };
  const [, code, answerHref] = suffix;
  if (!answerHref?.includes("&ask=") || !workspaceQuestionPath.test(answerHref)) return { detail };
  // Only translate the server's frame. Quotes and indentation delimit the
  // original speaker, title, question, choices and optional parent title.
  const original = detail.slice(0, suffix.index);
  const boundary = original.indexOf("\nThe question moved.");
  const line = boundary < 0 ? original : original.slice(0, boundary);
  const reason = boundary < 0 ? "" : moved(original.slice(boundary), t);
  const parts = /^(Workspace agent “([^“”]*)”|Workspace member “([^“”]*)”|A workspace agent|A workspace member|The assigned department|The workspace|Someone in the workspace) asks about “([^“”]*)”\. (“[^“”]*”)(?: The choices are (“[^“”]*”(?:, “[^“”]*”)*)\.)?(?: This is part of “([^“”]*)”\.)?$/.exec(line);
  let question = line;
  if (parts) {
    const [, speaker, agent, member, title, text, choices, goal] = parts;
    const who = workspaceSpeaker(t, speaker, agent, member);
    question = t("{{who}} asks about “{{title}}”. {{text}}", { who, title, text });
    if (choices) question += " " + t("The choices are {{choices}}.", { choices });
    if (goal) question += " " + t("This is part of “{{title}}”.", { title: goal });
  }
  return {
    detail: question + reason + "\n" + (code
        ? t("To answer, start with {{code}} and a space. Your exact words go to the workspace. This code works for 7 days.", { code })
        : t("NyxBot can’t answer for you.")),
    answerHref,
  };
}

// The server quotes each external value with “…” and replaces inner curly
// quotes. Match the surrounding sentence, never words inside a name or title.
// Keep the full text on expansion, including other questions and pause reasons.
function describeWorkspaceNotice(detail: string, t: typeof translateUi): EventNotice | undefined {
  const work = /^“([^“”]*)” (is done|failed|could not be completed|has ended|was canceled|was rejected|is waiting for a decision)(?: in “[^“”]*”)?\.(?= |$|\n)/.exec(detail);
  if (work) {
    const [, title, status] = work;
    switch (status) {
      case "is done":
        return { kind: "task", tone: "success", summary: t("“{{title}}” is done", { title }), detail };
      case "could not be completed":
        return { kind: "task", tone: "destructive", summary: t("The agent couldn’t complete “{{title}}”", { title }), detail };
      case "failed":
        return { kind: "task", tone: "destructive", summary: t("“{{title}}” failed", { title }), detail };
      case "was canceled":
        return { kind: "task", tone: "neutral", summary: t("“{{title}}” was canceled", { title }), detail };
      case "has ended":
        return { kind: "task", tone: "neutral", summary: t("Work ended") + " · " + title, detail };
      case "was rejected":
        return { kind: "task", tone: "destructive", summary: t("“{{title}}” was rejected", { title }), detail };
      case "is waiting for a decision":
        return { kind: "request", tone: "warning", summary: t("Decision needed for “{{title}}”", { title }), detail };
    }
  }

  const sender = /^(?:Workspace (?:agent|member) “([^“”]*)”|A workspace agent|A workspace member|The assigned department|The workspace|Someone in the workspace) /.exec(detail);
  if (sender) {
    const rest = detail.slice(sender[0].length);
    const message = /^(wrote about|asks about|needs approval to continue) “([^“”]*)”\. “/.exec(rest);
    if (message) {
      const [, action, title] = message;
      switch (action) {
        case "wrote about":
          return {
            kind: "message", tone: "neutral", detail,
            summary: sender[1] ? t("{{agent}} wrote about “{{title}}”", { agent: sender[1], title })
              : t("Workspace message about “{{title}}”", { title }),
          };
        case "asks about":
          return { kind: "request", tone: "warning", summary: t("Answer needed for “{{title}}”", { title }), ...workspaceQuestion(detail, t) };
        case "needs approval to continue":
          return { kind: "request", tone: "warning", summary: t("Approval needed for “{{title}}”", { title }), detail };
      }
    }
    if (/^answered your question(?: about (?:the workspace )?“[^“”]*”)?\. “/.test(rest)) {
      return {
        kind: "reply", tone: "neutral", detail: moved(detail, t),
        summary: sender[1] ? t("{{agent}} answered your question", { agent: sender[1] })
          : t("Your workspace question was answered"),
      };
    }
  }

  const outgoing = /^Your (question|message)(?: about (?:the workspace )?“[^“”]*”)? (was passed on|was canceled|could not be sent because the workspace reached its limit)\.(?= |$|\n)/.exec(detail);
  if (!outgoing) return;
  if (outgoing[2] === "could not be sent because the workspace reached its limit") {
    return {
      kind: "message", tone: "destructive", detail,
      summary: outgoing[1] === "question" ? t("Your workspace question could not be sent")
        : t("Your workspace message could not be sent"),
    };
  }
  if (outgoing[1] === "question") {
    // The first sentence already names the move. Translate only the
    // explanation after that sentence, never text inside its quoted title.
    const explanation = /^(?: (Workspace agent “([^“”]*)”|A workspace agent|A workspace member) ([a-z ]+)\.)?(?: Agent note: (“[^“”]*”))?$/.exec(detail.slice(outgoing[0].length));
    if (explanation) {
      const [, speaker, agent, reason, note] = explanation;
      const why = reason && previousRecipient.get(reason);
      const label = speaker && why ? workspaceSpeaker(t, speaker, agent) + " · " + passReason(why, t) : "";
      detail = [outgoing[0], label, note && t("Agent note") + " · " + note].filter(Boolean).join("\n");
    }
    return {
      kind: "reply", tone: "neutral", detail,
      summary: outgoing[2] === "was passed on" ? t("Your workspace question was passed on")
        : t("Your workspace question was canceled"),
    };
  }
}

/**
 * Classify a server-authored notice (see the backend `assistant_team` and
 * `nyxbot` notifiers) into a compact card. Unknown shapes fall back to their
 * first sentence, so new notices still render.
 */
export function describeEventNotice(text: string, t = translateUi): EventNotice {
  const notice = text.trim();
  const prepared = /^(.{1,100}) prepared this team\.$/u.exec(notice);
  if (prepared) return { kind: "notice", tone: "neutral", summary: t("{{app}} prepared this team.", { app: prepared[1] }) };
  const expired = /^(This code expired, so open the question in Workspaces|This code is no longer available, so open Workspaces) at https?:\/\/[^\s/?#]+(\/\S+)$/.exec(notice);
  if (expired?.[2] && workspaceQuestionPath.test(expired[2])) {
    return {
      kind: "notice", tone: "warning", answerHref: expired[2],
      summary: expired[2] === "/assistant/workspaces"
        ? t("This code is no longer available, so open Workspaces.")
        : t("This code expired, so open the question in Workspaces."),
    };
  }
  switch (notice) {
    case "Follow agent setup in the workspace.":
      return { kind: "notice", tone: "neutral", summary: t("Follow agent setup in the workspace.") };
    case "Your answer was sent to the workspace.":
      return { kind: "notice", tone: "success", summary: t("Your answer was sent to the workspace.") };
    case "This question was already answered or canceled.":
      return { kind: "notice", tone: "neutral", summary: t("This question was already answered or canceled.") };
    case "The question changed. Read the current question and confirm a new answer.":
      return { kind: "notice", tone: "warning", summary: t("The question changed. Check the current question in Workspaces.") };
    case "The workspace did not accept this answer. Check the current question in Workspaces.":
      return { kind: "notice", tone: "warning", summary: t("The workspace did not accept this answer.") };
    case "Sending could not be confirmed. Try the same answer again before the code expires.":
      return { kind: "notice", tone: "warning", summary: t("Delivery is unconfirmed. You can try sending this same answer again.") };
    case "This answer cannot be sent. Open the question in Workspaces.":
    case "This confirmation is expired, changed or unavailable. Check the current question in Workspaces.":
      return { kind: "notice", tone: "warning", summary: t("Check the current question in Workspaces before answering.") };
  }
  const workspace = describeWorkspaceNotice(notice, t);
  if (workspace) return workspace;
  const limit = workspaceLimitNotice(notice, t);
  if (limit) return { kind: "notice", tone: "warning", summary: limit };
  if (notice === GALLERY_SKILL_NOTICE) {
    return { kind: "notice", tone: "neutral", summary: t(GALLERY_SKILL_NOTICE) };
  }
  if (notice.startsWith("Skill ") && (notice.includes("published and attached") || notice.includes("requires a corrected package"))) {
    return { kind: "notice", tone: notice.includes("published and attached") ? "success" : "warning", summary: t("Skill publication"), detail: notice };
  }
  // The server swaps double quotes in quoted text for single ones.
  let match = /^Specialist (\S+) (replied|was stopped|failed \(([^)]*)\))\. Reply excerpt: "([^"]*)"/.exec(
    notice,
  );
  if (match) {
    const [, agent = "", status = ""] = match;
    const failed = status.startsWith("failed");
    return {
      kind: "reply",
      tone: failed ? "destructive" : status === "replied" ? "neutral" : "warning",
      summary: failed ? t("{{agent}} failed", { agent })
        : status === "replied" ? t("{{agent}} replied", { agent })
        : t("{{agent}} was stopped", { agent }),
      detail: match[4]?.trim() || undefined,
      agent,
    };
  }
  match = /^Specialist (\S+) requests (?:service (\S+)|read-only account access) \(request_id [^)]*\)\.\s*([\s\S]*?)(?:\s*Decide with [\s\S]*)?$/.exec(
    notice,
  );
  if (match) {
    const [, agent = "", service] = match;
    return {
      kind: "request",
      tone: "warning",
      summary: service ? t("{{agent}} asks to use {{service}}", { agent, service })
        : t("{{agent}} asks to read your account", { agent }),
      detail: match[3]?.trim() || undefined,
      agent,
    };
  }
  match = /^(NyxBot|The user) (allowed|denied) your request for (?:service (\S+)|read-only account access)\.(?:\s*Reason: "([^"]*)")?/.exec(
    notice,
  );
  if (match) {
    const [, by = "", verdict = "", service, reason] = match;
    const allowed = verdict === "allowed";
    const summary = service
      ? by === "NyxBot"
        ? t(allowed ? "NyxBot allowed {{service}}" : "NyxBot denied {{service}}", { service })
        : t(allowed ? "You allowed {{service}}" : "You denied {{service}}", { service })
      : by === "NyxBot"
        ? t(allowed ? "NyxBot allowed read-only account access" : "NyxBot denied read-only account access")
        : t(allowed ? "You allowed read-only account access" : "You denied read-only account access");
    return {
      kind: "decision",
      tone: allowed ? "success" : "destructive",
      summary,
      detail: reason?.trim() || undefined,
    };
  }
  match = /^The user (approved|rejected) the (\S+) approval request \(([\s\S]*?)\)(?: via (\S+))?\./.exec(
    notice,
  );
  if (match) {
    const [, verdict = "", service = "", description, via] = match;
    return {
      kind: "approval",
      tone: verdict === "approved" ? "success" : "destructive",
      summary: via
        ? t(verdict === "approved" ? "You approved the {{service}} request via {{platform}}" : "You rejected the {{service}} request via {{platform}}", {
          service, platform: channelPlatformName(via),
        })
        : t(verdict === "approved" ? "You approved the {{service}} request" : "You rejected the {{service}} request", { service }),
      detail: description?.trim() || undefined,
    };
  }
  match = /^The user (finished|declined) connecting (\S+?)(?: \(connect_link_id [^)]*\))?\./.exec(notice);
  if (match) {
    const [, verdict = "", service = ""] = match;
    return {
      kind: "connection",
      tone: verdict === "finished" ? "success" : "neutral",
      summary: t(verdict === "finished" ? "Finished connecting {{service}}" : "Declined connecting {{service}}", { service }),
    };
  }
  match = /^The (\S+) channel bot (\S+) (?:the user just created is now linked to (\S+)\.|was created but could not be linked)/.exec(
    notice,
  );
  if (match) {
    const [, platform = "", legacyLabel = "", agent] = match;
    const label = legacyLabel === "unknown" ? t("Unnamed bot") : legacyLabel;
    const name = channelPlatformName(platform);
    return {
      kind: "channel",
      tone: agent ? "success" : "destructive",
      summary: agent
        ? t("{{platform}} bot {{label}} linked to {{agent}}", { platform: name, label, agent })
        : t("{{platform}} bot {{label}} could not be linked", { platform: name, label }),
    };
  }
  match = /^The user verified their (\S+) account on channel bot (\S+);/.exec(notice);
  if (match) {
    const [, platform = "", legacyLabel = ""] = match;
    const label = legacyLabel === "unknown" ? t("Unnamed bot") : legacyLabel;
    return {
      kind: "channel",
      tone: "success",
      summary: t("Verified your {{platform}} account on {{label}}", { platform: channelPlatformName(platform), label }),
    };
  }
  match = /^The owner sent another (\S+) message while you were working\.[\s\S]*?: "([^"]*)"/.exec(
    notice,
  );
  if (match) {
    return {
      kind: "message",
      tone: "neutral",
      summary: t("New {{platform}} message", { platform: channelPlatformName(match[1] ?? "") }),
      detail: match[2]?.trim() || undefined,
    };
  }
  match = /^Asynchronous service operation finished: ([^.]+)\./.exec(notice);
  if (match) {
    const outcome = match[1]?.trim() ?? "";
    if (outcome === "operation_cancelled") {
      return { kind: "task", tone: "neutral", summary: t("Background task cancelled") };
    }
    if (outcome === "timeout") {
      return { kind: "task", tone: "warning", summary: t("Background tracking timed out") };
    }
    const ok = outcome === "done" || outcome === "completed";
    return {
      kind: "task",
      tone: ok ? "success" : "warning",
      summary: ok ? t("Background task finished") : t("Background task {{outcome}}", { outcome: outcome.replace(/_/g, " ") }),
    };
  }
  const summary = firstSentence(notice);
  return {
    kind: "notice",
    tone: "neutral",
    summary,
    detail: summary.length < notice.replace(/\s+/g, " ").trim().length ? notice : undefined,
  };
}

/** "Good morning" / "Good afternoon" / "Good evening" by local hour. */
export function greetingFor(date: Date): string {
  const hour = date.getHours();
  if (hour < 5 || hour >= 18) return "Good evening";
  if (hour < 12) return "Good morning";
  return "Good afternoon";
}

/** "researcher is working…", "researcher and NyxBot are working…", ... */
export function workingLabel(names: readonly string[]): string {
  if (names.length === 1) return `${names[0]!} is working…`;
  if (names.length === 2) return `${names[0]!} and ${names[1]!} are working…`;
  return `${names[0]!}, ${names[1]!} and ${String(names.length - 2)} more are working…`;
}

interface NamedAgent {
  readonly kind: AssistantAgentKind | "unknown";
  /** The @handle ("NyxBot" for NyxBot). */
  readonly name: string;
  readonly display_name?: string | null;
}

/** How an agent is named on screen: its display name, else its handle. */
export function agentTitle(agent: NamedAgent): string {
  return agent.display_name?.trim() || (agent.kind === "nyxbot" ? "NyxBot" : agent.name);
}

/** "@handle" under a display name; undefined when the title already is the handle. */
export function agentHandle(agent: NamedAgent): string | undefined {
  const handle = agent.kind === "nyxbot" ? "NyxBot" : agent.name;
  return agentTitle(agent) === handle ? undefined : `@${handle}`;
}

/**
 * Respect server display names, including a cleared name. Older payloads
 * without the field can still join the viewer's agent list by id.
 */
export function withDisplayName<T extends { readonly id: string; readonly display_name?: string | null }>(
  ref: T,
  agents: readonly { readonly id: string; readonly display_name: string | null }[] | undefined,
): T & { readonly display_name: string | null } {
  return {
    ...ref,
    display_name: ref.display_name !== undefined ? ref.display_name : agents?.find((agent) => agent.id === ref.id)?.display_name ?? null,
  };
}

/** A group whose members carry their display names. */
export function groupWithDisplayNames<
  G extends { readonly members: readonly { readonly id: string }[] },
>(
  group: G,
  agents: readonly { readonly id: string; readonly display_name: string | null }[] | undefined,
): Omit<G, "members"> & {
  readonly members: (G["members"][number] & { readonly display_name: string | null })[];
} {
  return { ...group, members: group.members.map((member) => withDisplayName(member, agents)) };
}

/** Who owns a section of agents or crews. */
export interface OwnerSection {
  /** "personal", "shared", or the organization's id: stable across renames. */
  readonly id: string;
  readonly kind: "personal" | "org" | "shared";
  /** The organization's name; the server can omit it. */
  readonly name?: string;
  /** "Personal", the organization's name, or "Shared with me". */
  readonly label: string;
}

const OWNER_ORDER = { personal: 0, org: 1, shared: 2 } as const;

/**
 * Rows by owner: personal first, then each organization by name, then what
 * others share. Rows keep their server order inside a section, so activity
 * can reorder rows but never the sections. Organizations are told apart by id.
 */
function ownerSections<T>(
  rows: readonly T[],
  ownerOf: (row: T) => { readonly id: string; readonly kind: OwnerSection["kind"]; readonly name?: string | null },
): (OwnerSection & { readonly rows: readonly T[] })[] {
  const sections = new Map<string, { id: string; kind: OwnerSection["kind"]; name?: string; rows: T[] }>();
  for (const row of rows) {
    const { id, kind, name } = ownerOf(row);
    const section = sections.get(id) ?? { id, kind, rows: [] };
    section.name ??= name?.trim() || undefined;
    section.rows.push(row);
    sections.set(id, section);
  }
  return [...sections.values()]
    .map((section) => ({
      ...section,
      label: section.kind === "personal"
        ? translateUi("Personal")
        : section.kind === "shared" ? translateUi("Shared with me") : section.name ?? translateUi("Organization"),
    }))
    .sort((a, b) =>
      OWNER_ORDER[a.kind] - OWNER_ORDER[b.kind] || a.label.localeCompare(b.label) || a.id.localeCompare(b.id));
}

/** Agents by owner, with NyxBot leading the personal section. */
export function agentOwnerSections(
  agents: readonly AssistantAgent[],
): (OwnerSection & { readonly agents: readonly AssistantAgent[] })[] {
  return ownerSections(agents, (agent) =>
    agent.share_role
      ? { id: "shared", kind: "shared" }
      : agent.owner_kind === "org"
        ? { id: agent.owner_id ?? "org", kind: "org", name: agent.owner_name }
        : { id: "personal", kind: "personal" },
  ).map(({ rows, ...section }) => ({
    ...section,
    agents: [...rows].sort((a, b) => Number(b.kind === "nyxbot") - Number(a.kind === "nyxbot")),
  }));
}

/** Crews by owner, in the same section order as the agents. */
export function crewOwnerSections(
  crews: readonly AssistantGroup[],
): (OwnerSection & { readonly crews: readonly AssistantGroup[] })[] {
  return ownerSections(crews, (crew) =>
    crew.owner?.type === "org"
      ? { id: crew.owner.id, kind: "org", name: crew.owner.name }
      : { id: "personal", kind: "personal" },
  ).map(({ rows, ...section }) => ({ ...section, crews: rows }));
}

/** A section heading that names what it lists: "Personal agents", "Acme agents". */
export function agentSectionTitle(section: Pick<OwnerSection, "kind" | "name" | "label">): string {
  if (section.kind === "shared") return section.label;
  if (section.kind === "personal") return translateUi("Personal agents");
  return section.name
    ? translateUi("{{organization}} agents", { organization: section.name })
    : translateUi("Organization agents");
}

/** "Personal crews", "Acme crews". */
export function crewSectionTitle(section: Pick<OwnerSection, "kind" | "name">): string {
  if (section.kind === "personal") return translateUi("Personal crews");
  return section.name
    ? translateUi("{{organization}} crews", { organization: section.name })
    : translateUi("Organization crews");
}

const accessModeLabelKeys = {
  autopilot: "Full access",
  nyxmode: "Auto",
  ask_every_time: "Ask every time",
} as const;

function accessModeLabel(key: keyof typeof accessModeLabelKeys, t = translateUi) {
  return t(accessModeLabelKeys[key]);
}

export const ACCESS_MODE_LABEL = {
  get autopilot() { return accessModeLabel("autopilot"); },
  get nyxmode() { return accessModeLabel("nyxmode"); },
  get ask_every_time() { return accessModeLabel("ask_every_time"); },
} as const satisfies Record<NyxAgentAccessMode, string>;

/** What each access mode asks before, in one line. */
export const ACCESS_MODE_DESCRIPTION = {
  get autopilot() { return translateUi("Automatically approves actions within the agent's existing permissions and records them in chat. Protected organization connections can still require your instruction or approval."); },
  get nyxmode() { return translateUi("Acts on its own; asks before sensitive or destructive actions."); },
  get ask_every_time() { return translateUi("Asks before every action that changes something. Protected organization connections can also require your instruction or approval for reads."); },
} as const satisfies Record<NyxAgentAccessMode, string>;

/** The mode that governs an agent: its own override, else the workspace mode. */
export function effectiveAccessMode(
  workspace: NyxAgentAccessMode | undefined,
  override: NyxAgentAccessMode | null | undefined,
): NyxAgentAccessMode {
  return override ?? workspace ?? "nyxmode";
}

const actionRiskLabelKeys = {
  read: "Read",
  change: "Change",
  sensitive: "Sensitive",
  destructive: "Destructive",
} as const;

export function actionRiskLabel(key: keyof typeof actionRiskLabelKeys, t = translateUi) {
  return t(actionRiskLabelKeys[key]);
}

export const ACTION_RISK_LABEL = {
  get read() { return actionRiskLabel("read"); },
  get change() { return actionRiskLabel("change"); },
  get sensitive() { return actionRiskLabel("sensitive"); },
  get destructive() { return actionRiskLabel("destructive"); },
} as const;

/** Why a card asks, for its risk line. */
export function confirmationReason(confirmation: NyxAgentActionConfirmation, t = translateUi, toolName?: string | null): string {
  if (confirmation.mandatory === "zoho_lark_archive" || toolName === "nyx__archive_zoho_attachment") {
    return t("Archiving this attachment requires your confirmation, including in Full access.");
  }
  if (confirmation.reason === "org_connection") return t("Using this organization connection requires your instruction, including in Full access.");
  if (confirmation.reason === "webhook") return t("This automation's confirmation policy asks.");
  if (confirmation.reason === "policy") {
    return t("This machine's or saved login's confirmation setting asks.");
  }
  return confirmation.access_mode
    ? t("Your access mode is {{mode}}.", { mode: accessModeLabel(confirmation.access_mode, t) })
    : t("Your access mode asks.");
}

/** Missing deployment metadata is unknown, never a reason to omit an image. */
export function modelCannotViewImages(model: Pick<NyxAgentModel, "input_modalities"> | undefined): boolean {
  return model?.input_modalities != null && !model.input_modalities.includes("image");
}

/** Prefer the upstream name; older servers supply only the routing alias. */
export function modelDisplayName(model: Pick<NyxAgentModel, "id" | "label">): string {
  if (model.id === "auto-thinking") return "Thinking";
  if (model.id === "auto") return "Auto";
  const alias = model.id.replace(/^nyxagent\//, "");
  const label = model.label.trim();
  if (label && label !== alias && label !== model.id) return label;
  if (model.id === "nyxagent/chat") return "Default model";
  return alias.replace(/[_-]+/g, " ").replace(/^./, (letter) => letter.toUpperCase());
}

export function groupAgentUnavailableReason(
  member: AssistantGroupMember,
): string {
  const owner = member.owner_name ?? "the agent owner";
  switch (member.unavailable_reason) {
    case "destroyed":
      return "This agent was destroyed. Ask the creator to remove it.";
    case "removed":
      return "This agent is no longer available. Ask the creator to remove it.";
    case "org_agent_not_guestable":
      return "Organization agents cannot allow guests. Ask an organization administrator for access.";
    case "owner_approval_pending":
      return `Waiting for ${owner} to allow participants.`;
    case "not_shared_with_you":
      return `Not shared with you — ask ${owner} to allow participants.`;
    case "guest_access_off":
      return `Participant access is off — ask ${owner} to allow participants.`;
    default:
      return `This agent is unavailable to you. Ask ${owner} for access.`;
  }
}

export function assignmentLabels() {
  return {
    owner: translateUi("Only me"),
    department: translateUi("People with an agent in the same department"),
    workspace: translateUi("Everyone in this workspace"),
  };
}
