import { describe, expect, it } from "vitest";
import {
  assistantAgentCreateSchema,
  assistantAgentDetailSchema,
  assistantAgentListSchema,
  assistantAgentProfileSchema,
  assistantGroupFormSchema,
  assistantGroupMessagesSchema,
  assistantGroupPostedSchema,
  nyxAgentAcknowledgementSchema,
  nyxAgentAttachmentSchema,
  nyxAgentChannelAgentSchema,
  nyxAgentChannelConnectSchema,
  nyxAgentChannelListSchema,
  nyxAgentConversationSchema,
  nyxAgentHistorySchema,
  nyxAgentEventSchema,
  nyxAgentMessageSchema,
  nyxAgentModelSchema,
  nyxAgentSettingsFormSchema,
  nyxAgentSettingsSchema,
} from "./assistant-nyxagent";

const orchestrator = `nyxa-${"a".repeat(32)}`;
const specialistThread = `nyxa-${"b".repeat(32)}`;
const at = "2026-09-28T00:00:00Z";

const legacyConversation = {
  id: orchestrator,
  title: "Chat",
  model: "nyxagent/chat",
  access_mode: "ask",
  created_at: at,
  last_message_at: at,
  message_count: 2,
  pending_acknowledgements: 0,
  active_turn: null,
  context_reset_at: null,
};

it("retains unread PDF coverage when legacy classification times out", () => {
  const pdf = {
    classification: "unknown",
    text_pages: [],
    image_pages: [],
    unread_pages: [1, 2],
    reason: "render_timeout",
  };
  const attachment = nyxAgentAttachmentSchema.parse({
    id: "legacy-pdf",
    content_type: "application/pdf",
    origin: "user_upload",
    pages: 2,
    size: 1024,
    label: "scan.pdf",
    pdf,
  });
  expect(attachment.pdf).toEqual(pdf);
});

describe("NyxBot conversation schema", () => {
  it("reads rows from servers before agents existed as unattributed NyxBot threads", () => {
    const row = nyxAgentConversationSchema.parse(legacyConversation);
    expect(row).toMatchObject({
      role: "orchestrator",
      agent: null,
      pending_events: 0,
      channel: null,
    });
    // The retired Ask/Full field is never surfaced.
    expect(row).not.toHaveProperty("access_mode");
  });

  it("parses the owning agent and channel origin, dropping the removed team fields", () => {
    const row = nyxAgentConversationSchema.parse({
      ...legacyConversation,
      id: specialistThread,
      access_mode: "full",
      role: "subagent",
      agent: { id: "agent-1", kind: "specialist", name: "researcher", destroyed: true },
      pending_events: 2,
      channel: { platform: "telegram" },
      team_id: orchestrator,
      members: [],
    });
    expect(row.agent).toEqual({
      id: "agent-1",
      kind: "specialist",
      name: "researcher",
      destroyed: true,
    });
    expect(row.pending_events).toBe(2);
    // Older servers send only the platform; the chat details default.
    expect(row.channel).toEqual({
      platform: "telegram",
      channel_agent_id: null,
      bot_label: null,
      chat_id: null,
      chat_kind: null,
      chat_title: null,
    });
    const chat = nyxAgentConversationSchema.parse({
      ...legacyConversation,
      channel: {
        platform: "lark",
        channel_agent_id: "channel-1",
        bot_label: "Office bot",
        chat_id: "chat-1",
        chat_kind: "group",
        chat_title: "Team chat",
      },
    });
    expect(chat.channel?.chat_kind).toBe("group");
    expect(chat.channel?.bot_label).toBe("Office bot");
    expect(row).not.toHaveProperty("team_id");
    expect(row).not.toHaveProperty("members");
    expect(nyxAgentConversationSchema.parse({
      ...legacyConversation,
      agent: { id: "a", kind: "robot", name: "x", destroyed: false },
    }).agent?.kind).toBe("unknown");
  });
});

