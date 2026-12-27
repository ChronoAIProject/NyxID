import { type QueryClient, useInfiniteQuery, useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { nyxBotApi } from "@/lib/assistant/nyxbot-api";
import type { AvatarConfig } from "@/lib/assistant/agent-avatar-model";
import { avatarPatch } from "@/schemas/agent-avatar";
import type {
  AssistantAgent,
  AssistantAgentCreate,
  AssistantAgentGrantsRequest,
  AssistantAgentList,
  AssistantAgentDetail,
  AssistantGroup,
  AssistantGroupMessages,
  AssistantAgentUpdate,
  NyxAgentChannelChatSettings,
  NyxAgentSettingsUpdate,
} from "@/schemas/assistant-nyxagent";
import { livePollInterval, useNyxAgentLiveConnected } from "@/hooks/use-nyxagent-live-status";
import { useAuthStore } from "@/stores/auth-store";
import { useFeature } from "@/hooks/use-feature-flag";
import { FEATURE_FLAG } from "@/lib/feature-flags";
import type { NyxAgentModel } from "@/schemas/assistant-nyxagent";
import { translateUi, useUiTranslation } from "@/i18n/use-ui-translation";
import { formatBillingPrice } from "@/lib/billing-price";
import { componentLabel, type OwnProvider, type RetailComponent } from "@/schemas/platform-models";
import { useAgentOwnerMutation } from "./use-agent-owner-mutation";

export const nyxBotQueryKeys = {
  root: (userId: string | undefined) => ["assistant", "nyxagent", userId] as const,
  actionCards: (userId: string | undefined) => ["assistant", "nyxagent", userId, "action-cards"] as const,
  activity: (userId: string | undefined) =>
    ["assistant", "nyxagent", userId, "agent-activity"] as const,
  /** Prefix of the agent list and every agent detail. */
  agents: (userId: string | undefined) => ["assistant", "nyxagent", userId, "agents"] as const,
  agent: (userId: string | undefined, agentId: string | undefined) =>
    ["assistant", "nyxagent", userId, "agents", "detail", agentId] as const,
  guestReadiness: (userId: string | undefined, agentId?: string, conversationId?: string) =>
    agentId === undefined
      ? ["assistant", "nyxagent", userId, "guest-readiness"] as const
      : ["assistant", "nyxagent", userId, "guest-readiness", agentId, conversationId ?? null] as const,
  /** Prefix of every agent's thread list. */
  threads: (userId: string | undefined, agentId?: string) =>
    agentId === undefined
      ? (["assistant", "nyxagent", userId, "threads"] as const)
      : (["assistant", "nyxagent", userId, "threads", agentId] as const),
  orgLimits: (userId: string | undefined) => ["assistant", "nyxagent", userId, "organization-limits"] as const,
  settings: (userId: string | undefined) =>
    ["assistant", "nyxagent", userId, "settings"] as const,
  models: (userId: string | undefined) => ["assistant", "nyxagent", userId, "models"] as const,
  onboarding: (userId: string | undefined) =>
    ["assistant", "nyxagent", userId, "onboarding"] as const,
  /** Prefix of the channel list and every channel's chats. */
  channels: (userId: string | undefined) =>
    ["assistant", "nyxagent", userId, "channels"] as const,
  channelChats: (userId: string | undefined, channelAgentId: string) =>
    ["assistant", "nyxagent", userId, "channels", channelAgentId, "chats"] as const,
  proposals: (userId: string, conversationId: string) =>
    ["assistant", "nyxagent", userId, "workspace-proposals", conversationId] as const,
  histories: (userId: string | undefined) =>
    ["assistant", "nyxagent", userId, "history"] as const,
  history: (userId: string | undefined, conversationId: string | null | undefined) =>
    ["assistant", "nyxagent", userId, "history", conversationId] as const,
};

const RUNNING_POLL_MS = 3000;

/** Agents are re-read while any of them is working, so statuses follow. */
export function agentsPollInterval(list: AssistantAgentList | undefined): number | false {
  return list?.agents.some((agent) => agent.status === "running") ? RUNNING_POLL_MS : false;
}

export function nyxBotOf(agents: readonly AssistantAgent[] | undefined) {
  return agents?.find((agent) => agent.kind === "nyxbot");
}

/** NyxBot and every specialist, destroyed ones included (the UI filters). */
export function useNyxBotAgents(enabled = true, options: { readonly refetchOnMount?: "always" } = {}) {
  const userId = useAuthStore((state) => state.user?.id);
  const live = useNyxAgentLiveConnected();
  return useQuery({
    queryKey: nyxBotQueryKeys.agents(userId),
    queryFn: () => nyxBotApi.agents(true),
    enabled: enabled && Boolean(userId),
    retry: false,
    ...options,
    refetchInterval: (query) => livePollInterval(agentsPollInterval(query.state.data), live),
  });
}

/** One agent with its memory and threads. */
export function useNyxBotAgent(agentId: string | undefined, enabled = true, options: { readonly refetchOnMount?: "always" } = {}) {
  const userId = useAuthStore((state) => state.user?.id);
  return useQuery({
    queryKey: nyxBotQueryKeys.agent(userId, agentId),
    queryFn: () => nyxBotApi.agent(agentId!),
    ...options,
    enabled: enabled && Boolean(userId && agentId),
    retry: false,
  });
}

/** Settings-only; visible rows share one agent query unless their route differs. */
export function useGuestReadiness(agentId: string | undefined, enabled: boolean, conversationId?: string) {
  const userId = useAuthStore((state) => state.user?.id);
  return useQuery({
    queryKey: nyxBotQueryKeys.guestReadiness(userId, agentId, conversationId),
    queryFn: () => nyxBotApi.guestReadiness(agentId!, conversationId),
    refetchInterval: (query) => query.state.data?.status === "setting_up" ? 2_000 : false,
    enabled: enabled && Boolean(userId && agentId),
    staleTime: 30_000,
    retry: false,
  });
}

function useAgentsMutation<TVariables, TResult>(
  mutationFn: (variables: TVariables) => Promise<TResult>,
  alsoChannels = false,
) {
  const userId = useAuthStore((state) => state.user?.id);
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn,
    onSettled: async () => {
      await Promise.all([
        queryClient.invalidateQueries({ queryKey: nyxBotQueryKeys.agents(userId) }),
        queryClient.invalidateQueries({ queryKey: nyxBotQueryKeys.orgLimits(userId) }),
        queryClient.invalidateQueries({ queryKey: nyxBotQueryKeys.guestReadiness(userId) }),
        ...(alsoChannels
          ? [queryClient.invalidateQueries({ queryKey: nyxBotQueryKeys.channels(userId) })]
          : []),
      ]);
    },
  });
}

