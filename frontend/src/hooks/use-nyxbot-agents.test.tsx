import { act, renderHook, waitFor } from "@testing-library/react";
import { focusManager, QueryClient, QueryClientProvider } from "@tanstack/react-query";
import type { ReactNode } from "react";
import { afterEach, expect, it, vi } from "vitest";
import { nyxBotApi } from "@/lib/assistant/nyxbot-api";
import { nyxBotQueryKeys, useConnectNyxBotChannel, useRetryNyxBotChannelGateway, useCreateNyxBotAgent, useNyxBotAgents, useNyxAgentModels, useUpdateAgentAvatar, useUpdateNyxBotAgent, useUpdateNyxBotSettings, useNyxBotOrgLimits } from "./use-nyxbot-agents";
import { nyxAgentSettingsSchema, type NyxAgentSettings } from "@/schemas/assistant-nyxagent";
import { useNyxAgentLive } from "./use-nyxagent-live";
import { resetNyxAgentLiveForTests } from "@/lib/assistant/nyxagent-live";
import { defaultAvatar } from "@/lib/assistant/agent-avatar-model";
import { useAuthStore } from "@/stores/auth-store";

const client = new QueryClient({ defaultOptions: { mutations: { retry: false } } });
function wrapper({ children }: { children: ReactNode }) {
  return <QueryClientProvider client={client}>{children}</QueryClientProvider>;
}
afterEach(() => {
  client.clear();
  vi.restoreAllMocks();
  resetNyxAgentLiveForTests();
  globalThis.__nyxidAssistantHttpMock = undefined;
  useAuthStore.setState({ user: null });
});

function rosterFixture() {
  useAuthStore.getState().setUser({
    id: "owner", email: "owner@example.com", display_name: "Owner", avatar_url: null,
    email_verified: true, mfa_enabled: false, is_admin: false, is_active: true,
    created_at: "2026-11-06T00:00:00Z",
  });
  const row = {
    id: "new-specialist", kind: "specialist", name: "restaurant", description: "Dining",
    specialty: null, created_by: "user", status: "idle", services: [], account_read: false,
    pending_requests: [], last_reply: null, home_conversation_id: `nyxa-${"a".repeat(32)}`,
    memory_count: 0, created_at: "2026-11-06T00:00:00Z", last_active_at: "2026-11-06T00:00:00Z",
    destroyed_at: null,
  };
  const state = { agents: [] as (typeof row)[], reads: 0, destroyedTruncated: false };
  globalThis.__nyxidAssistantHttpMock = ({ endpoint, init }) => {
    if (endpoint === "/assistant/nyxagent/agents" && init.method === "POST") {
      state.agents = [row];
      return new Response(JSON.stringify({ id: row.id, name: row.name, home_conversation_id: row.home_conversation_id }));
    }
    if (endpoint === "/assistant/nyxagent/agents?include_destroyed=true") {
      state.reads++;
      return new Response(JSON.stringify({ agents: state.agents, destroyed_truncated: state.destroyedTruncated, limits: {
        skip_destructive_confirmation: false, max_live_subagents: 8,
        max_concurrent_subagent_turns: 3, max_live_subagents_limit: 32,
        max_concurrent_subagent_turns_limit: 8,
      } }));
    }
    throw new Error(`Unexpected request: ${endpoint}`);
  };
  return { state, row };
}

it("discovers an empty-home specialist after creation and a fresh query cache", async () => {
  const { row, state } = rosterFixture();
  const first = renderHook(() => ({ agents: useNyxBotAgents(), create: useCreateNyxBotAgent() }), { wrapper });
  await waitFor(() => expect(first.result.current.agents.isSuccess).toBe(true));
  await act(async () => {
    await first.result.current.create.mutateAsync({ name: row.name, description: row.description, services: [], account_read: false });
  });
  await waitFor(() => expect(first.result.current.agents.data?.agents[0]?.id).toBe(row.id));
  expect(first.result.current.agents.data?.agents[0]?.last_reply).toBeNull();
  first.unmount();
  client.clear();
  const reads = state.reads;
  const reloaded = renderHook(useNyxBotAgents, { wrapper });
  await waitFor(() => expect(reloaded.result.current.data?.agents[0]?.id).toBe(row.id));
  expect(state.reads).toBeGreaterThan(reads);
  reloaded.unmount();
});