describe("NyxBot message and card schemas", () => {
  const message = {
    id: "m",
    seq: 1,
    turn_id: "t",
    text: "Hello",
    status: "completed",
    error_code: null,
    created_at: at,
  };

  it.each(["user", "assistant", "orchestrator", "event"])("accepts the %s role", (role) => {
    expect(nyxAgentMessageSchema.parse({ ...message, role }).role).toBe(role);
  });

  it("keeps future roles neutral while rejecting malformed roles", () => {
    expect(nyxAgentMessageSchema.parse({ ...message, role: "system" }).role).toBe("unknown");
    expect(() => nyxAgentMessageSchema.parse({ ...message, role: 42 })).toThrow();
  });

  it("defaults acknowledgements to the user as decider and reads orchestrator routing", () => {
    const base = {
      id: "12345678-1234-4123-8123-123456789012",
      kind: "service",
      status: "allowed",
      summary: "Use GitHub",
      service_slug: "github",
      service_name: "GitHub",
      tool_name: null,
      created_at: at,
      decided_at: at,
      expires_at: at,
    };
    expect(nyxAgentAcknowledgementSchema.parse(base)).toMatchObject({
      decider: "user",
      decided_by: null,
      reason: null,
    });
    expect(
      nyxAgentAcknowledgementSchema.parse({
        ...base,
        decider: "orchestrator",
        decided_by: "orchestrator",
        reason: "The user asked for repository triage",
      }),
    ).toMatchObject({ decider: "orchestrator", decided_by: "orchestrator" });
  });

  it("accepts automatic receipts and tolerates future deciders and bypass reasons", () => {
    const row = { id: "12345678-1234-4123-8123-123456789012", kind: "action", status: "allowed", summary: "Run the action", service_slug: null, service_name: null, tool_name: "tool", created_at: at, decided_at: at, expires_at: at,
      decided_by: "access_mode", confirmation: { risk: "change", access_mode: "autopilot", reason: "approval" } };
    expect(nyxAgentAcknowledgementSchema.parse(row)).toMatchObject({ decided_by: "access_mode", confirmation: { reason: "approval" } });
    expect(nyxAgentAcknowledgementSchema.parse({ ...row, decided_by: "future", confirmation: { ...row.confirmation, reason: "future" } })).toMatchObject({ decided_by: "future", confirmation: { reason: "access_mode" } });
    expect(nyxAgentMessageSchema.parse({ ...message, role: "user", continuation_of: row.id }).continuation_of).toBe(row.id);
  });

  it("preserves protected org reasons and supported or unsupported personal setup offers", () => {
    const card = { id: "12345678-1234-4123-8123-123456789012", kind: "action", status: "pending",
      summary: "Read the organization connection", service_slug: "github", service_name: "GitHub",
      tool_name: "nyxid.service_execution", created_at: at, decided_at: null, expires_at: at,
      confirmation: { risk: "read", access_mode: "autopilot", reason: "org_connection" } };
    for (const connect_own of [
      { supported: true, catalog_service_id: "catalog", service_slug: "github" },
      { supported: false, reason: "ssh_requires_advanced_setup" },
    ]) {
      expect(nyxAgentAcknowledgementSchema.parse({ ...card, connect_own })).toMatchObject({
        confirmation: { reason: "org_connection" }, connect_own,
      });
    }
    expect(nyxAgentAcknowledgementSchema.parse(card).connect_own).toBeUndefined();
  });

  it("parses a history with team members", () => {
    const page = nyxAgentHistorySchema.parse({
      conversation: { ...legacyConversation, members: [] },
      messages: [{ ...message, role: "event" }],
      before_seq: null,
    });
    expect(page.messages[0]?.role).toBe("event");
    expect(page.acknowledgements).toEqual([]);
  });

  it.each(["machine", "saved_login"] as const)("keeps routed %s requests in parsed history", (kind) => {
    const request = { id: "12345678-1234-4123-8123-123456789012", kind, status: "pending",
      decider: "orchestrator", summary: "Requested machine authority", service_slug: "owner-vm",
      service_name: "Owner VM", tool_name: null, created_at: at, decided_at: null, expires_at: at };
    const page = nyxAgentHistorySchema.parse({ conversation: legacyConversation, messages: [],
      before_seq: null, acknowledgements: [request] });
    expect(page.acknowledgements).toHaveLength(1);
    expect(page.acknowledgements[0]).toMatchObject({ kind, decider: "orchestrator", status: "pending" });
  });
});

