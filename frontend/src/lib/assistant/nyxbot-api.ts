import { recordCreatedAvatar } from "../../../../shared/agent-avatars/created";
import { z } from "zod";
import { groupTaskSchema, groupTaskListSchema, groupTaskProposalSchema, type DecideGroupTaskProposal, type CreateGroupTask, type UpdateGroupTask } from "@/schemas/group-task";
import { orgChannelPreviewSchema } from "@/schemas/org-specialist-channel";
import { publicModelListSchema } from "@/schemas/platform-models";
import { assistantJson } from "@/lib/assistant/assistant-http";
import {
  guestReadinessSettingsSchema,
  nyxAgentChannelThreadListSchema,
  nyxAgentChannelThreadStoppedSchema,
  assistantAgentCreatedSchema,
  assistantAgentActivitySchema,
  assistantAgentDestroyedSchema,
  assistantAgentDetailSchema,
  assistantAgentListSchema,
  assistantGroupListSchema,
  assistantGroupMessagesSchema,
  assistantGroupPostedSchema,
  assistantGroupSchema,
  nyxAgentChannelChatListSchema,
  nyxAgentChannelChatUpdatedSchema,
  nyxAgentChannelConnectSchema,
  nyxAgentChannelLinkedSchema,
  nyxAgentChannelListSchema,
  nyxAgentConversationSchema,
  nyxAgentModelSchema,
  nyxAgentSettingsSchema,
  nyxBotOrgLimitSchema,
  nyxBotOrgLimitsSchema,
  type AssistantAgentCreate,
  type AssistantAgentUpdate,
  type AssistantAgentGrantsRequest,
  type AssistantGroupForm,
  type AssistantGroupUpdate,
  type NyxAgentChannelChatSettings,
  type NyxAgentSettingsUpdate,
} from "@/schemas/assistant-nyxagent";
import {
  assistantOnboardingSchema,
  suggestionSetupSchema,
  type OnboardingAnswers,
} from "@/schemas/assistant-onboarding";

const ROOT = "/assistant/nyxagent";
const agentPath = (id: string) => `${ROOT}/agents/${encodeURIComponent(id)}`;
const groupPath = (id: string) => `${ROOT}/groups/${encodeURIComponent(id)}`;