it("keeps archive truncation metadata from the roster response", async () => {
  const { state } = rosterFixture();
  state.destroyedTruncated = true;
  const view = renderHook(useNyxBotAgents, { wrapper });
  await waitFor(() => expect(view.result.current.data?.destroyed_truncated).toBe(true));
  view.unmount();
});

it("preserves ordinary roster cache behavior while creation opts into a mount refetch",async () => {
  const {state}=rosterFixture();
  const capacityClient=new QueryClient({defaultOptions:{queries:{retry:false,staleTime:60_000}}});
  capacityClient.setQueryData(nyxBotQueryKeys.agents("owner"),await nyxBotApi.agents());
  state.reads=0;
  const wrapper=({children}:{children:ReactNode}) => <QueryClientProvider client={capacityClient}>{children}</QueryClientProvider>;
  const ordinary=renderHook(() => useNyxBotAgents(),{wrapper});
  await act(async () => {});
  expect(state.reads).toBe(0);
  const creation=renderHook(() => useNyxBotAgents(true,{refetchOnMount:"always"}),{wrapper});
  try {
    await waitFor(() => expect(state.reads).toBe(1));
    expect(ordinary.result.current.isSuccess).toBe(true);
    expect(creation.result.current.isSuccess).toBe(true);
  } finally {
    ordinary.unmount();
    creation.unmount();
    capacityClient.clear();
  }
});

it("keeps organization capacity refreshing on window focus",async () => {
  rosterFixture();
  const capacityClient=new QueryClient({defaultOptions:{queries:{retry:false,staleTime:60_000}}});
  const entry={org_id:"org-team",name:"Team",slug:"team",role:"admin" as const,can_edit:true,live_specialists:1,max_live_subagents:1};
  const read=vi.spyOn(nyxBotApi,"organizationLimits").mockImplementation(async () => ({organizations:[{...entry}],max_live_subagents_limit:32}));
  const wrapper=({children}:{children:ReactNode}) => <QueryClientProvider client={capacityClient}>{children}</QueryClientProvider>;
  const view=renderHook(() => useNyxBotOrgLimits(true),{wrapper});
  try {
    await waitFor(() => expect(view.result.current.data?.organizations[0]?.max_live_subagents).toBe(1));
    act(() => focusManager.setFocused(false));
    entry.max_live_subagents=2;
    act(() => focusManager.setFocused(true));
    await waitFor(() => expect(view.result.current.data?.organizations[0]?.max_live_subagents).toBe(2));
    expect(read).toHaveBeenCalledTimes(2);
  } finally {
    view.unmount();
    capacityClient.clear();
    focusManager.setFocused(undefined);
  }
});

it("finishes a personal settings save and publishes capacity while the agents refetch is pending", async () => {
  rosterFixture();
  const view=renderHook(() => ({agents:useNyxBotAgents(),update:useUpdateNyxBotSettings()}),{wrapper});
  await waitFor(() => expect(view.result.current.agents.isSuccess).toBe(true));
  const saved=nyxAgentSettingsSchema.parse({...view.result.current.agents.data!.limits,max_live_subagents:12});
  const refreshed={...view.result.current.agents.data!,limits:saved};
  vi.spyOn(nyxBotApi,"updateSettings").mockResolvedValue(saved);
  let finishRefetch!: (value:typeof refreshed) => void;
  const refetch=vi.spyOn(nyxBotApi,"agents").mockImplementationOnce(() => new Promise(resolve => {finishRefetch=resolve;}));
  let saving!: Promise<NyxAgentSettings>;
  act(() => {saving=view.result.current.update.mutateAsync({max_live_subagents:12});});
  try {
    await waitFor(() => expect(refetch).toHaveBeenCalledOnce());
    await waitFor(() => expect(view.result.current.update.isSuccess).toBe(true));
    expect(view.result.current.agents.isFetching).toBe(true);
    expect(view.result.current.agents.data?.limits.max_live_subagents).toBe(12);
    expect(client.getQueryData(nyxBotQueryKeys.settings("owner"))).toEqual(saved);
    await expect(saving).resolves.toEqual(saved);
  } finally {
    await act(async () => {finishRefetch(refreshed);await saving;});
    view.unmount();
  }
});