describe("NyxBot team, settings and channel schemas", () => {
  const limits = {
    skip_destructive_confirmation: false,
    max_live_subagents: 8,
    max_concurrent_subagent_turns: 3,
    max_live_subagents_limit: 32,
    max_concurrent_subagent_turns_limit: 8,
    max_group_handoffs: 6,
    max_group_handoffs_per_hour: 60,
    max_group_handoffs_limit: 24,
    max_group_handoffs_per_hour_limit: 600,
  };

  const agent = {
    id: "agent-1",
    kind: "specialist",
    name: "researcher",
    description: "Finds urgent issues",
    specialty: null,
    created_by: "nyxbot",
    status: "idle",
    services: ["github"],
    account_read: true,
    pending_requests: [
      {
        request_id: "r",
        agent: "researcher",
        agent_id: "agent-1",
        conversation_id: specialistThread,
        kind: "service",
        service_slug: "slack",
        summary: "Use Slack",
        requested_by: "Post the digest",
        expires_at: at,
      },
    ],
    last_reply: { seq: 4, status: "completed", text: "Done", created_at: at },
    home_conversation_id: specialistThread,
    memory_count: 2,
    created_at: at,
    last_active_at: at,
    destroyed_at: null,
    pending_acknowledgements: 1,
    channels: [{ id: "c", platform: "telegram", bot_label: "Home bot", status: "active" }],
  };

  it("parses the agents list with its limits", () => {
    const list = assistantAgentListSchema.parse({ agents: [agent], limits });
    expect(list.agents[0]).toMatchObject({
      kind: "specialist",
      created_by: "nyxbot",
      services: ["github"],
      memory_count: 2,
    });
    expect(list.agents[0]?.pending_requests[0]?.conversation_id).toBe(specialistThread);
    expect(list.agents[0]?.channels[0]?.platform).toBe("telegram");
    expect(list.limits.max_live_subagents_limit).toBe(32);
    expect(list.destroyed_truncated).toBeUndefined(); // Older servers omit the field.
  });

  it("retains additive destroyed archive truncation metadata", () => {
    const list = assistantAgentListSchema.parse({ agents: [agent], limits, destroyed_truncated: true });
    expect(list.destroyed_truncated).toBe(true);
  });

  it("parses one agent with memory and threads", () => {
    const detail = assistantAgentDetailSchema.parse({
      agent,
      memory: [{ id: "n", text: "Weekly digests on Mondays", created_at: at, updated_at: at }],
      threads: [
        { id: specialistThread, title: "researcher", last_message_at: at, channel: null, running: true },
      ],
    });
    expect(detail.memory[0]?.text).toBe("Weekly digests on Mondays");
    expect(detail.threads[0]?.running).toBe(true);
  });

  it("validates new agents like the server", () => {
    const valid = { name: "researcher", description: "Finds issues", services: [], account_read: false };
    expect(assistantAgentCreateSchema.safeParse(valid).success).toBe(true);
    expect(assistantAgentCreateSchema.safeParse({ ...valid, name: "Researcher" }).success).toBe(false);
    expect(assistantAgentCreateSchema.safeParse({ ...valid, name: "-x" }).success).toBe(false);
    expect(assistantAgentCreateSchema.safeParse({ ...valid, name: "a".repeat(33) }).success).toBe(false);
    const nonAscii = assistantAgentProfileSchema("specialist").safeParse({
      name: "小秘书",
      description: "Helps",
      display_name: "",
      persona: "",
    });
    expect(nonAscii.success).toBe(false);
    if (!nonAscii.success) {
      expect(nonAscii.error.issues[0]?.message).toContain("Display name");
    }
    for (const reserved of ["user", "nyxbot", "nyxid", "owner", "system"]) {
      expect(assistantAgentCreateSchema.safeParse({ ...valid, name: reserved }).success).toBe(false);
      expect(
        assistantAgentProfileSchema("specialist").safeParse({
          name: reserved,
          description: "Helps",
          display_name: "",
          persona: "",
        }).success,
      ).toBe(false);
    }
    expect(
      assistantAgentProfileSchema("specialist").safeParse({
        name: "mia",
        description: "Helps",
        display_name: "小秘书",
        persona: "",
      }).success,
    ).toBe(true);
    expect(assistantAgentCreateSchema.safeParse({ ...valid, description: " " }).success).toBe(false);
    // NyxBot keeps its name and its persona notes are optional.
    const style = { display_name: "", persona: "" };
    expect(
      assistantAgentProfileSchema("nyxbot").safeParse({ name: "NyxBot", description: "", ...style })
        .success,
    ).toBe(true);
    expect(
      assistantAgentProfileSchema("specialist").safeParse({
        name: "writer",
        description: "",
        ...style,
      }).success,
    ).toBe(false);
  });

  it("reads which agent a channel bot reaches (null is NyxBot)", () => {
    const rows = nyxAgentChannelListSchema.parse({
      channel_agents: [
        {
          id: "c",
          channel_bot_id: "bot",
          platform: "telegram",
          bot_label: "Bot",
          transport: "gateway",
          status: "active",
          owner_linked: true,
          created_at: at,
        },
      ],
    }).channel_agents;
    expect(rows[0]?.agent_id).toBeNull();
  });

  it("validates settings form values against the server limits", () => {
    const schema = nyxAgentSettingsFormSchema(limits);
    const valid = {
      access_mode: "nyxmode" as const,
      confirm_destructive: true,
      max_live_subagents: 0,
      max_concurrent_subagent_turns: 1,
      max_group_handoffs: 0,
      max_group_handoffs_per_hour: 0,
      max_auto_continuations: 8,
      specialist_access_requests: "denied",
      system_skills_for_specialists: "default",
    };
    expect(schema.safeParse(valid).success).toBe(true);
    expect(schema.safeParse({ ...valid, max_auto_continuations: 0 }).success).toBe(true);
    expect(schema.safeParse({ ...valid, max_auto_continuations: 32 }).success).toBe(true);
    expect(schema.safeParse({ ...valid, max_auto_continuations: 33 }).success).toBe(false);
    expect(schema.safeParse({ ...valid, max_group_handoffs: 24 }).success).toBe(true);
    expect(schema.safeParse({ ...valid, max_group_handoffs: 25 }).success).toBe(false);
    expect(schema.safeParse({ ...valid, max_group_handoffs_per_hour: 601 }).success).toBe(false);
    expect(schema.safeParse({ ...valid, max_live_subagents: 33 }).success).toBe(false);
    expect(schema.safeParse({ ...valid, max_concurrent_subagent_turns: 0 }).success).toBe(false);
    expect(schema.safeParse({ ...valid, max_concurrent_subagent_turns: 9 }).success).toBe(false);
    expect(schema.safeParse({ ...valid, max_live_subagents: 2.5 }).success).toBe(false);
    expect(schema.safeParse({ ...valid, max_live_subagents: Number.NaN }).success).toBe(false);
  });

  it("accepts each persisted access mode", () => {
    const schema = nyxAgentSettingsFormSchema(limits);
    const base = { system_skills_for_specialists: "default" as const, specialist_access_requests: "denied" as const, max_live_subagents: 0, max_concurrent_subagent_turns: 1, max_group_handoffs: 0, max_group_handoffs_per_hour: 0, max_auto_continuations: 8 };
    for (const access_mode of ["autopilot", "nyxmode", "ask_every_time"] as const) {
      expect(schema.parse({ ...base, access_mode }).access_mode).toBe(access_mode);
    }
  });

  it("parses action card confirmations and the model list", () => {
    const card = {
      id: "12345678-1234-4123-8123-123456789012", kind: "action", status: "pending",
      summary: "Delete agent key", service_slug: null, service_name: null, tool_name: "nyxid__delete_agent_key",
      created_at: at, decided_at: null, expires_at: at,
    };
    expect(nyxAgentAcknowledgementSchema.parse(card).confirmation).toBeUndefined();
    expect(
      nyxAgentAcknowledgementSchema.parse({
        ...card,
        confirmation: { risk: "destructive", access_mode: "ask_every_time", reason: "access_mode" },
      }).confirmation,
    ).toEqual({ risk: "destructive", access_mode: "ask_every_time", reason: "access_mode" });
    expect(() =>
      nyxAgentAcknowledgementSchema.parse({ ...card, confirmation: { risk: "unknown", reason: "access_mode" } }),
    ).toThrow();
    expect(nyxAgentModelSchema.parse({ id: "nyxagent/chat", label: "chat", available: false }).available).toBe(false);
  });

  it("treats missing and future channel follow readiness as unavailable", () => {
    const channel = {
      id: "c", channel_bot_id: "bot", platform: "slack", bot_label: "Bot",
      transport: "direct", status: "active", owner_linked: true, created_at: at,
    };
    // Older responses remain accepted; readiness always requires an explicit ready.
    expect(nyxAgentChannelAgentSchema.parse(channel).follow_readiness).not.toBe("ready");
    expect(nyxAgentChannelAgentSchema.parse({ ...channel, follow_readiness: "future" })
      .follow_readiness).toBe("unavailable");
    expect(nyxAgentChannelAgentSchema.parse({ ...channel, follow_readiness: "unavailable" })
      .follow_readiness).toBe("unavailable");
    expect(nyxAgentChannelAgentSchema.parse({ ...channel, follow_readiness: "ready" })
      .follow_readiness).toBe("ready");
  });

  it("defaults private chat posting off for older channel responses", () => {
    const channel = {
      id: "c", channel_bot_id: "bot", platform: "telegram", bot_label: "Bot",
      transport: "gateway", status: "active", owner_linked: true, created_at: at,
    };
    expect(nyxAgentChannelAgentSchema.parse(channel).private_chat_posts).toBe(false);
    for (const enabled of [false, true]) {
      expect(nyxAgentChannelAgentSchema.parse({ ...channel, private_chat_posts: enabled })
        .private_chat_posts).toBe(enabled);
    }
    expect(nyxAgentChannelAgentSchema.safeParse({ ...channel, private_chat_posts: "true" })
      .success).toBe(false);
  });

  it("keeps only https owner links", () => {
    const channel_agent = {
      id: "c",
      channel_bot_id: "bot",
      platform: "telegram",
      bot_label: "Bot",
      bot_username: "bot",
      transport: "gateway",
      status: "active",
      last_error: null,
      owner_linked: false,
      created_at: at,
    };
    const link = { code: "nyxlink_abc", expires_at: at, instructions: "Press Start" };
    expect(
      nyxAgentChannelConnectSchema.parse({
        channel_agent,
        link: { ...link, url: "https://t.me/bot?start=nyxlink_abc" },
      }).link.url,
    ).toBe("https://t.me/bot?start=nyxlink_abc");
    expect(
      nyxAgentChannelConnectSchema.parse({
        channel_agent,
        link: { ...link, url: "javascript:alert(1)" },
      }).link.url,
    ).toBeNull();
    expect(
      nyxAgentChannelConnectSchema.parse({ channel_agent, link: { ...link, url: null } }).link.url,
    ).toBeNull();
  });
});