export function useCreateNyxBotAgent() {
  return useAgentsMutation((body: AssistantAgentCreate) => nyxBotApi.createAgent(body));
}

function patchAgentRecord(agent: AssistantAgent, id: string, body: AssistantAgentUpdate): AssistantAgent {
  if (agent.id !== id) return agent;
  return {
    ...agent,
    ...(body.name !== undefined ? { name: body.name } : {}),
    ...(body.display_name !== undefined ? { display_name: body.display_name.trim() || null } : {}),
    ...(body.description !== undefined ? { description: body.description } : {}),
    ...(body.persona !== undefined ? { persona: body.persona.trim() || null } : {}),
    ...(body.voice_instructions !== undefined ? { voice_instructions: body.voice_instructions.trim() || null } : {}),
    ...(body.model !== undefined ? { model: body.model.trim() || undefined } : {}),
    ...(body.access_mode_override !== undefined ? { access_mode_override: body.access_mode_override } : {}),
    ...(body.channel_checking_notice !== undefined ? { channel_checking_notice: body.channel_checking_notice } : {}),
    ...(body.avatar !== undefined ? { avatar: body.avatar } : {}),
  };
}

function patchGroupIdentity<T extends { id: string; name: string; display_name?: string | null }>(
  agent: T,
  id: string,
  body: AssistantAgentUpdate,
): T {
  if (agent.id !== id) return agent;
  return {
    ...agent,
    ...(body.name !== undefined ? { name: body.name } : {}),
    ...(body.display_name !== undefined ? { display_name: body.display_name.trim() || null } : {}),
  };
}

