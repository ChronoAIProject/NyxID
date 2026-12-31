import { translateUi } from "@/i18n/use-ui-translation";
import { getFormattingLocale } from "@/lib/formatting-locale";
import { channelChatTitle, channelPlatformName, type ChannelThreadGroup } from "./nyxbot-labels";
import type { AssistantAgent } from "@/schemas/assistant-nyxagent";
import type { Conversation } from "@/types/assistant";

/** One id per chat app: Telegram bots connect under two. */
function channelAppId(platform: string | undefined): string | null {
  return platform === "telegram-new" ? "telegram" : platform || null;
}

/**
 * The chat apps an agent answers in now, each named once. Like the Channels tab of its details, none
 * for an agent shared with the person or deleted, nor for one they may not chat with.
 */
export function connectedChannelApps(agent: AssistantAgent | undefined): readonly { platform: string; name: string }[] {
  if (!agent || agent.share_role || agent.status === "destroyed" || agent.can_use === false) return [];
  const apps = new Set(agent.channels.flatMap(({ platform, status }) => status === "active" ? channelAppId(platform) ?? [] : []));
  return [...apps].map((platform) => ({ platform, name: channelPlatformName(platform) }));
}

/** App threads can be used from both web and mobile; external origins are saved. */
export function conversationChannelPlatform(conversation: Pick<Conversation, "platform_thread" | "channel">): string | null {
  return channelAppId(conversation.platform_thread?.platform ?? conversation.channel?.platform);
}

export function conversationChannelName(conversation: Pick<Conversation, "platform_thread" | "channel">): string | null {
  const platform = conversationChannelPlatform(conversation);
  return platform ? channelPlatformName(platform) : null;
}

/** Summarize external channels; ordinary app chats need no source marker. */
export function conversationChannelCounts(conversations: readonly Conversation[]): readonly { platform: string; name: string; count: number }[] {
  const counts = new Map<string, { platform: string; name: string; count: number }>();
  for (const conversation of conversations) {
    const platform = conversationChannelPlatform(conversation);
    if (!platform) continue;
    const entry = counts.get(platform) ?? { platform, name: channelPlatformName(platform), count: 0 };
    entry.count += 1;
    counts.set(platform, entry);
  }
  return [...counts.values()];
}

/** Display-only: persisted titles and platform routing identities never change. */
export function conversationDisplayTitle(conversation: Conversation): string {
  if (conversation.read_only) return conversation.title;
  if (!conversation.channel?.thread_id) {
    return conversation.channel?.chat_title?.trim() || conversation.title;
  }
  const defaultTitle = /^Thread · (\d{4}-\d{2}-\d{2} \d{2}:\d{2}) UTC$/.exec(conversation.title);
  const created = new Date(conversation.created_at);
  // Channel defaults also carry title_source=user; only recognize the exact
  // server format when its UTC minute agrees with this conversation's creation.
  if (defaultTitle && !Number.isNaN(created.getTime()) &&
    created.toISOString().slice(0, 16).replace("T", " ") === defaultTitle[1]) {
    const time = created.toLocaleTimeString(getFormattingLocale(), {
      hour: "2-digit", minute: "2-digit", second: "2-digit", hourCycle: "h23", timeZone: "UTC",
    });
    return translateUi("Thread · {{time}} UTC", { time });
  }
  return conversation.title;
}

export function channelSourceTitle(channel: NonNullable<Conversation["channel"]>): string {
  return channelChatTitle(channel.chat_kind,
    channel.thread_id ? channel.parent_title?.trim() : channel.chat_title?.trim(), channel.platform);
}

export interface ChannelSourceGroup {
  readonly key: string;
  readonly parentId: string;
  readonly pinned: boolean;
  readonly title: string;
  readonly followed: boolean;
  readonly count: number;
  readonly threads: Conversation[];
  readonly allThreads: Conversation[];
}

/** Preserve each bot's pinned/ordinary partition and opaque parent identities. */
export function channelSourceGroups(
  bot: ChannelThreadGroup,
  threads: readonly Conversation[],
  pinnedIds: ReadonlySet<string>,
): ChannelSourceGroup[] {
  const titles = new Map<string, string>();
  const followed = new Set<string>();
  const counts = new Map<string, number>();
  const allThreads = new Map<string, Conversation[]>();
  for (const thread of bot.threads) {
    const channel = thread.channel;
    if (!channel) continue;
    const parentId = channel.parent_chat_id ?? channel.chat_id ?? thread.id;
    const title = channel.thread_id ? channel.parent_title?.trim() : channel.chat_title?.trim();
    if (title) titles.set(parentId, title);
    if (channel.thread_id) followed.add(parentId);
    const key = JSON.stringify([pinnedIds.has(thread.id), parentId]);
    counts.set(key, (counts.get(key) ?? 0) + 1);
    const siblings = allThreads.get(key) ?? [];
    siblings.push(thread);
    allThreads.set(key, siblings);
  }
  const groups = new Map<string, ChannelSourceGroup>();
  for (const thread of threads) {
    const channel = thread.channel!;
    const parentId = channel.parent_chat_id ?? channel.chat_id ?? thread.id;
    const key = JSON.stringify([pinnedIds.has(thread.id), parentId]);
    const group = groups.get(key);
    if (group) {
      group.threads.push(thread);
    } else {
      groups.set(key, {
        key,
        parentId,
        pinned: pinnedIds.has(thread.id),
        title: titles.get(parentId) ?? channelSourceTitle(channel),
        followed: followed.has(parentId),
        count: counts.get(key) ?? 0,
        threads: [thread],
        allThreads: allThreads.get(key) ?? [],
      });
    }
  }
  return [...groups.values()];
}