describe("group schemas", () => {
  const group = {
    id: "nyxg-1",
    name: "Launch crew",
    members: [
      { id: "a1", name: "NyxBot", kind: "nyxbot", destroyed: false, working: false },
      { id: "a2", name: "researcher", kind: "specialist", destroyed: false, working: true },
    ],
    lead_agent_id: "a1",
    working_agent_ids: ["a2"],
    message_count: 2,
    last_message_at: at,
    created_at: at,
  };

  it("parses a transcript page with user, agent and notice messages", () => {
    const page = assistantGroupMessagesSchema.parse({
      group,
      messages: [
        { id: "m1", seq: 1, role: "notice", agent: null, text: "Started", created_at: at },
        { id: "m2", seq: 2, role: "user", text: "@researcher go", created_at: at },
        {
          id: "m3",
          seq: 3,
          role: "agent",
          agent: { id: "a2", name: "researcher", kind: "specialist" },
          text: "On it",
          created_at: at,
        },
      ],
      before_seq: null,
    });
    expect(page.group.members[1]).toMatchObject({ name: "researcher", working: true });
    expect(page.messages.map((message) => message.role)).toEqual(["notice", "user", "agent"]);
    expect(page.messages[1]?.agent).toBeNull();
    expect(() =>
      assistantGroupMessagesSchema.parse({
        group,
        messages: [{ id: "m", seq: 1, role: "assistant", text: "", created_at: at }],
        before_seq: null,
      }),
    ).toThrow();
  });

  it("retains server member names and unavailable reasons without a viewer agent inventory", () => {
    const agent = { ...group.members[1], display_name: "Office Agent", unavailable: true, unavailable_reason: "not_shared_with_you", owner_name: "Share Ops" };
    const page = assistantGroupMessagesSchema.parse({ group: { ...group, members: [agent] }, messages: [{ id: "m", seq: 1, role: "notice", agent, text: "Ask the owner", created_at: at }] });
    expect(page.group.members[0]).toMatchObject(agent);
    expect(page.messages[0]?.agent?.display_name).toBe("Office Agent");
    expect(assistantGroupPostedSchema.parse({ message: { id: "p", seq: 2, role: "user", text: "People only", created_at: at, recipient_agent_ids: [] }, addressed_agent_ids: [], request_id: null }).addressed_agent_ids).toEqual([]);
  });

  it("parses the accepted post response", () => {
    expect(
      assistantGroupPostedSchema.parse({
        message: { id: "m", seq: 4, role: "user", agent: null, text: "hi", created_at: at },
        addressed_agent_ids: ["a1"],
      }).addressed_agent_ids,
    ).toEqual(["a1"]);
  });

  it("validates the create/settings form: a name and 1 to 8 agents", () => {
    expect(
      assistantGroupFormSchema.safeParse({ name: "  Crew  ", member_agent_ids: ["a"] }).data,
    ).toEqual({ name: "Crew", member_agent_ids: ["a"] });
    expect(assistantGroupFormSchema.safeParse({ name: " ", member_agent_ids: ["a"] }).success).toBe(false);
    expect(
      assistantGroupFormSchema.safeParse({ name: "x".repeat(61), member_agent_ids: ["a"] }).success,
    ).toBe(false);
    expect(assistantGroupFormSchema.safeParse({ name: "Crew", member_agent_ids: [] }).success).toBe(false);
    expect(
      assistantGroupFormSchema.safeParse({
        name: "Crew",
        member_agent_ids: Array.from({ length: 9 }, (_, index) => String(index)),
      }).success,
    ).toBe(false);
  });
});