it("discovers a tool-created specialist through its empty-home live event", async () => {
  const { state, row } = rosterFixture();
  const http = globalThis.__nyxidAssistantHttpMock!;
  let stream!: ReadableStreamDefaultController<Uint8Array>;
  const encoder = new TextEncoder();
  globalThis.__nyxidAssistantHttpMock = (request) => request.endpoint === "/assistant/nyxagent/live"
    ? new Response(new ReadableStream<Uint8Array>({ start(controller) { stream = controller; } }), { headers: { "content-type": "text/event-stream" } })
    : http(request);
  const view = renderHook(() => { useNyxAgentLive(true); return useNyxBotAgents(); }, { wrapper });
  await waitFor(() => expect(view.result.current.isSuccess).toBe(true));
  state.agents = [row];
  act(() => {
    stream.enqueue(encoder.encode(`data: ${JSON.stringify({ type: "conversation", id: row.home_conversation_id, group_id: null, turn_id: null, messages: 0 })}\n\n`));
  });
  await waitFor(() => expect(view.result.current.data?.agents[0]?.id).toBe(row.id), { timeout: 4000 });
  view.unmount();
});

it("invalidates channels and agents after a rejected connect", async () => {
  const key = nyxBotQueryKeys.channels(undefined);
  client.setQueryData(key, []);
  vi.spyOn(nyxBotApi, "connectChannel").mockRejectedValue(new Error("Gateway refused"));
  const invalidate = vi.spyOn(client, "invalidateQueries");
  const { result, unmount } = renderHook(useConnectNyxBotChannel, { wrapper });
  await act(async () => {
    await expect(result.current.mutateAsync({ botId: "bot", agentId: "agent" })).rejects.toThrow("Gateway refused");
  });
  expect(invalidate).toHaveBeenCalledWith({ queryKey: key });
  expect(invalidate).toHaveBeenCalledWith({ queryKey: nyxBotQueryKeys.agents(undefined) });
  expect(client.getQueryState(key)?.isInvalidated).toBe(true);
  unmount();
});

it("2183 refreshes actual transport and activation after a retry", async () => {
  vi.spyOn(nyxBotApi, "retryChannelGateway").mockResolvedValue({ code: "gateway_rejected_request" });
  const invalidate = vi.spyOn(client, "invalidateQueries");
  const { result, unmount } = renderHook(useRetryNyxBotChannelGateway, { wrapper });
  await act(async () => { await result.current.mutateAsync({ channelAgentId: "channel" }); });
  expect(nyxBotApi.retryChannelGateway).toHaveBeenCalledWith("channel");
  expect(invalidate).toHaveBeenCalledWith({ queryKey: nyxBotQueryKeys.channels(undefined) });
  unmount();
});