type CachedIdentity = { id: string; name: string; display_name?: string | null };

/**
 * Write one agent's confirmed change into the caches that hold a copy of it: the roster, its
 * detail, the group list and group transcripts. Other caches under the same prefixes (machine
 * access, operation scopes, group tasks) have different shapes and must not be patched.
 */
function patchAgentCaches(
  client: QueryClient,
  owner: string,
  id: string,
  patchAgent: (agent: AssistantAgent) => AssistantAgent,
  patchIdentity: <T extends CachedIdentity>(agent: T) => T,
) {
  client.setQueryData<AssistantAgentList>(nyxBotQueryKeys.agents(owner), (data) =>
    data && { ...data, agents: data.agents.map(patchAgent) });
  client.setQueryData<AssistantAgentDetail>(nyxBotQueryKeys.agent(owner, id), (data) =>
    data && { ...data, agent: patchAgent(data.agent) });
  const groupsKey = [...nyxBotQueryKeys.root(owner), "groups"];
  const patchGroup = (group: AssistantGroup): AssistantGroup => ({ ...group, members: group.members.map(patchIdentity) });
  client.setQueryData<AssistantGroup[]>([...groupsKey, "list"], (data) => data?.map(patchGroup));
  client.setQueriesData<AssistantGroupMessages>({ queryKey: [...groupsKey, "messages"] }, (data) =>
    data && {
      ...data,
      group: patchGroup(data.group),
      messages: data.messages.map((message) =>
        message.agent ? { ...message, agent: patchIdentity(message.agent) } : message),
    });
}

export function useUpdateNyxBotAgent() {
  const client = useQueryClient();
  return useAgentOwnerMutation({
    mutationFn: async ({ id, ...body }: AssistantAgentUpdate & { id: string }, guard) => {
      const owner = useAuthStore.getState().user!.id;
      await nyxBotApi.updateAgent(id, body, guard);
      guard();
      const agentsKey = nyxBotQueryKeys.agents(owner);
      const groupsKey = [...nyxBotQueryKeys.root(owner), "groups"];
      // Discard reads admitted before the write so they cannot restore stale profile values.
      await Promise.all([
        client.cancelQueries({ queryKey: agentsKey }),
        client.cancelQueries({ queryKey: groupsKey }),
      ]);
      guard();
      patchAgentCaches(
        client,
        owner,
        id,
        (agent) => patchAgentRecord(agent, id, body),
        (agent) => patchGroupIdentity(agent, id, body),
      );
    },
    onSettled: (owner) => Promise.all([
      client.invalidateQueries({ queryKey: nyxBotQueryKeys.agents(owner) }),
      client.invalidateQueries({ queryKey: [...nyxBotQueryKeys.root(owner), "groups"] }),
      client.invalidateQueries({ queryKey: nyxBotQueryKeys.orgLimits(owner) }),
      client.invalidateQueries({ queryKey: nyxBotQueryKeys.guestReadiness(owner) }),
    ]),
  });
}