describe("agent display name and persona", () => {
  const base = {
    id: "a1",
    kind: "specialist",
    name: "writer",
    status: "idle",
    created_at: at,
    last_active_at: at,
  };

  it("parses them, and treats older payloads as having none", () => {
    const list = assistantAgentListSchema.parse({
      agents: [base, { ...base, id: "a2", display_name: "Luna", persona: "Warm." }],
      limits: {
        skip_destructive_confirmation: false,
        max_live_subagents: 8,
        max_concurrent_subagent_turns: 3,
        max_live_subagents_limit: 32,
        max_concurrent_subagent_turns_limit: 8,
      },
    });
    expect(list.agents.map((agent) => [agent.display_name, agent.persona])).toEqual([
      [null, null],
      ["Luna", "Warm."],
    ]);
  });

  it("bounds them on create and edit; empty means none", () => {
    const create = {
      name: "writer",
      description: "Drafts",
      services: [],
      account_read: false,
      display_name: "",
      persona: "",
    };
    expect(assistantAgentCreateSchema.safeParse(create).success).toBe(true);
    expect(assistantAgentCreateSchema.safeParse({ ...create, voice_instructions: "Read live device state." }).success).toBe(true);
    expect(assistantAgentCreateSchema.safeParse({ ...create, voice_instructions: "x".repeat(2001) }).success).toBe(false);
    expect(
      assistantAgentCreateSchema.safeParse({ ...create, display_name: "x".repeat(41) }).success,
    ).toBe(false);
    expect(
      assistantAgentCreateSchema.safeParse({ ...create, persona: "x".repeat(2001) }).success,
    ).toBe(false);
    const nyxbot = assistantAgentProfileSchema("nyxbot");
    expect(
      nyxbot.safeParse({ name: "NyxBot", display_name: " Nyx ", description: "", persona: "" }).data,
    ).toEqual({ name: "NyxBot", display_name: "Nyx", description: "", persona: "" });
  });
});