it("loads all entitled platform pages only when enabled, with context and certified images", async () => {
  rosterFixture();
  const legacy = vi.spyOn(nyxBotApi, "models").mockResolvedValue([{ id: "nyxagent/chat", label: "Legacy", available: true }]);
  const platform = vi.spyOn(nyxBotApi, "platformModels").mockImplementation(async (_context, after): ReturnType<typeof nyxBotApi.platformModels> => ({
    models: [{ id: after ? "nyxid/gpt-next" : "nyxid/gpt-5", display_name: "Public model", description: "", availability: "request_dependent",
      capabilities: { protocols: ["openai_chat"], input_modalities: ["image"], output_modalities: ["text"] },
      retail_prices: [{ variant: {}, available: true, components: [{ metric: "input_tokens", selector: { kind: "input_uncached" }, credits_per_unit: "0.001", explicit_free: false }],
        image_input: after ? null : { mime_types: ["image/png"], max_images: 10, max_file_bytes: 100, max_total_file_bytes: 200, max_request_bytes: 300, accounting: "inclusive" } }, ...(after ? [{ variant: { tier: "alternate" }, available: true, components: [],
        image_input: { mime_types: ["image/png"], max_images: 10, max_file_bytes: 100, max_total_file_bytes: 200, max_request_bytes: 300, accounting: "inclusive" } }] : [])],
    }], next_after: after ? null : "nyxid/gpt-5",
  }));
  const view = renderHook(() => useNyxAgentModels(true, { agentId: "specialist" }), { wrapper });
  await waitFor(() => expect(view.result.current.data?.length).toBe(1));
  expect(legacy).toHaveBeenCalledOnce();
  expect(platform).not.toHaveBeenCalled();
  act(() => { useAuthStore.setState((state) => ({ user: { ...state.user!, capabilities: { ...state.user!.capabilities, enabled_features: ["inference:platform-models"] } } })); });
  await waitFor(() => expect(view.result.current.data?.length).toBe(3));
  expect(platform).toHaveBeenNthCalledWith(1, { agentId: "specialist" }, undefined);
  expect(platform).toHaveBeenNthCalledWith(2, { agentId: "specialist" }, "nyxid/gpt-5");
  expect(view.result.current.data?.[1]?.input_modalities).toEqual(["text", "image"]);
  expect(view.result.current.data?.[2]?.input_modalities).toEqual(["text"]);
  expect(view.result.current.data?.[1]?.description).toContain("input tokens: 0.001 credits / unit");
  expect(view.result.current.data?.[1]?.description).not.toContain("input_uncached");
  act(() => { useAuthStore.setState((state) => ({ user: { ...state.user!, capabilities: { ...state.user!.capabilities, enabled_features: [] } } })); });
  await waitFor(() => expect(view.result.current.data?.map((m) => m.id)).toEqual(["nyxagent/chat"]));
  view.unmount();
});