/** Save (object) or clear (null) an agent's avatar; human-only PATCH. */
export function useUpdateAgentAvatar() {
  const client = useQueryClient();
  return useAgentOwnerMutation({
    mutationFn: async ({ id, avatar }: { id: string; avatar: AvatarConfig | null }, guard) => {
      const owner = useAuthStore.getState().user!.id;
      const body = avatarPatch(avatar);
      await nyxBotApi.updateAgent(id, body, guard);
      guard();
      const agentsKey = nyxBotQueryKeys.agents(owner);
      const groupsKey = [...nyxBotQueryKeys.root(owner), "groups"];
      // Discard reads admitted before the write so they cannot restore the old appearance.
      await Promise.all([
        client.cancelQueries({ queryKey: agentsKey }),
        client.cancelQueries({ queryKey: groupsKey }),
      ]);
      guard();
      const appearance = <T extends { id: string; avatar?: AvatarConfig | null }>(agent: T): T =>
        agent.id === id ? { ...agent, avatar: body.avatar } : agent;
      patchAgentCaches(client, owner, id, appearance, appearance);
    },
    onSettled: (owner) => Promise.all([
      client.invalidateQueries({ queryKey: nyxBotQueryKeys.agents(owner) }),
      client.invalidateQueries({ queryKey: [...nyxBotQueryKeys.root(owner), "groups"] }),
    ]),
  });
}

export function useSetNyxBotAgentGrants() {
  const client = useQueryClient();
  return useAgentOwnerMutation({
    mutationFn: ({ id, ...grants }: AssistantAgentGrantsRequest & { id: string }, guard) =>
      nyxBotApi.setGrants(id, grants, guard),
    onSettled: (owner) => client.invalidateQueries({ queryKey: nyxBotQueryKeys.agents(owner) }),
  });
}

/** Destroying also disconnects the agent's channel bots. */
export function useDestroyNyxBotAgent() {
  return useAgentsMutation((id: string) => nyxBotApi.destroyAgent(id), true);
}

export function useDeleteNyxBotAgent() {
  return useAgentsMutation((id: string) => nyxBotApi.deleteAgent(id), true);
}

export function useForgetNyxBotMemory() {
  return useAgentsMutation(({ agentId, noteId }: { agentId: string; noteId: string }) =>
    nyxBotApi.forget(agentId, noteId),
  );
}

export function useNyxBotSettings(enabled = true) {
  const userId = useAuthStore((state) => state.user?.id);
  return useQuery({
    queryKey: nyxBotQueryKeys.settings(userId),
    queryFn: () => nyxBotApi.settings(),
    enabled: enabled && Boolean(userId),
    retry: false,
  });
}

export function useUpdateNyxBotSettings() {
  const userId = useAuthStore((state) => state.user?.id);
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: (update: NyxAgentSettingsUpdate) => nyxBotApi.updateSettings(update),
    onMutate: () => queryClient.cancelQueries({ queryKey: nyxBotQueryKeys.settings(userId) }),
    onSuccess: (settings) => {
      queryClient.setQueryData(nyxBotQueryKeys.settings(userId), settings);
      queryClient.setQueryData<AssistantAgentList>(nyxBotQueryKeys.agents(userId), (current) =>
        current ? {...current, limits:settings} : current);
      void queryClient.invalidateQueries({ queryKey: ["agent-skills", userId] });
      void queryClient.invalidateQueries({ queryKey: ["attached-skill-preview", userId] });
      void queryClient.invalidateQueries({queryKey:nyxBotQueryKeys.agents(userId)});
    },
  });
}

export function useNyxBotChannels(enabled = true) {
  const userId = useAuthStore((state) => state.user?.id);
  return useQuery({
    queryKey: nyxBotQueryKeys.channels(userId),
    queryFn: () => nyxBotApi.channels(),
    enabled: enabled && Boolean(userId),
    retry: false,
  });
}

/** Channel changes move bots between agents, so both lists refresh. */
export function useConnectNyxBotChannel() {
  return useAgentsMutation(
    ({ botId, agentId }: { botId: string; agentId?: string }) =>
      nyxBotApi.connectChannel(botId, agentId),
    true,
  );
}

export function useLinkNyxBotChannel() {
  return useAgentsMutation(
    ({ channelAgentId, agentId }: { channelAgentId: string; agentId: string }) =>
      nyxBotApi.linkChannel(channelAgentId, agentId),
    true,
  );
}