it("parses tool-image continuation events with the legacy required counter", () => {
  const event = {
    cursor: 1,
    event: "turn.continuing",
    turn_id: "turn",
    continuation: 1,
    reason: "tool_images",
    image_round: 1,
  };
  expect(nyxAgentEventSchema.parse(event)).toMatchObject({ event: "turn.continuing", continuation: 1 });
});

it("retains optional personal Telegram thread and turn provenance, including null for web turns", () => {
  const thread = { platform: "telegram", manager_id: "profile-id", binding_id: "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa", binding_generation: 2 };
  const origin = { binding_id: thread.binding_id, binding_generation: 2, manager_authority_epoch: 3, personal_control_revision: 4 };
  const conversation = nyxAgentConversationSchema.parse({ ...legacyConversation, platform_thread: thread, active_turn: { turn_id: "turn", started_at: at, platform_origin: origin } });
  expect(conversation.platform_thread).toEqual(thread);
  expect(conversation.active_turn?.platform_origin).toEqual(origin);
  const message = { id: "message", seq: 1, turn_id: "turn", role: "user", text: "Telegram work", status: "completed", error_code: null, created_at: at };
  expect(nyxAgentMessageSchema.parse({ ...message, platform_origin: origin }).platform_origin).toEqual(origin);
  expect(nyxAgentMessageSchema.parse({ ...message, platform_origin: null }).platform_origin).toBeNull();
  expect(nyxAgentConversationSchema.parse(legacyConversation).platform_thread).toBeUndefined();
});