it("publishes a confirmed avatar to roster, details and crew snapshots for only the acting account", async () => {
  const {row} = rosterFixture();
  const avatar = defaultAvatar(row.id, row.kind);
  const peer = {...row, id:"peer", avatar:null};
  const listed = {...row, avatar:null};
  const listKey = nyxBotQueryKeys.agents("owner");
  const detailKey = nyxBotQueryKeys.agent("owner",row.id);
  const groupKey = [...nyxBotQueryKeys.root("owner"),"groups","list"];
  const messagesKey = [...nyxBotQueryKeys.root("owner"),"groups","messages","crew"];
  const otherKey = nyxBotQueryKeys.agents("other-owner");
  client.setQueryData(listKey,{agents:[listed,peer],destroyed_truncated:true,limits:{max_live_subagents:8}});
  client.setQueryData(detailKey,{agent:listed,memory:[{id:"note"}],threads:[{id:"thread"}]});
  client.setQueryData(groupKey,[{id:"crew",members:[listed,peer],name:"Team"}]);
  client.setQueryData(messagesKey,{group:{id:"crew",members:[listed,peer]},messages:[{seq:1,agent:listed},{seq:2,agent:null}],before_seq:7});
  client.setQueryData(otherKey,{agents:[listed]});
  vi.spyOn(nyxBotApi,"updateAgent").mockResolvedValue();
  const view=renderHook(useUpdateAgentAvatar,{wrapper});
  await act(async()=>{await view.result.current.mutateAsync({id:row.id,avatar});});
  expect(client.getQueryData(listKey)).toMatchObject({agents:[{id:row.id,avatar},{id:"peer",avatar:null}],destroyed_truncated:true,limits:{max_live_subagents:8}});
  expect(client.getQueryData(detailKey)).toMatchObject({agent:{avatar},memory:[{id:"note"}],threads:[{id:"thread"}]});
  expect(client.getQueryData(groupKey)).toMatchObject([{name:"Team",members:[{avatar},{id:"peer",avatar:null}]}]);
  expect(client.getQueryData(messagesKey)).toMatchObject({group:{members:[{avatar},{avatar:null}]},messages:[{seq:1,agent:{avatar}},{seq:2,agent:null}],before_seq:7});
  expect(client.getQueryData(otherKey)).toEqual({agents:[listed]});
  await act(async()=>{await view.result.current.mutateAsync({id:row.id,avatar:null});});
  expect(client.getQueryData(detailKey)).toMatchObject({agent:{avatar:null}});
  expect(client.getQueryData(groupKey)).toMatchObject([{members:[{avatar:null},{avatar:null}]}]);
  view.unmount();
});
it("cancels an older roster read so its late response cannot undo a saved avatar", async () => {
  const {row}=rosterFixture();
  const key=nyxBotQueryKeys.agents("owner");
  const before={agents:[{...row,avatar:null}]};
  client.setQueryData(key,before);
  let finish!: (value: typeof before)=>void;
  const oldRead=client.fetchQuery({queryKey:key,queryFn:()=>new Promise<typeof before>(resolve=>{finish=resolve;})}).catch(()=>undefined);
  const avatar=defaultAvatar(row.id,row.kind);
  vi.spyOn(nyxBotApi,"updateAgent").mockResolvedValue();
  const view=renderHook(useUpdateAgentAvatar,{wrapper});
  await act(async()=>{await view.result.current.mutateAsync({id:row.id,avatar});});
  await act(async()=>{finish(before);await oldRead;});
  expect(client.getQueryData(key)).toMatchObject({agents:[{avatar}]});
  view.unmount();
});
it("keeps the prior appearance when a write fails or its response belongs to the previous account", async () => {
  const {row}=rosterFixture();
  const key=nyxBotQueryKeys.agents("owner");
  const before={agents:[{...row,avatar:null}]};
  client.setQueryData(key,before);
  const avatar=defaultAvatar(row.id,row.kind);
  const write=vi.spyOn(nyxBotApi,"updateAgent").mockRejectedValueOnce(new Error("Save failed"));
  const view=renderHook(useUpdateAgentAvatar,{wrapper});
  await act(async()=>{await expect(view.result.current.mutateAsync({id:row.id,avatar})).rejects.toThrow("Save failed");});
  expect(client.getQueryData(key)).toEqual(before);
  let finish!:()=>void;
  write.mockImplementationOnce(()=>new Promise<void>(resolve=>{finish=resolve;}));
  let pending!:Promise<void>;
  act(()=>{pending=view.result.current.mutateAsync({id:row.id,avatar});});
  const rejected=expect(pending).rejects.toThrow("account changed");
  await waitFor(()=>expect(write).toHaveBeenCalledTimes(2));
  act(()=>useAuthStore.setState({user:{id:"other-owner"} as never}));
  await act(async()=>{finish();await rejected;});
  expect(client.getQueryData(key)).toEqual(before);
  expect(client.getQueryData(nyxBotQueryKeys.agents("other-owner"))).toBeUndefined();
  view.unmount();
});