/** NyxBot agents, settings and channel-bot endpoints. The server owns all state. */
export const nyxBotApi = {
  /** NyxBot first, then specialists; NyxBot is created on first use. */
  async agents(includeDestroyed = true, authorityGuard?: () => void, signal?: AbortSignal) {
    return assistantAgentListSchema.parse(
      await assistantJson(`${ROOT}/agents?include_destroyed=${String(includeDestroyed)}`, { authorityGuard, signal }),
    );
  },
  async activity(signal?: AbortSignal) {
    return assistantAgentActivitySchema.parse(
      await assistantJson(`${ROOT}/agents/activity`, { signal, reportErrors: false }),
    );
  },
  async agent(id: string) {
    return assistantAgentDetailSchema.parse(await assistantJson(agentPath(id)));
  },
  async guestReadiness(id: string, conversationId?: string) {
    const query = conversationId ? `?${new URLSearchParams({ conversation_id: conversationId })}` : "";
    return guestReadinessSettingsSchema.parse(await assistantJson(`${agentPath(id)}/guest-readiness${query}`));
  },
  /** Blank display name and persona are left out (the agent has none). */
  async createAgent({ display_name, persona, ...body }: AssistantAgentCreate) {
    const created = assistantAgentCreatedSchema.parse(
      await assistantJson(`${ROOT}/agents`, {
        method: "POST",
        body: {
          ...body,
          ...(display_name ? { display_name } : {}),
          ...(persona ? { persona } : {}),
        },
      }),
    );
    recordCreatedAvatar(created.id);
    return created;
  },
  /** An empty `display_name` or `persona` clears it. */
  async updateAgent(id: string, body: AssistantAgentUpdate, authorityGuard?: () => void) {
    await assistantJson(agentPath(id), { method: "PATCH", body, authorityGuard });
  },
  /** Replaces a specialist's grants. */
  async setGrants(id: string, body: AssistantAgentGrantsRequest, authorityGuard?: () => void) {
    await assistantJson(`${agentPath(id)}/grants`, { method: "PUT", body, authorityGuard });
  },
  async destroyAgent(id: string) {
    return assistantAgentDestroyedSchema.parse(
      await assistantJson(`${agentPath(id)}/destroy`, { method: "POST" }),
    );
  },
  /** Only for destroyed specialists: removes the agent and all its threads. */
  async deleteAgent(id: string) {
    await assistantJson(agentPath(id), { method: "DELETE" });
  },
  async remember(agentId: string, text: string, replaceId?: string) {
    await assistantJson(`${agentPath(agentId)}/memory`, {
      method: "POST",
      body: { text, ...(replaceId ? { replace_id: replaceId } : {}) },
    });
  },
  async forget(agentId: string, noteId: string) {
    await assistantJson(`${agentPath(agentId)}/memory/${encodeURIComponent(noteId)}`, {
      method: "DELETE",
    });
  },
  /** Models NyxAgent offers; `available: false` rows cannot be selected. */
  async models(context?: { agentId?: string; conversationId?: string }) {
    const query = new URLSearchParams();
    if (context?.conversationId) query.set("conversation_id", context.conversationId);
    else if (context?.agentId) query.set("agent_id", context.agentId);
    return z.array(nyxAgentModelSchema).parse(await assistantJson(`${ROOT}/models${query.size ? "?" + query.toString() : ""}`));
  },
  async platformModels(context?: { agentId?: string; conversationId?: string }, after?: string) {
    const query = new URLSearchParams({ limit: "100" });
    if (context?.conversationId) query.set("conversation_id", context.conversationId);
    else if (context?.agentId) query.set("agent_id", context.agentId);
    if (after) query.set("after", after);
    return publicModelListSchema.parse(await assistantJson(`${ROOT}/platform-models?${query}`));
  },
  /** Select the model for one thread; its context restarts on the new model. */
  async changeModel(conversationId: string, model: string, reasoningEffort?: string | null) {
    return nyxAgentConversationSchema.parse(
      await assistantJson(`${ROOT}/conversations/${encodeURIComponent(conversationId)}/model`, {
        method: "PATCH",
        body: { model, reasoning_effort: reasoningEffort },
      }),
    );
  },
  async organizationLimits() {
    return nyxBotOrgLimitsSchema.parse(await assistantJson(`${ROOT}/settings/organizations`));
  },
  async updateOrganizationLimit(orgId: string, max_live_subagents: number) {
    return nyxBotOrgLimitSchema.parse(await assistantJson(`${ROOT}/settings/organizations/${encodeURIComponent(orgId)}`, {
      method:"PUT", body:{max_live_subagents},
    }));
  },
  async settings() {
    return nyxAgentSettingsSchema.parse(await assistantJson(`${ROOT}/settings`));
  },
  async updateSettings(update: NyxAgentSettingsUpdate) {
    return nyxAgentSettingsSchema.parse(
      await assistantJson(`${ROOT}/settings`, { method: "PUT", body: update }),
    );
  },
  /** Live provider choices for an owner-clicked suggestion. */
  async suggestionSetup(id: string) {
    return suggestionSetupSchema.parse(await assistantJson(`${ROOT}/onboarding/suggestions/${encodeURIComponent(id)}`));
  },
  /** First-run intro state, the answer choices and next-step cards. */
  async onboarding() {
    return assistantOnboardingSchema.parse(await assistantJson(`${ROOT}/onboarding`));
  },
  /** Finish or skip the intro; replaces earlier answers. */
  async saveOnboarding(answers: OnboardingAnswers) {
    return assistantOnboardingSchema.parse(
      await assistantJson(`${ROOT}/onboarding`, { method: "PUT", body: answers }),
    );
  },
  /** Hides the home's suggestions until restored or the intro is retaken. */
  async hideSuggestions() {
    return assistantOnboardingSchema.parse(
      await assistantJson(`${ROOT}/onboarding/suggestions/hide`, { method: "POST" }),
    );
  },
  /** Restores the home's suggestions without changing the intro answers. */
  async showSuggestions() {
    return assistantOnboardingSchema.parse(
      await assistantJson(`${ROOT}/onboarding/suggestions/show`, { method: "POST" }),
    );
  },
  async channels() {
    return nyxAgentChannelListSchema.parse(await assistantJson(`${ROOT}/channels`))
      .channel_agents;
  },
  /**
   * Connects a channel bot to an agent (NyxBot by default), or issues a fresh
   * owner link and relinks when it is already connected.
   */
  async previewChannel(botId: string, agentId: string, channelId?: string) {
    return orgChannelPreviewSchema.parse(await assistantJson(`${ROOT}/channels/preview`, {
      method: "POST", body: { bot_id: botId, agent_id: agentId, ...(channelId ? { channel_id: channelId } : {}) },
    }));
  },
  async connectChannel(botId: string, agentId?: string) {
    return nyxAgentChannelConnectSchema.parse(
      await assistantJson(`${ROOT}/channels`, {
        method: "POST",
        body: { bot_id: botId, ...(agentId ? { agent_id: agentId } : {}) },
      }),
    );
  },
  async linkChannel(channelAgentId: string, agentId: string) {
    return nyxAgentChannelLinkedSchema.parse(
      await assistantJson(`${ROOT}/channels/${encodeURIComponent(channelAgentId)}`, {
        method: "PATCH",
        body: { agent_id: agentId },
      }),
    );
  },
  async retryChannelGateway(channelAgentId: string) {
    return assistantJson(`${ROOT}/channels/${encodeURIComponent(channelAgentId)}/retry-native-gateway`, { method: "POST" });
  },
  /** Who may talk to the agent in the bot's private chats. */
  async setPrivateChats(channelAgentId: string, privateChats: "owner" | "everyone") {
    await assistantJson(`${ROOT}/channels/${encodeURIComponent(channelAgentId)}`, {
      method: "PATCH",
      body: { private_chats: privateChats },
    });
  },
  async setPrivateChatPosts(channelAgentId: string, enabled: boolean, applyToExisting: boolean) {
    return assistantJson(`${ROOT}/channels/${encodeURIComponent(channelAgentId)}`, {
      method: "PATCH",
      body: { private_chat_posts: enabled, apply_to_existing: applyToExisting },
    });
  },
  async setListenOnly(id: string, enabled: boolean) {
    await assistantJson(`${ROOT}/channels/${encodeURIComponent(id)}`, {
      method: "PATCH",
      body: { listen_only: enabled },
    });
  },
  async channelForwarding(botId: string, url?: string) {
    const result = await assistantJson(`/channel-bots/${encodeURIComponent(botId)}`,
      url === undefined ? {} : { method: "PATCH", body: { forward_url: url } },
    );
    return z.object({ forward_url: z.string().nullish() }).parse(result).forward_url ?? null;
  },
  /** The bot's chats, most recent first. */
  async channelChats(channelAgentId: string) {
    return nyxAgentChannelChatListSchema.parse(
      await assistantJson(`${ROOT}/channels/${encodeURIComponent(channelAgentId)}/chats`),
    ).chats;
  },
  async channelThreads(channelId: string, chatId: string, state: "active" | "all", cursor?: string) {
    const query = new URLSearchParams({ state, limit: "25", ...(cursor ? { cursor } : {}) });
    return nyxAgentChannelThreadListSchema.parse(await assistantJson(
      `${ROOT}/channels/${encodeURIComponent(channelId)}/chats/${encodeURIComponent(chatId)}/threads?${query}`,
    ));
  },
  async stopChannelThread(channelId: string, chatId: string, threadId: string) {
    return nyxAgentChannelThreadStoppedSchema.parse(await assistantJson(
      `${ROOT}/channels/${encodeURIComponent(channelId)}/chats/${encodeURIComponent(chatId)}/threads/${encodeURIComponent(threadId)}/stop`,
      { method: "POST" },
    ));
  },
  async updateChannelChat(
    channelAgentId: string,
    chatId: string,
    settings: NyxAgentChannelChatSettings,
  ) {
    return nyxAgentChannelChatUpdatedSchema.parse(
      await assistantJson(
        `${ROOT}/channels/${encodeURIComponent(channelAgentId)}/chats/${encodeURIComponent(chatId)}`,
        { method: "PATCH", body: settings },
      ),
    );
  },
  async disconnectChannel(channelAgentId: string) {
    await assistantJson(`${ROOT}/channels/${encodeURIComponent(channelAgentId)}`, {
      method: "DELETE",
    });
  },
  /** Newest activity first. */
  async groups() {
    return assistantGroupListSchema.parse(await assistantJson(`${ROOT}/groups`)).groups;
  },
  async group(id: string) {
    return assistantGroupSchema.parse(await assistantJson(groupPath(id)));
  },
  async createGroup(body: AssistantGroupForm) {
    return assistantGroupSchema.parse(
      await assistantJson(`${ROOT}/groups`, { method: "POST", body }),
    );
  },
  async updateGroup(id: string, body: AssistantGroupUpdate) {
    return assistantGroupSchema.parse(
      await assistantJson(groupPath(id), { method: "PATCH", body }),
    );
  },
  async groupTasks(groupId: string) {
    return groupTaskListSchema.parse(await assistantJson(`${groupPath(groupId)}/tasks`)).tasks;
  },
  async decideGroupTaskProposal(groupId: string, sourceMessageId: string, body: DecideGroupTaskProposal) {
    return groupTaskProposalSchema.parse(await assistantJson(
      `${groupPath(groupId)}/task-proposals/${encodeURIComponent(sourceMessageId)}/decision`,
      { method: "POST", body },
    ));
  },
  async createGroupTask(groupId: string, body: CreateGroupTask) {
    return groupTaskSchema.parse(await assistantJson(`${groupPath(groupId)}/tasks`, { method: "POST", body }));
  },
  async updateGroupTask(groupId: string, taskId: string, body: UpdateGroupTask) {
    return groupTaskSchema.parse(await assistantJson(
      `${groupPath(groupId)}/tasks/${encodeURIComponent(taskId)}`, { method: "PATCH", body },
    ));
  },
  async deleteGroup(id: string) {
    await assistantJson(groupPath(id), { method: "DELETE" });
  },
  /** The newest page, or the page before `beforeSeq`; messages ascend by seq. */
  async groupMessages(id: string, beforeSeq?: number, proposalSourceIds?: string[]) {
    const query = beforeSeq ? `&before_seq=${String(beforeSeq)}` : "";
    return assistantGroupMessagesSchema.parse(
      await assistantJson(`${groupPath(id)}/messages?limit=50${query}${proposalSourceIds?.length ? `&proposal_source_ids=${encodeURIComponent(proposalSourceIds.join(","))}` : ""}`),
    );
  },
  /** Accepted (202): replies arrive later as new messages. */
  async postGroupMessage(id: string, text: string, attachmentIds?: string[], recipientAgentIds?: string[]) {
    return assistantGroupPostedSchema.parse(
      await assistantJson(`${groupPath(id)}/messages`, { method: "POST", body: { text, ...(attachmentIds?.length ? { attachment_ids: attachmentIds } : {}), ...(recipientAgentIds !== undefined ? { recipient_agent_ids: recipientAgentIds } : {}) } }),
    );
  },
};