it("omits the built-in specialist mode when the rollout field is absent", () => {
  const settings = {
    skip_destructive_confirmation: false,
    max_live_subagents: 0,
    max_concurrent_subagent_turns: 1,
    max_live_subagents_limit: 32,
    max_concurrent_subagent_turns_limit: 8,
  };
  expect(nyxAgentSettingsSchema.parse(settings).system_skills_for_specialists).toBeUndefined();
  expect(nyxAgentSettingsSchema.parse({ ...settings, system_skills_for_specialists: "override" }).system_skills_for_specialists).toBe("override");
});

it("retains notification preferences beside the built-in specialist mode", () => {
  const settings = nyxAgentSettingsSchema.parse({
    skip_destructive_confirmation: false,
    max_live_subagents: 8,
    max_concurrent_subagent_turns: 3,
    max_live_subagents_limit: 32,
    max_concurrent_subagent_turns_limit: 8,
    notifications: { push: { automation_result: true } },
    system_skills_for_specialists: "override",
  });
  expect(settings.system_skills_for_specialists).toBe("override");
  expect(settings.notifications?.push).toMatchObject({
    automation_result: true,
    chat_update: false,
    agent_update: false,
  });
});

it("parses optional automation_update review payloads on acknowledgements while keeping legacy cards valid", () => {
  const base = {
    id: "12345678-1234-4123-8123-123456789012",
    kind: "action",
    status: "pending",
    summary: "Change a scheduled automation: id trig-1",
    decider: "user",
    decided_by: null,
    reason: null,
    service_slug: null,
    service_name: null,
    tool_name: "nyxid__update_schedule",
    created_at: at,
    decided_at: null,
    expires_at: "2099-09-28T00:10:00Z",
  };
  expect(nyxAgentAcknowledgementSchema.parse(base).automation_update).toBeUndefined();
  const parsed = nyxAgentAcknowledgementSchema.parse({
    ...base,
    automation_update: {
      trigger_id: "trig-1",
      source: "schedule",
      changed_fields: ["instruction", "deliver_to"],
      unchanged_fields: ["label", "paused", "schedule", "agent", "thread_policy", "overlap"],
      current: {
        label: "Morning Brief",
        status: "active",
        schedule: {
          kind: "cron",
          description: "At 09:00 every day, Asia/Singapore",
          expression: "0 9 * * *",
          timezone: "Asia/Singapore",
        },
        overlap: "skip",
        agent_id: "agent-nyxbot",
        agent_name: "NyxBot",
        thread_policy: "home",
        instruction: "Old prompt",
        deliver_to: { type: "thread" },
        confirmation_policy: "changes",
      },
      proposed: {
        label: "Morning Brief",
        status: "active",
        schedule: {
          kind: "cron",
          description: "At 09:00 every day, Asia/Singapore",
          expression: "0 9 * * *",
          timezone: "Asia/Singapore",
        },
        overlap: "skip",
        agent_id: "agent-nyxbot",
        agent_name: "NyxBot",
        thread_policy: "home",
        instruction: "New prompt",
        deliver_to: { type: "chat", chat_id: "chat-1", platform: "telegram", label: "Ops" },
        confirmation_policy: "changes",
      },
    },
  });
  expect(parsed.automation_update?.stale).toBe(false);
  expect(parsed.automation_update?.changed_fields).toEqual(["instruction", "deliver_to"]);
  expect(parsed.automation_update?.proposed.deliver_to).toEqual({
    type: "chat",
    chat_id: "chat-1",
    platform: "telegram",
    label: "Ops",
  });
});