it("updates roster, detail, and group caches on profile edits and cancels stale reads", async () => {
  const { row } = rosterFixture();
  const initial = { ...row, name: "mia", display_name: null as string | null };
  const listKey = nyxBotQueryKeys.agents("owner");
  const detailKey = nyxBotQueryKeys.agent("owner", row.id);
  const groupKey = [...nyxBotQueryKeys.root("owner"), "groups", "list"];
  const messagesKey = [...nyxBotQueryKeys.root("owner"), "groups", "messages", "crew"];
  const beforeList = { agents: [initial], destroyed_truncated: false, limits: { max_live_subagents: 8 } };
  client.setQueryData(listKey, beforeList);
  client.setQueryData(detailKey, { agent: initial, memory: [], threads: [] });
  client.setQueryData(groupKey, [{ id: "crew", members: [initial], name: "Team" }]);
  client.setQueryData(messagesKey, { group: { id: "crew", members: [initial] }, messages: [{ seq: 1, agent: initial }], before_seq: 1 });

  let finishOldRead!: (value: typeof beforeList) => void;
  const oldRead = client
    .fetchQuery({
      queryKey: listKey,
      queryFn: () => new Promise<typeof beforeList>((resolve) => { finishOldRead = resolve; }),
    })
    .catch(() => undefined);

  vi.spyOn(nyxBotApi, "updateAgent").mockResolvedValue();
  const view = renderHook(useUpdateNyxBotAgent, { wrapper });
  await act(async () => {
    await view.result.current.mutateAsync({ id: row.id, name: "mia-2", display_name: "小秘书" });
  });
  await act(async () => {
    finishOldRead(beforeList);
    await oldRead;
  });

  expect(client.getQueryData(listKey)).toMatchObject({ agents: [{ id: row.id, name: "mia-2", display_name: "小秘书" }] });
  expect(client.getQueryData(detailKey)).toMatchObject({ agent: { id: row.id, name: "mia-2", display_name: "小秘书" } });
  expect(client.getQueryData(groupKey)).toMatchObject([{ members: [{ id: row.id, name: "mia-2", display_name: "小秘书" }] }]);
  expect(client.getQueryData(messagesKey)).toMatchObject({
    group: { members: [{ id: row.id, name: "mia-2", display_name: "小秘书" }] },
    messages: [{ seq: 1, agent: { id: row.id, name: "mia-2", display_name: "小秘书" } }],
  });
  view.unmount();
});

it("leaves other caches under the agent and group prefixes alone when saving a profile or avatar", async () => {
  const { row } = rosterFixture();
  const initial = { ...row, name: "mia", display_name: null as string | null, avatar: null };
  const listKey = nyxBotQueryKeys.agents("owner");
  const detailKey = nyxBotQueryKeys.agent("owner", row.id);
  const machineKey = [...listKey, row.id, "machine-access"];
  const operationsKey = [...listKey, row.id, "operations"];
  const tasksKey = [...nyxBotQueryKeys.root("owner"), "groups", "crew", "tasks"];
  const machineAccess = { machines: [{ id: "machine" }] };
  const operations = { services: [] };
  const tasks = { tasks: [{ id: "task" }] };
  client.setQueryData(listKey, { agents: [initial] });
  client.setQueryData(detailKey, { agent: initial, memory: [], threads: [] });
  client.setQueryData(machineKey, machineAccess);
  client.setQueryData(operationsKey, operations);
  client.setQueryData(tasksKey, tasks);
  vi.spyOn(nyxBotApi, "updateAgent").mockResolvedValue();

  const profile = renderHook(useUpdateNyxBotAgent, { wrapper });
  await act(async () => {
    await profile.result.current.mutateAsync({ id: row.id, display_name: "小秘书" });
  });
  const avatar = defaultAvatar(row.id, row.kind);
  const appearance = renderHook(useUpdateAgentAvatar, { wrapper });
  await act(async () => {
    await appearance.result.current.mutateAsync({ id: row.id, avatar });
  });

  expect(client.getQueryData(detailKey)).toMatchObject({ agent: { display_name: "小秘书", avatar } });
  expect(client.getQueryData(listKey)).toMatchObject({ agents: [{ display_name: "小秘书", avatar }] });
  expect(client.getQueryData(machineKey)).toBe(machineAccess);
  expect(client.getQueryData(operationsKey)).toBe(operations);
  expect(client.getQueryData(tasksKey)).toBe(tasks);
  profile.unmount();
  appearance.unmount();
});