export function useRetryNyxBotChannelGateway() {
  return useAgentsMutation(
    ({ channelAgentId }: { channelAgentId: string }) => nyxBotApi.retryChannelGateway(channelAgentId),
    true,
  );
}

export function useSetNyxBotPrivateChats() {
  return useAgentsMutation(
    ({
      channelAgentId,
      privateChats,
    }: {
      channelAgentId: string;
      privateChats: "owner" | "everyone";
    }) => nyxBotApi.setPrivateChats(channelAgentId, privateChats),
    true,
  );
}

export function useSetChannelListening() {
  return useAgentsMutation(
    ({ id, enabled }: { id: string; enabled: boolean }) => nyxBotApi.setListenOnly(id, enabled),
    true,
  );
}

export function useChannelForwarding(id: string, enabled: boolean) {
  const userId = useAuthStore((state) => state.user?.id);
  const client = useQueryClient();
  const queryKey = ["channel-forwarding", userId, id];
  const current = useQuery({
    queryKey,
    enabled: enabled && Boolean(userId),
    queryFn: () => nyxBotApi.channelForwarding(id),
    retry: false,
  });
  const save = useMutation({
    mutationFn: (read: () => string) => nyxBotApi.channelForwarding(id, read()),
    onSuccess: (origin) => client.setQueryData(queryKey, origin),
    gcTime: 0,
    retry: false,
  });
  return { current, save };
}

export function useSetNyxBotPrivateChatPosts() {
  return useAgentsMutation(
    ({ channelAgentId, enabled, applyToExisting }: {
      channelAgentId: string; enabled: boolean; applyToExisting: boolean;
    }) => nyxBotApi.setPrivateChatPosts(channelAgentId, enabled, applyToExisting),
    true,
  );
}

/** The chats a channel bot is in (loaded when its list is opened). */
export function useNyxBotChannelChats(channelAgentId: string, enabled = true) {
  const userId = useAuthStore((state) => state.user?.id);
  return useQuery({
    queryKey: nyxBotQueryKeys.channelChats(userId, channelAgentId),
    queryFn: () => nyxBotApi.channelChats(channelAgentId),
    enabled: enabled && Boolean(userId),
    retry: false,
  });
}

/** A chat's own agent starts a new thread, so thread lists refresh too. */
export function useUpdateNyxBotChannelChat() {
  const userId = useAuthStore((state) => state.user?.id);
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: ({
      channelAgentId,
      chatId,
      settings,
    }: {
      channelAgentId: string;
      chatId: string;
      settings: NyxAgentChannelChatSettings;
    }) => nyxBotApi.updateChannelChat(channelAgentId, chatId, settings),
    onSettled: async () => {
      await Promise.all([
        queryClient.invalidateQueries({ queryKey: nyxBotQueryKeys.channels(userId) }),
        queryClient.invalidateQueries({ queryKey: nyxBotQueryKeys.threads(userId) }),
        queryClient.invalidateQueries({ queryKey: nyxBotQueryKeys.guestReadiness(userId) }),
      ]);
    },
  });
}

export function useDisconnectNyxBotChannel() {
  return useAgentsMutation(
    (channelAgentId: string) => nyxBotApi.disconnectChannel(channelAgentId),
    true,
  );
}

/**
 * The agent a screen is about: the open thread's agent, else the agent named
 * in the URL, else NyxBot.
 */
export function selectedAgentOf(
  agents: readonly AssistantAgent[] | undefined,
  conversationAgentId: string | undefined,
  searchAgentId: string | undefined,
): AssistantAgent | undefined {
  const id = conversationAgentId ?? searchAgentId;
  return (id ? agents?.find((agent) => agent.id === id) : undefined) ?? nyxBotOf(agents);
}

export function useRememberNyxBotMemory() {
  return useAgentsMutation(
    ({
      agentId,
      text,
      replaceId,
    }: {
      agentId: string;
      text: string;
      replaceId?: string;
    }) => nyxBotApi.remember(agentId, text, replaceId),
  );
}


export function useNyxBotChannelThreads(channelId: string, chatId: string, state: "active" | "all", enabled: boolean) {
  const userId = useAuthStore((s) => s.user?.id);
  const live = useNyxAgentLiveConnected();
  return useInfiniteQuery({
    queryKey: [...nyxBotQueryKeys.channelChats(userId, channelId), chatId, "threads", state],
    queryFn: ({ pageParam }) => nyxBotApi.channelThreads(channelId, chatId, state, pageParam),
    initialPageParam: undefined as string | undefined,
    getNextPageParam: (page) => page.next_cursor ?? undefined,
    enabled: enabled && Boolean(userId), retry: false,
    refetchInterval: livePollInterval(15_000, live),
  });
}

export function useStopNyxBotChannelThread() {
  return useAgentsMutation(({ channelId, chatId, threadId }: { channelId: string; chatId: string; threadId: string }) =>
    nyxBotApi.stopChannelThread(channelId, chatId, threadId), true);
}

/** Check the first page before creating a connection that needs a model declaration. */
export function useCustomModelProvider() {
  const userId = useAuthStore((state) => state.user?.id);
  const ownEnabled = useFeature(FEATURE_FLAG.OWN_MODEL_KEYS);
  const platformEnabled = useFeature(FEATURE_FLAG.INFERENCE_PLATFORM_MODELS);
  const enabled = Boolean(userId) && ownEnabled && platformEnabled;
  const query = useQuery({
    queryKey: [...nyxBotQueryKeys.root(userId), "custom-model-provider"],
    queryFn: async () => {
      const page = await nyxBotApi.platformModels();
      return page.own_key_providers?.find((provider) => provider.slug === null) ?? null;
    },
    enabled,
    gcTime: 0,
    retry: false,
  });
  return { ...query, data: enabled && !query.isError ? query.data : null };
}

/** The models NyxAgent offers this owner. */
export function useNyxAgentModels(enabled = true, context?: { agentId?: string; conversationId?: string }) {
  useUiTranslation();
  const userId = useAuthStore((state) => state.user?.id);
  const ownEnabled = useFeature(FEATURE_FLAG.OWN_MODEL_KEYS);
  const platformEnabled = useFeature(FEATURE_FLAG.INFERENCE_PLATFORM_MODELS);
  const policy = useFeature(FEATURE_FLAG.ASSISTANT_MODEL_POLICY);
  const legacy = useQuery({
    queryKey: policy ? [...nyxBotQueryKeys.models(userId), "policy", context] : nyxBotQueryKeys.models(userId),
    queryFn: () => nyxBotApi.models(policy ? context : undefined),
    enabled: enabled && Boolean(userId),
    retry: false,
    staleTime: 60_000,
  });
  const platform = useQuery({
    queryKey: [...nyxBotQueryKeys.models(userId), "platform", context?.conversationId ?? null, context?.agentId ?? null],
    queryFn: async () => {
      const rows: (NyxAgentModel & { components: RetailComponent[] })[] = [];
      let providers: OwnProvider[] | undefined;
      const seen = new Set<string>();
      let after: string | undefined;
      do {
        const page = await nyxBotApi.platformModels(context, after);
        if (!after) providers = page.own_key_providers;
        for (const model of page.models) {
          // The assistant manifest selects the default tariff; other variants
          // cannot advertise prices or image support for this selection.
          const prices = model.retail_prices.filter((price) => price.available && Object.keys(price.variant).length === 0);
          rows.push({
            id: model.id, label: model.display_name, policy_order: model.policy_order,
            available: model.availability !== "unavailable" && prices.length > 0,
            input_modalities: prices.some((price) => price.image_input) ? ["text", "image"] : ["text"],
            components: prices.flatMap((price) => price.components),
          });
        }
        after = page.next_after ?? undefined;
        if (after && seen.has(after)) throw new Error("Model pagination did not advance");
        if (after) seen.add(after);
      } while (after);
      return {rows, providers};
    },
    enabled: enabled && Boolean(userId) && platformEnabled,
    retry: false,
    staleTime: 0,
  });
  // A platform outage never hides or authorizes legacy profiles. Cached platform
  // names cannot survive flag-off, actor changes or a failed live refresh.
  const page = platformEnabled && !platform.isError ? platform.data : undefined;
  const ownProviders = ownEnabled ? page?.providers : undefined;
  const personal: NyxAgentModel[] = ownProviders?.flatMap(p => p.connections.flatMap(c => c.models.map(m => ({
    id:m.id, label:[m.name,c.label,translateUi("Your key")].join(" · "),available:true,
    input_modalities:c.declaration?.images ? ["text","image"] : ["text"],
  })))) ?? [];
  const models = page?.rows.map(({ components, ...model }) => ({
    ...model,
    description: [
      translateUi("Model usage billed to you"),
      ...components.map((part) => translateUi("{{metric}}: {{price}}", {
        metric: componentLabel(part),
        price: part.explicit_free ? translateUi("Free") : formatBillingPrice(part.metric, part.credits_per_unit, "row"),
      })),
    ].join(" · "),
  }));
  const data = legacy.data && [...legacy.data, ...(models ?? []), ...personal];
  if (data && policy) {
    const order = (row: NyxAgentModel) => row.id === "auto" ? -1 : row.policy_order ?? Number.MAX_SAFE_INTEGER;
    data.sort((a, b) => order(a) - order(b));
  }
  return { ...legacy, data, ownProviders };
}

/** Select a thread's model; refreshes the thread and its agent's thread list. */
export function useChangeNyxAgentModel() {
  const userId = useAuthStore((state) => state.user?.id);
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: ({ conversationId, model, reasoningEffort }: { conversationId: string; model: string; reasoningEffort?: string | null }) =>
      reasoningEffort === undefined ? nyxBotApi.changeModel(conversationId, model)
        : nyxBotApi.changeModel(conversationId, model, reasoningEffort),
    onSettled: async (_data, _error, { conversationId }) => {
      await Promise.all([
        queryClient.invalidateQueries({ queryKey: nyxBotQueryKeys.history(userId, conversationId) }),
        queryClient.invalidateQueries({ queryKey: nyxBotQueryKeys.threads(userId) }),
        queryClient.invalidateQueries({ queryKey: nyxBotQueryKeys.guestReadiness(userId) }),
      ]);
    },
  });
}

export function usePreviewOrgChannel() {
  return useMutation({ mutationFn: ({ botId, agentId, channelId }: { botId: string; agentId: string; channelId?: string }) => nyxBotApi.previewChannel(botId, agentId, channelId) });
}

export function useNyxBotOrgLimits(enabled: boolean) {
  const userId = useAuthStore((s) => s.user?.id);
  return useQuery({queryKey:nyxBotQueryKeys.orgLimits(userId), queryFn:nyxBotApi.organizationLimits,
    enabled:enabled && Boolean(userId), retry:false, staleTime:0, refetchOnMount:"always"});
}
export function useUpdateNyxBotOrgLimit() {
  const userId = useAuthStore((s) => s.user?.id);
  const client = useQueryClient();
  return useMutation({
    mutationFn:({orgId, max_live_subagents}:{orgId:string;max_live_subagents:number}) =>
      nyxBotApi.updateOrganizationLimit(orgId, max_live_subagents),
    onSuccess: async (entry) => {
      client.setQueryData<import("@/schemas/assistant-nyxagent").NyxBotOrgLimits>(nyxBotQueryKeys.orgLimits(userId), (current) =>
        current ? {...current, organizations:current.organizations.map((org) => org.org_id === entry.org_id ? entry : org)} : current);
      await Promise.all([
        client.invalidateQueries({queryKey:nyxBotQueryKeys.orgLimits(userId)}),
        client.invalidateQueries({queryKey:nyxBotQueryKeys.agents(userId)}),
      ]);
    },
  });
}
