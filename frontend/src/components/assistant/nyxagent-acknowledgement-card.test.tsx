import { useAuthStore } from "@/stores/auth-store";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { NyxAgentAcknowledgementCard } from "./nyxagent-acknowledgement-card";
import { appI18n } from "@/i18n";
import { nyxAgentAcknowledgementSchema, type NyxAgentAcknowledgement } from "@/schemas/assistant-nyxagent";
import * as assistantClient from "@/lib/assistant/assistant-http";
import { CardLanguageContext } from "./card-language";
import { DecisionStack } from "./decision-stack";

const createConnect = vi.hoisted(() => vi.fn(async () => "/connect/personal"));
vi.mock("@/hooks/use-connect-links", () => ({
  useCreateAssistantConnectLink: () => ({ mutateAsync: createConnect, isPending: false }),
}));
vi.mock("./assistant-link-modals", () => ({
  AssistantLinkModal: ({ href }: { readonly href: string | null }) => href
    ? <div role="dialog" aria-label="Hosted connection" data-href={href} /> : null,
}));

const acknowledgement: NyxAgentAcknowledgement = {
  id: "12345678-1234-4123-8123-123456789012",
  kind: "service",
  status: "pending",
  summary: "Delete agent key ci-bot",
  decider: "user",
  decided_by: null,
  reason: null,
  service_slug: "github",
  service_name: "GitHub",
  tool_name: null,
  created_at: "2026-09-17T00:00:00Z",
  decided_at: null,
  expires_at: "2099-09-17T00:15:00Z",
};
afterEach(async () => {
  cleanup();
  await appI18n.changeLanguage("en");
});

it("hides a stale owner ask in Full access while keeping specialist requests routed to NyxBot", () => {
  const decide = vi.fn();
  const view = render(<NyxAgentAcknowledgementCard acknowledgement={acknowledgement} accessMode="autopilot" deciding={false} onDecision={decide} />);
  expect(screen.getByRole("status")).toHaveTextContent("No longer needed · Full access · Delete agent key ci-bot");
  expect(screen.queryByRole("button")).not.toBeInTheDocument();
  expect(decide).not.toHaveBeenCalled();
  view.rerender(<NyxAgentAcknowledgementCard acknowledgement={{ ...acknowledgement, decider: "orchestrator" }} accessMode="autopilot" deciding={false} onDecision={decide} />);
  expect(screen.getByText("Requested from NyxBot")).toBeVisible();
  expect(screen.getByRole("button", { name: "Allow" })).toBeVisible();
});

it.each([
  ["en", "Skills for Mira · Revision 2", "Preload", "Requested skill for Mira"],
  ["zh-CN", "Mira 的技能 · 修订版 2", "预加载", "为 Mira 申请的技能"],
  ["zh-TW", "Mira 的技能 · 修訂版 2", "預先載入", "為 Mira 申請的技能"],
])("shows the registry name and pin above its ID on %s skill cards", async (language, heading, preload, proposal) => {
  await act(async () => { await appI18n.changeLanguage(language); });
  const id = "b25e589b-3fa1-4739-b7ff-af38cfce2a85";
  const card = (kind: "skills" | "action", summary: string) =>
    <NyxAgentAcknowledgementCard acknowledgement={{ ...acknowledgement, kind, summary,
      tool_name: kind === "action" ? "nyxid__set_agent_skills" : null }}
      deciding={false} onDecision={vi.fn()} />;
  const view = render(card("action", 'Skills for Mira at revision 2:\nresearch @ 1.2\n  ' + id + '\n  Preload ["SKILL.md"]\nmissing-id @ 2.0'));
  for (const text of [heading, "research @ 1.2", id, preload + ' ["SKILL.md"]', "missing-id @ 2.0"]) {
    expect(screen.getByText(text)).toBeVisible();
  }
  view.rerender(card("skills", "Skill for Mira:\nresearch\n  " + id));
  for (const text of [proposal, "research", id]) expect(screen.getByText(text)).toBeVisible();
  view.rerender(card("skills", "Legacy summary"));
  expect(screen.getByText(/Legacy summary/)).toBeVisible();
});

it.each([false, true])("shows the recipient, workspace and literal message before approval (long=%s)", (long) => {
  const text = "Keep  both spaces.\n<em>Use plain text</em>" + (long ? "\nMore detail.".repeat(40) : "");
  const card = nyxAgentAcknowledgementSchema.parse({
    ...acknowledgement,
    kind: "action",
    tool_name: "nyxid__guild_send_message",
    summary: "Send a message to Ada · T-1 in Research.",
    confirmation: { risk: "change", reason: "access_mode", access_mode: "ask_every_time", workspace_message: { text } },
  });
  render(<DecisionStack items={[{ id: card.id, content:
    <NyxAgentAcknowledgementCard acknowledgement={card} deciding={false} onDecision={vi.fn()} />,
  }]} onEmptyFocus={vi.fn()} />);
  if (long) {
    expect(screen.queryByRole("button", { name: "Allow" })).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Review full request" }));
  }
  expect(screen.getByRole("heading", { name: /Ada · T-1 in Research/ })).toBeVisible();
  const preview = screen.getByRole("blockquote");
  expect(preview.textContent).toBe(text);
  expect(preview).toHaveClass("whitespace-pre-wrap");
  expect(screen.getByRole("button", { name: "Allow" })).toBeVisible();
});

it("keeps a pending machine workspace selection card decidable in Full access", async () => {
  const decide = vi.fn().mockResolvedValue(undefined);
  const card: NyxAgentAcknowledgement = {
    ...acknowledgement,
    kind: "action",
    tool_name: "nyxid__machine_capabilities",
    summary: "Separate workspace and browser for NyxBot on docker-box.",
    machine_context: { agent_id: "agent-1", node_id: "node-1", mode: "separated", expected_revision: 1 },
  };
  const view = render(<NyxAgentAcknowledgementCard acknowledgement={card} accessMode="autopilot" deciding={false} onDecision={decide} />);
  expect(screen.queryByText(/No longer needed/)).not.toBeInTheDocument();
  expect(screen.getByRole("button", { name: "Allow" })).toBeVisible();
  expect(screen.getByRole("button", { name: "Deny" })).toBeVisible();
  fireEvent.click(screen.getByRole("button", { name: "Allow" }));
  await waitFor(() => expect(decide).toHaveBeenCalledExactlyOnceWith("allow"));
  view.rerender(<NyxAgentAcknowledgementCard acknowledgement={{ ...card, status: "used", decided_by: "user" }} accessMode="autopilot" deciding={false} onDecision={decide} />);
  expect(screen.getByRole("status")).toHaveTextContent("Used · Separate workspace and browser for NyxBot on docker-box.");
  expect(screen.queryByRole("button", { name: "Allow" })).not.toBeInTheDocument();
});

it("shows the selected company, caption and private image before a Full access publish decision", async () => {
  const decide = vi.fn().mockResolvedValue(undefined);
  const preview = {
    draft_id: "2ff3ae5a-21ed-4af5-823c-9198b8af0dcf",
    company: "urn:li:organization:42",
    caption: "Company update\nSecond paragraph",
    attachment_id: "201fa540-2e25-45b0-a5ca-dab9073575ff",
    conversation_id: "thread",
    content_type: "image/png" as const,
    label: "announcement.png",
  };
  const fetchImage = vi.spyOn(assistantClient, "assistantHttp")
    .mockResolvedValue(new Response(new Blob(["PNG"], { type: preview.content_type })));
  vi.stubGlobal("URL", class extends URL {
    static createObjectURL() { return "blob:publication-review"; }
    static revokeObjectURL() {}
  });
  try {
    render(<NyxAgentAcknowledgementCard acknowledgement={{
      ...acknowledgement,
      kind: "action",
      summary: "Publish company image",
      confirmation: { risk: "change", reason: "policy", image_publication: preview },
    }} accessMode="autopilot" deciding={false} onDecision={decide} />);

    expect(screen.getByText(preview.company)).toBeVisible();
    expect(screen.getByText("Company update Second paragraph").textContent).toBe(preview.caption);
    expect(await screen.findByRole("img", { name: "Image from announcement.png" }))
      .toHaveAttribute("src", "blob:publication-review");
    expect(fetchImage).toHaveBeenCalledWith(
      `/assistant/nyxagent/conversations/thread/attachments/${preview.attachment_id}`,
    );
    expect(decide).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole("button", { name: "Allow" }));
    await waitFor(() => expect(decide).toHaveBeenCalledExactlyOnceWith("allow"));
  } finally {
    cleanup();
    fetchImage.mockRestore();
    vi.unstubAllGlobals();
  }
});

it.each([true, false])("mounts the Full access archive owner review before Allow (typed=%s)", async (typed) => {
  const decide = vi.fn().mockResolvedValue(undefined);
  const archive: NyxAgentAcknowledgement = { ...acknowledgement, kind: "action",
    tool_name: "nyx__archive_zoho_attachment",
    summary: "Archive synthetic-metadata.txt (17 bytes) from Zoho connection source, account 100, folder 200, message 300, attachment 400 into Lark Drive folder exact-parent on connection destination. Review these exact synthetic selectors.",
    confirmation: { risk: "sensitive", reason: "policy", ...(typed ? { mandatory: "zoho_lark_archive" as const } : {}) },
  };
  const stack = (row: NyxAgentAcknowledgement) => <DecisionStack items={[{ id: row.id,
    content: <NyxAgentAcknowledgementCard acknowledgement={row} accessMode="autopilot" deciding={false} onDecision={decide} />,
  }]} onEmptyFocus={vi.fn()} />;
  const view = render(stack(archive));
  expect(screen.queryByRole("button", { name: "Allow" })).not.toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Review full request" }));
  expect(screen.getByRole("dialog")).toHaveTextContent(archive.summary);
  for (const [language, reason] of [
    ["zh-CN", "归档此附件需要你的确认，在“完全访问”模式下也是如此。"],
    ["zh-TW", "封存此附件需要你的確認，在「完整存取」模式下也是如此。"],
    ["en", "Archiving this attachment requires your confirmation, including in Full access."],
  ]) {
    await act(async () => { await appI18n.changeLanguage(language); });
    expect(screen.getByRole("dialog")).toHaveTextContent(reason!);
    expect(screen.getByRole("dialog")).not.toHaveTextContent("This machine's or saved login's confirmation setting asks.");
  }
  expect(decide).not.toHaveBeenCalled();
  fireEvent.click(screen.getByRole("button", { name: "Allow" }));
  await waitFor(() => expect(decide).toHaveBeenCalledExactlyOnceWith("allow"));
  view.rerender(stack({ ...archive, status: "used", decided_by: "user" }));
  expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  expect(screen.queryByRole("button", { name: "Allow" })).not.toBeInTheDocument();
  expect(screen.getAllByRole("status").some((row) => /used/i.test(row.textContent ?? ""))).toBe(true);
});

it("expires an open mandatory Full access archive review without allowing it", () => {
  vi.useFakeTimers();
  try {
    const decide = vi.fn();
    render(<DecisionStack items={[{ id: acknowledgement.id, content:
      <NyxAgentAcknowledgementCard acknowledgement={{ ...acknowledgement, kind: "action",
        tool_name: "nyx__archive_zoho_attachment", summary: "Archive synthetic metadata. ".repeat(12),
        confirmation: { mandatory: "zoho_lark_archive", risk: "sensitive", reason: "policy" },
        expires_at: new Date(Date.now() + 1000).toISOString(),
      }} accessMode="autopilot" deciding={false} onDecision={decide} />,
    }]} onEmptyFocus={vi.fn()} />);
    fireEvent.click(screen.getByRole("button", { name: "Review full request" }));
    expect(screen.getByRole("button", { name: "Allow" })).toBeEnabled();
    act(() => { vi.advanceTimersByTime(1001); });
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Allow" })).not.toBeInTheDocument();
    expect(screen.getAllByRole("status").some((row) => row.textContent?.includes("Expired"))).toBe(true);
    expect(decide).not.toHaveBeenCalled();
  } finally { vi.useRealTimers(); }
});

it.each([
  ["service", "Allow this chat to use GitHub?"],
  ["account", "Allow this chat to manage your NyxID account"],
  ["action", "Confirm: Delete agent key ci-bot"],
] as const)("shows %s copy and waits for an explicit human decision", async (kind, text) => {
  const decide = vi.fn().mockResolvedValue(undefined);
  render(
    <NyxAgentAcknowledgementCard
      acknowledgement={{ ...acknowledgement, kind }}
      deciding={false}
      onDecision={decide}
    />,
  );
  expect(screen.getByText(text, { exact: false })).toBeVisible();
  expect(decide).not.toHaveBeenCalled();
  fireEvent.click(screen.getByRole("button", { name: "Allow" }));
  await waitFor(() => expect(decide).toHaveBeenCalledWith("allow"));
});

it("supports Deny, blocks while saving, and shows errors without deciding automatically", async () => {
  const decide = vi.fn().mockRejectedValue(new Error("Try again later"));
  const view = render(
    <NyxAgentAcknowledgementCard acknowledgement={acknowledgement} deciding onDecision={decide} />,
  );
  expect(screen.getByRole("button", { name: "Deny" })).toBeDisabled();
  view.rerender(
    <NyxAgentAcknowledgementCard
      acknowledgement={acknowledgement}
      deciding={false}
      onDecision={decide}
    />,
  );
  fireEvent.click(screen.getByRole("button", { name: "Deny" }));
  expect(await screen.findByRole("alert")).toHaveTextContent("Try again later");
  expect(decide).toHaveBeenCalledExactlyOnceWith("deny");
});

it.each(["allowed", "denied", "expired", "used"] as const)(
  "renders %s as a compact status without controls",
  (status) => {
    render(
      <NyxAgentAcknowledgementCard
        acknowledgement={{ ...acknowledgement, status }}
        deciding={false}
        onDecision={vi.fn()}
      />,
    );
    expect(screen.getByRole("status")).toHaveTextContent(new RegExp(status, "i"));
    expect(screen.queryByRole("button")).not.toBeInTheDocument();
  },
);

it.each([
  ["service", "Allow this agent to use GitHub?"],
  ["account", "Allow this agent to read your NyxID account?"],
] as const)("labels a specialist's %s request as routed to NyxBot", async (kind, text) => {
  const decide = vi.fn().mockResolvedValue(undefined);
  render(
    <NyxAgentAcknowledgementCard
      acknowledgement={{ ...acknowledgement, kind, decider: "orchestrator" }}
      deciding={false}
      onDecision={decide}
    />,
  );
  const card = screen.getByRole("region", { name: text });
  expect(card).toHaveTextContent("Requested from NyxBot");
  // The user can still decide it from the specialist's thread.
  fireEvent.click(screen.getByRole("button", { name: "Allow" }));
  await waitFor(() => expect(decide).toHaveBeenCalledWith("allow"));
});

it.each([
  ["orchestrator", "allowed", "Scope matches the user's request", "NyxBot allowed"],
  ["orchestrator", "denied", null, "NyxBot denied"],
  ["user", "denied", null, "You denied"],
  ["user", "allowed", null, "You allowed"],
] as const)(
  "shows who decided a routed request (%s, %s)",
  (decidedBy, status, reason, text) => {
    render(
      <NyxAgentAcknowledgementCard
        acknowledgement={{
          ...acknowledgement,
          decider: "orchestrator",
          decided_by: decidedBy,
          status,
          reason,
        }}
        deciding={false}
        onDecision={vi.fn()}
      />,
    );
    expect(screen.getByRole("status")).toHaveTextContent(
      `${text} · ${acknowledgement.summary}`,
    );
  },
);

it.each([
  [{ risk: "destructive", access_mode: "nyxmode", reason: "access_mode" }, "Destructive", "Your access mode is Auto."],
  [{ risk: "change", access_mode: "ask_every_time", reason: "access_mode" }, "Change", "Your access mode is Ask every time."],
  [{ risk: "sensitive", access_mode: null, reason: "webhook" }, "Sensitive", "This automation's confirmation policy asks."],
  [{ risk: "change", reason: "policy" }, "Change", "This machine's or saved login's confirmation setting asks."],
] as const)("explains an action card's risk and why it asks (%o)", (confirmation, risk, why) => {
  render(
    <NyxAgentAcknowledgementCard
      acknowledgement={{ ...acknowledgement, kind: "action", confirmation }}
      deciding={false}
      onDecision={vi.fn()}
    />,
  );
  expect(screen.getByText(risk)).toBeVisible();
  expect(screen.getByText(why, { exact: false })).toBeVisible();
  expect(screen.getByText("Confirm: Delete agent key ci-bot")).toBeVisible();
});

it("shows no risk line on cards from older servers", () => {
  render(
    <NyxAgentAcknowledgementCard
      acknowledgement={{ ...acknowledgement, kind: "action" }}
      deciding={false}
      onDecision={vi.fn()}
    />,
  );
  expect(screen.queryByText(/access mode is/)).not.toBeInTheDocument();
});

it("never promises NyxBot's follow-up on a skills card NyxBot is not deciding", () => {
  render(<NyxAgentAcknowledgementCard acknowledgement={{ ...acknowledgement, kind: "skills", decider: "user" }} deciding={false} onDecision={vi.fn()} />);
  const card = screen.getByRole("region");
  expect(card).toHaveTextContent("Allowing records your decision only; it attaches nothing by itself. Add the skill in the agent's Skills editor.");
  expect(card).not.toHaveTextContent("asks NyxBot");
  expect(card).not.toHaveTextContent("Requested from NyxBot");
});

it.each(["skills", "operations"] as const)("explains that routed %s widening follows the permission mode", (kind) => {
  render(<NyxAgentAcknowledgementCard acknowledgement={{ ...acknowledgement, kind, decider: "orchestrator" }} deciding={false} onDecision={vi.fn()} />);
  expect(screen.getByRole("region")).toHaveTextContent("follows NyxBot's permission mode");
  expect(screen.getByRole("region")).not.toHaveTextContent("Widening requires your confirmation");
  expect(screen.getByRole("region")).not.toHaveTextContent("You will get a separate card");
});

it("keeps org controls in Full and offers hosted setup without a model-authored link", async () => {
  render(<NyxAgentAcknowledgementCard acknowledgement={{ ...acknowledgement, kind: "action",
    confirmation: { risk: "read", access_mode: "autopilot", reason: "org_connection" },
    connect_own: { supported: true, catalog_service_id: "catalog", service_slug: "github" },
  }} accessMode="autopilot" deciding={false} onDecision={vi.fn()} />);
  expect(screen.getByRole("button", { name: "Allow" })).toBeVisible();
  expect(screen.getByRole("button", { name: "Deny" })).toBeVisible();
  fireEvent.click(screen.getByRole("button", { name: "Connect your own" }));
  expect(await screen.findByRole("dialog", { name: "Hosted connection" })).toHaveAttribute("data-href", "/connect/personal");
  expect(createConnect).toHaveBeenCalledWith({ serviceSlug: "github", personal: true });
});


it("2072 expires visibly while open and asks afresh without deciding the old request", () => {
  vi.useFakeTimers();
  try {
    const decide = vi.fn();
    const request = vi.fn();
    const review = "/assistant?c=source&card=" + acknowledgement.id;
    render(<NyxAgentAcknowledgementCard acknowledgement={{ ...acknowledgement, expires_at: new Date(Date.now() + 1000).toISOString(), review_path: review }} deciding={false} onDecision={decide} onRequestAgain={request} />);
    expect(screen.getByRole("button", { name: "Allow" })).toBeEnabled();
    act(() => { vi.advanceTimersByTime(1001); });
    expect(screen.getByRole("status")).toHaveTextContent("Expired");
    expect(screen.queryByRole("button", { name: "Allow" })).toBeNull();
    expect(screen.getByRole("link", { name: "Open request" })).toHaveAttribute("href", review);
    fireEvent.click(screen.getByRole("button", { name: "Ask for a new confirmation" }));
    expect(request).toHaveBeenCalledTimes(1);
    expect(decide).not.toHaveBeenCalled();
  } finally { vi.useRealTimers(); }
});

it.each([
  ["service", "user", "Allow this chat to use GitHub?", "允许此聊天使用 GitHub？", "允許此聊天使用 GitHub？"],
  ["service", "orchestrator", "Allow this agent to use GitHub?", "允许此智能体使用 GitHub？", "允許此代理程式使用 GitHub？"],
  ["account", "user", "Allow this chat to manage your NyxID account (keys, channel bots, services, nodes, approval settings)?", "允许此聊天管理你的 NyxID 账号（密钥、频道机器人、服务、节点和审批设置）？", "允許此聊天管理你的 NyxID 帳號（金鑰、頻道機器人、服務、節點和核准設定）？"],
  ["account", "orchestrator", "Allow this agent to read your NyxID account?", "允许此智能体读取你的 NyxID 账号？", "允許此代理程式讀取你的 NyxID 帳號？"],
] as const)("updates a mounted %s title for %s", async (kind, decider, english, simplified, traditional) => {
  render(<NyxAgentAcknowledgementCard acknowledgement={{ ...acknowledgement, kind, decider }} deciding={false} onDecision={vi.fn()} />);
  const card = screen.getByRole("region", { name: english });
  for (const [language, title] of [["zh-CN", simplified], ["zh-TW", traditional], ["en", english]]) {
    await act(async () => { await appI18n.changeLanguage(language); });
    expect(card).toHaveAccessibleName(title);
    expect(card).toHaveTextContent(title!);
  }
  await act(async () => { await appI18n.changeLanguage("zh-CN"); });
  if (decider === "orchestrator") {
    expect(card).toHaveTextContent("NyxBot 会对照你的要求来决定此专属智能体的请求。");
    expect(card).toHaveTextContent("你也可在此决定，智能体会自动继续。");
  }
});

it.each(["user", "orchestrator"] as const)("translates the missing service fallback for %s", async (decider) => {
  render(<NyxAgentAcknowledgementCard acknowledgement={{ ...acknowledgement, decider, service_name: null, service_slug: null }} deciding={false} onDecision={vi.fn()} />);
  expect(screen.getByRole("region")).toHaveAccessibleName(/this service/);
  await act(async () => { await appI18n.changeLanguage("zh-CN"); });
  expect(screen.getByRole("region")).toHaveAccessibleName(/使用 此服务？/);
});

const baseAutomationState = {
  label: "Morning Brief",
  status: "active" as const,
  schedule: {
    kind: "cron",
    description: "At 09:00 every day, Asia/Singapore",
    expression: "0 9 * * *",
    timezone: "Asia/Singapore",
  },
  overlap: "skip" as const,
  agent_id: "agent-nyxbot",
  agent_name: "NyxBot",
  thread_policy: "home" as const,
  instruction: "Summarize open pull requests.",
  deliver_to: { type: "thread" as const },
  confirmation_policy: "changes" as const,
};

function automationUpdateCard(
  overrides: Partial<NyxAgentAcknowledgement> = {},
  reviewOverrides: Partial<NonNullable<NyxAgentAcknowledgement["automation_update"]>> = {},
): NyxAgentAcknowledgement {
  return {
    ...acknowledgement,
    kind: "action",
    summary: "Change a scheduled automation: id trig-123",
    tool_name: "nyxid__update_schedule",
    confirmation: { risk: "change", access_mode: "ask_every_time", reason: "access_mode" },
    automation_update: {
      trigger_id: "trig-123",
      source: "schedule",
      changed_fields: ["instruction"],
      unchanged_fields: ["label", "paused", "schedule", "agent", "thread_policy", "deliver_to", "overlap"],
      current: baseAutomationState,
      proposed: {
        ...baseAutomationState,
        instruction: "Summarize open pull requests and highlight CI failures.",
      },
      stale: false,
      ...reviewOverrides,
    },
    ...overrides,
  };
}

it("renders an instruction-only automation update with expandable full instruction and explicit unchanged fields", async () => {
  const longProposed = [
    "Step 1: Check all repositories for failing checks.",
    "Step 2: Group failures by team and link each failing run.",
    "Step 3: Highlight regressions introduced in the last 24 hours.",
    "Step 4: Include owner handles for blocking pull requests.",
    "Step 5: Note any flaky tests observed twice.",
    "Step 6: Keep the brief under ten bullets.",
    "Step 7: END_MARKER_VERBATIM_LINE_SEVEN.",
  ].join("\n");
  const decide = vi.fn().mockResolvedValue(undefined);
  render(
    <NyxAgentAcknowledgementCard
      acknowledgement={automationUpdateCard(
        { expires_at: new Date(Date.now() + 8 * 60_000).toISOString() },
        { proposed: { ...baseAutomationState, instruction: longProposed } },
      )}
      deciding={false}
      onDecision={decide}
    />,
  );

  const card = screen.getByRole("region", { name: "Update automation: Morning Brief" });
  expect(card).toHaveTextContent("Pending");
  expect(card).toHaveTextContent("Scheduled automation");
  expect(screen.getByText("trig-123")).not.toBeVisible();
  expect(screen.getByText("agent-nyxbot")).not.toBeVisible();
  fireEvent.click(screen.getByText("Details"));
  expect(screen.getByText("trig-123")).toBeVisible();
  expect(screen.getByText("agent-nyxbot")).toBeVisible();
  expect(card).toHaveTextContent(/\d+ min left/);
  expect(card).toHaveTextContent("Summarize open pull requests.");
  expect(card).not.toHaveTextContent("END_MARKER_VERBATIM_LINE_SEVEN");

  const expand = screen.getByRole("button", { name: "Show full instruction" });
  expect(expand).toHaveAttribute("aria-expanded", "false");
  fireEvent.click(expand);
  expect(card).toHaveTextContent("END_MARKER_VERBATIM_LINE_SEVEN");
  expect(screen.getByRole("button", { name: "Show less" })).toHaveAttribute("aria-expanded", "true");

  // Unchanged section explicitly shows untouched schedule, agent, thread, delivery, and overlap.
  expect(card).toHaveTextContent("Unchanged");
  expect(card).toHaveTextContent("At 09:00 every day, Asia/Singapore (0 9 * * *)");
  expect(card).toHaveTextContent("NyxBot");
  expect(card).toHaveTextContent("Home thread");
  expect(card).toHaveTextContent("Web thread");
  expect(card).toHaveTextContent("Skip");

  fireEvent.click(screen.getByRole("button", { name: "Allow" }));
  await waitFor(() => expect(decide).toHaveBeenCalledExactlyOnceWith("allow"));
});

it("renders before-and-after diffs for timing, destination, agent, thread, pause, overlap and webhook policy changes", async () => {
  render(
    <NyxAgentAcknowledgementCard
      acknowledgement={automationUpdateCard(
        {},
        {
          source: "webhook",
          changed_fields: [
            "label",
            "paused",
            "schedule",
            "agent",
            "thread_policy",
            "deliver_to",
            "overlap",
            "confirmation_policy",
          ],
          unchanged_fields: ["instruction"],
          current: baseAutomationState,
          proposed: {
            ...baseAutomationState,
            label: "Evening Ops Brief",
            status: "disabled",
            schedule: {
              kind: "cron",
              description: "At 18:00 Monday–Friday, America/New_York",
              expression: "0 18 * * 1-5",
              timezone: "America/New_York",
              max_runs: 20,
            },
            agent_id: "agent-ops",
            agent_name: "Ops Specialist",
            thread_policy: "dedicated",
            deliver_to: { type: "chat", chat_id: "chat-42", platform: "telegram", label: "Ops Room" },
            overlap: "queue",
            confirmation_policy: "destructive",
          },
        },
      )}
      deciding={false}
      onDecision={vi.fn()}
    />,
  );

  const card = screen.getByRole("region", { name: "Update automation: Morning Brief" });
  expect(card).toHaveTextContent("Webhook automation");
  expect(card).toHaveTextContent("Morning Brief → Evening Ops Brief");
  expect(card).toHaveTextContent("Active → Paused");
  expect(card).toHaveTextContent("At 09:00 every day, Asia/Singapore (0 9 * * *) → At 18:00 Monday–Friday, America/New_York (0 18 * * 1-5) · max 20 runs");
  expect(card).toHaveTextContent("NyxBot → Ops Specialist");
  expect(card).toHaveTextContent("Home thread → One thread for this automation");
  expect(card).toHaveTextContent("Web thread → telegram · Ops Room");
  expect(screen.getByText("chat-42")).not.toBeVisible();
  fireEvent.click(screen.getByText("Details"));
  expect(screen.getByText("chat-42")).toBeVisible();
  expect(card).toHaveTextContent("Skip → Queue one");
  expect(card).toHaveTextContent("Every changing action (recommended) → Only destructive actions");
  expect(card).toHaveTextContent("Unchanged");
  expect(card).toHaveTextContent("Summarize open pull requests.");

  for (const [language, heading] of [
    ["zh-CN", "更新自动化：Morning Brief"],
    ["zh-TW", "更新自動化：Morning Brief"],
    ["en", "Update automation: Morning Brief"],
  ]) {
    await act(async () => { await appI18n.changeLanguage(language); });
    expect(card).toHaveAccessibleName(heading!);
  }
});

it("distinguishes identically named automation destinations before opening Details", () => {
  const room = { type: "chat" as const, label: "Operations", chat_id: "chat-1" };
  render(<NyxAgentAcknowledgementCard acknowledgement={automationUpdateCard({}, {
    changed_fields: ["deliver_to", "agent"], unchanged_fields: [],
    current: { ...baseAutomationState, deliver_to: room },
    proposed: { ...baseAutomationState, agent_id: "agent-2", deliver_to: { ...room, chat_id: "chat-2" } },
  })} deciding={false} onDecision={vi.fn()} />);
  expect(screen.getByText("Operations (chat-1)")).toBeVisible();
  expect(screen.getByText("Operations (chat-2)")).toBeVisible();
  expect(screen.getByText("NyxBot (agent-2)")).toBeVisible();
});

it("requires Review full request in pinned DecisionStack before offering Allow and supports stale refusal", async () => {
  const decide = vi.fn().mockResolvedValue(undefined);
  const stack = (row: NyxAgentAcknowledgement) => (
    <DecisionStack
      items={[{
        id: row.id,
        content: <NyxAgentAcknowledgementCard acknowledgement={row} deciding={false} onDecision={decide} />,
      }]}
      onEmptyFocus={vi.fn()}
    />
  );

  const view = render(stack(automationUpdateCard()));
  expect(screen.queryByRole("button", { name: "Allow" })).not.toBeInTheDocument();
  expect(screen.getByRole("button", { name: "Deny" })).toBeEnabled();
  expect(screen.getByText("Changes: Instruction")).toBeVisible();

  fireEvent.click(screen.getByRole("button", { name: "Review full request" }));
  const dialog = screen.getByRole("dialog");
  expect(dialog).toHaveTextContent("Summarize open pull requests and highlight CI failures.");
  expect(screen.getByRole("button", { name: "Allow" })).toBeEnabled();

  // When the automation becomes stale, Allow is disabled while Deny remains enabled.
  view.rerender(stack(automationUpdateCard({}, { stale: true })));
  expect(screen.getByRole("button", { name: "Allow" })).toBeDisabled();
  expect(screen.getAllByRole("alert").some((el) => el.textContent?.includes("This automation changed after this confirmation was requested"))).toBe(true);
  fireEvent.click(screen.getByRole("button", { name: "Deny" }));
  await waitFor(() => expect(decide).toHaveBeenCalledExactlyOnceWith("deny"));
});

it("shows terminal states and live expiry for automation update cards", () => {
  vi.useFakeTimers();
  try {
    const decide = vi.fn();
    const requestAgain = vi.fn();
    const view = render(
      <NyxAgentAcknowledgementCard
        acknowledgement={automationUpdateCard({ expires_at: new Date(Date.now() + 1000).toISOString() })}
        deciding={false}
        onDecision={decide}
        onRequestAgain={requestAgain}
      />,
    );
    expect(screen.getByRole("button", { name: "Allow" })).toBeEnabled();
    act(() => { vi.advanceTimersByTime(1001); });
    expect(screen.getByRole("status")).toHaveTextContent("Expired · Update automation: Morning Brief");
    expect(screen.queryByRole("button", { name: "Allow" })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Ask for a new confirmation" }));
    expect(requestAgain).toHaveBeenCalledTimes(1);

    for (const [status, expected] of [
      ["allowed", "You allowed · Update automation: Morning Brief"],
      ["denied", "You denied · Update automation: Morning Brief"],
      ["used", "Used · Update automation: Morning Brief"],
    ] as const) {
      view.rerender(
        <NyxAgentAcknowledgementCard
          acknowledgement={automationUpdateCard({ status, decided_by: "user" })}
          deciding={false}
          onDecision={decide}
        />,
      );
      expect(screen.getByRole("status")).toHaveTextContent(expected);
      expect(screen.queryByRole("button", { name: "Allow" })).toBeNull();
    }

    // Stale allowed card surfaces a clear alert.
    view.rerender(
      <NyxAgentAcknowledgementCard
        acknowledgement={automationUpdateCard({ status: "allowed", decided_by: "user" }, { stale: true })}
        deciding={false}
        onDecision={decide}
      />,
    );
    expect(screen.getByRole("alert")).toHaveTextContent("This approval can no longer be used.");
  } finally {
    vi.useRealTimers();
  }
});

it("shows each service and operation limit on the existing Auto card", async () => {
  const decide = vi.fn().mockResolvedValue(undefined);
  const service = { name: "Mail", slug: "mail", all_operations: false, read_only: true,
    operations: ["List drafts"], has_known_operations: true };
  const key = { name: "Reports", services: [
    service,
    { ...service, name: "Files", slug: "files", read_only: false, all_operations: true, operations: [] },
    { ...service, name: "Posts", slug: "posts", read_only: false, operations: ["Publish post"] },
    { ...service, name: "Archive", slug: "archive", has_known_operations: false, operations: [] },
  ] };
  render(<NyxAgentAcknowledgementCard acknowledgement={{
    ...acknowledgement, kind: "action", tool_name: "nyxid__create_key_request",
    confirmation: { risk: "sensitive", access_mode: "nyxmode", reason: "access_mode", key_request: key },
  }} accessMode="nyxmode" deciding={false} onDecision={decide} />);
  expect(screen.getByText("Prepare the Agent Key “Reports”?")).toBeVisible();
  expect(screen.getByText("Mail")).toBeVisible();
  expect(screen.getByText("Read only")).toBeVisible();
  expect(screen.getByText("All operations")).toBeVisible();
  expect(screen.getByText("Selected operations only")).toBeVisible();
  expect(screen.getByText("Publish post")).toBeVisible();
  expect(screen.getByText("No access")).toBeVisible();
  expect(screen.getByText(/Read-only access is unavailable/)).toBeVisible();
  fireEvent.click(screen.getByRole("button", { name: "Allow" }));
  await waitFor(() => expect(decide).toHaveBeenCalledExactlyOnceWith("allow"));
});

it("shows a rotation by key name in the decision and receipt", () => {
  const row: NyxAgentAcknowledgement = {
    ...acknowledgement, kind: "action", tool_name: "nyxid__request_key_rotation", summary: "old-key",
    confirmation: { risk: "destructive", reason: "access_mode", key_request: { name: "Reports", services: [] } },
  };
  const decide = vi.fn();
  const view = render(<NyxAgentAcknowledgementCard acknowledgement={row} deciding={false} onDecision={decide} />);
  expect(screen.getByText("Prepare a replacement for “Reports”?")).toBeVisible();
  expect(screen.getByText(/disables the old key/)).toBeVisible();
  expect(screen.queryByText(/old-key/)).toBeNull();
  view.rerender(<NyxAgentAcknowledgementCard acknowledgement={{ ...row, status: "used" }} deciding={false} onDecision={decide} />);
  expect(screen.getByRole("status")).toHaveTextContent("Reports");
  expect(screen.queryByText(/old-key/)).toBeNull();
});

it("keeps an unambiguous key service slug in Details and distinguishes duplicate names", () => {
  const service = { name: "GitHub", slug: "api-github-pat", all_operations: true,
    read_only: false, operations: [], has_known_operations: true };
  const card = (services: typeof service[]) => <NyxAgentAcknowledgementCard acknowledgement={{
    ...acknowledgement, kind: "action", tool_name: "nyxid__create_key_request",
    confirmation: { risk: "sensitive", reason: "access_mode", key_request: { name: "Reports", services },
      presentation: { lines: [], identifiers: ["connection-id"] } },
  }} deciding={false} onDecision={vi.fn()} />;
  const view = render(card([service]));
  expect(screen.getByText("GitHub")).toBeVisible();
  expect(screen.getByText("api-github-pat")).not.toBeVisible();
  view.rerender(card([service, { ...service, slug: "api-github" }]));
  expect(screen.getByText("· api-github-pat")).toBeVisible();
  expect(screen.getByText("· api-github")).toBeVisible();
});

it.each(["guild_create_work", "guild_ask_agent", "guild_ask_person", "guild_ask_coordinator"])("reviews the full literal %s request before allowing it", (tool) => {
  const create = tool === "guild_create_work";
  const title = create ? "Compare reports" : undefined;
  const text = "Keep  spaces.\n<em>Text only</em>" + "检查".repeat(500);
  const summary = create
    ? "Give Ada work in Research. The agent can read the result of T-2. Reviewer: Ari. Revision limit: 0."
    : tool === "guild_ask_person"
      ? "Ask the person who gave the goal in Research. People with access can read the question. Work will wait for their answer."
      : "Ask Ada a question in Research.";
  const card = nyxAgentAcknowledgementSchema.parse({
    ...acknowledgement,
    kind: "action",
    tool_name: `nyxid__${tool}`,
    summary,
    confirmation: { risk: "change", reason: "access_mode", access_mode: "ask_every_time",
      workspace_request: { title, text, criteria: create ? ["Include  evidence."] : undefined } },
  });
  const decide = vi.fn();
  render(<DecisionStack items={[{ id: card.id, content:
    <NyxAgentAcknowledgementCard acknowledgement={card} deciding={false} onDecision={decide} />,
  }]} onEmptyFocus={vi.fn()} />);
  expect(screen.queryByRole("button", { name: "Allow" })).not.toBeInTheDocument();
  if (title) expect(screen.getByText(title)).toBeVisible();
  fireEvent.click(screen.getByRole("button", { name: "Review full request" }));
  expect(screen.getByRole("heading", { name: /Research/ })).toHaveTextContent(summary);
  expect(screen.getByRole("blockquote").textContent).toBe(text);
  if (create) expect(screen.getByText("Include evidence.")).toBeVisible();
  expect(screen.getByRole("button", { name: "Allow" })).toBeVisible();
  expect(decide).not.toHaveBeenCalled();
});

it("shows a short workspace question inline and keeps its line breaks", () => {
  const text = "What is waiting?\nAny blockers?";
  const card = nyxAgentAcknowledgementSchema.parse({
    ...acknowledgement, kind: "action", tool_name: "nyxid__guild_ask_coordinator",
    summary: "Ask Ada a question in Research.",
    confirmation: { risk: "change", reason: "access_mode", workspace_request: { text } },
  });
  render(<NyxAgentAcknowledgementCard acknowledgement={card} deciding={false} onDecision={vi.fn()} />);
  expect(screen.getByRole("blockquote").textContent).toBe(text);
  expect(screen.getByRole("button", { name: "Allow" })).toBeVisible();
});

it.each([
  ["en", "Give haiku-critic more access"],
  ["zh-CN", "授予 haiku-critic 更多权限"],
  ["zh-TW", "授予 haiku-critic 更多權限"],
])("translates a named permission and keeps identifiers behind Details in %s", async (language, title) => {
  await act(async () => { await appI18n.changeLanguage(language); });
  const card = nyxAgentAcknowledgementSchema.parse({
    ...acknowledgement, kind: "action", tool_name: "nyxid__grant_subagent",
    summary: 'Give haiku-critic more access\nGitHub: only "List repository issues" and "Read and write"',
    confirmation: { risk: "change", reason: "access_mode", presentation: {
      identifiers: ["connection-id"], lines: [
        { template: "Give {{name}} more access", name: "haiku-critic", detail: "" },
        { template: "{{name}}: only {{detail}}", name: "GitHub", detail: '"List repository issues" and "Read and write"' },
      ],
    } },
  });
  const view = render(<NyxAgentAcknowledgementCard acknowledgement={card} deciding={false} onDecision={vi.fn()} />);
  expect(screen.getByRole("heading")).toHaveTextContent(title);
  expect(screen.getByRole("heading")).toHaveTextContent(language === "en"
    ? 'GitHub: only "List repository issues" and "Read and write"'
    : '"List repository issues"和"Read and write"');
  expect(screen.getByText("connection-id")).not.toBeVisible();
  view.rerender(<NyxAgentAcknowledgementCard acknowledgement={{ ...card, status: "used" }} deciding={false} onDecision={vi.fn()} />);
  expect(screen.getByRole("status")).toHaveTextContent(title);
  view.rerender(<NyxAgentAcknowledgementCard acknowledgement={{ ...card, summary: card.summary + "\nAdditional warning" }} deciding={false} onDecision={vi.fn()} />);
  expect(screen.getByRole("heading")).toHaveTextContent("Additional warning");
});

it("keeps a workspace request closed until the person opens the full review and Details", () => {
  const card = nyxAgentAcknowledgementSchema.parse({
    ...acknowledgement, kind: "action", summary: "List repository issues · acme/docs",
    review_ids: ["operation-id"], workspace_arguments: '{"repo": "docs", "sort": "created", "id": 9007199254740993}',
  });
  render(<DecisionStack items={[{ id: card.id, content:
    <NyxAgentAcknowledgementCard acknowledgement={card} deciding={false} onDecision={vi.fn()} />,
  }]} onEmptyFocus={vi.fn()} />);
  expect(screen.queryByText("operation-id")).toBeNull();
  fireEvent.click(screen.getByRole("button", { name: "Review full request" }));
  expect(screen.getByText("operation-id")).not.toBeVisible();
  expect(screen.getByText(/"sort": "created"/)).not.toBeVisible();
  fireEvent.click(screen.getByText("Details"));
  expect(screen.getByText("operation-id")).toBeVisible();
  expect(screen.getByText(/"sort": "created"/)).toBeVisible();
  expect(screen.getByText(/9007199254740993/)).toBeVisible();
});

it("requires the current CMA review even in Full access", async () => {
  const decide = vi.fn();
  const original = useAuthStore.getState().user;
  useAuthStore.setState({ user: { id: "owner" } as never });
  const read = vi.spyOn(assistantClient, "assistantJson").mockResolvedValueOnce({}).mockResolvedValueOnce({
    client_name: "CMA", scopes: "proxy", review: "signed",
    services: [{ id: "selected", name: "My model", slug: "model" }],
  });
  try {
    render(<NyxAgentAcknowledgementCard conversationId="chat" deciding={false} accessMode="autopilot"
      onDecision={decide} acknowledgement={{ ...acknowledgement, kind: "action",
        tool_name: "nyxid.service_execution", confirmation: { mandatory: "cma_creation", risk: "change", reason: "delegation" } }} />);
    fireEvent.click(await screen.findByRole("button", { name: "Refresh" }));
    expect(screen.getByRole("button", { name: "Allow" })).toBeDisabled();
    expect(await screen.findByText("My model")).toBeInTheDocument();
    expect(screen.getByText(/verify your identity, read your profile, email address and roles/)).toBeVisible();
    expect(screen.getByText(/even if creation fails/)).toBeVisible();
    expect(screen.queryByText("This confirmation applies once, to this action only.")).toBeNull();
    expect(screen.getByRole("link", { name: "Access & Authorizations" })).toHaveAttribute("href", "/settings/consents");
    fireEvent.click(screen.getByRole("button", { name: "Allow" }));
    expect(decide).toHaveBeenCalledWith("allow", undefined, "signed");
  } finally {
    read.mockRestore();
    useAuthStore.setState({ user: original });
  }
});

it("uses the chat language for the app permission and replacement notice", async () => {
  const original = useAuthStore.getState().user;
  useAuthStore.setState({ user: { id: "owner" } as never });
  const read = vi.spyOn(assistantClient, "assistantJson").mockResolvedValueOnce({
    client_name: "CMA", scopes: "email openid profile proxy roles", review: "signed", replaces_all: true, ends_machine_access: true,
    services: [{ id: "selected", name: "My model", slug: "model", org_name: "Team", preselected: true }],
  });
  try {
    await appI18n.loadLanguages("zh-CN");
    render(<CardLanguageContext.Provider value="zh-CN">
      <NyxAgentAcknowledgementCard conversationId="chat" deciding={false} accessMode="autopilot"
        onDecision={vi.fn()} acknowledgement={{ ...acknowledgement, kind: "action",
          tool_name: "nyxid.service_execution", confirmation: { mandatory: "cma_creation", risk: "change", reason: "delegation" } }} />
    </CardLanguageContext.Provider>);
    expect(await screen.findByText(/即使创建失败/)).toBeVisible();
    expect(screen.getByText(/机器访问权限也会终止/)).toBeVisible();
    expect(screen.getByText("Team")).toBeVisible();
    expect(screen.getByRole("link", { name: "访问与授权" })).toHaveAttribute("href", "/settings/consents");
  } finally {
    read.mockRestore();
    useAuthStore.setState({ user: original });
  }
});

it("names the required connection in the card language and rechecks it on refresh", async () => {
  const original = useAuthStore.getState().user;
  useAuthStore.setState({ user: { id: "owner" } as never });
  const read = vi.spyOn(assistantClient, "assistantJson").mockRejectedValueOnce(
    new assistantClient.AssistantHttpError(new Response(null, { status: 403 }), {
      error: "missing_access", error_code: 1002, message: "Unavailable",
      details: { reason: "cma_connection_required", target: "shared-model" },
    }),
  ).mockResolvedValueOnce({
    client_name: "CMA", scopes: "email openid profile proxy roles", review: "restored",
    services: [{ id: "one", name: "My model", slug: "shared-model", preselected: true }],
  });
  try {
    await appI18n.loadLanguages("zh-CN");
    render(<CardLanguageContext.Provider value="zh-CN">
      <NyxAgentAcknowledgementCard conversationId="chat" deciding={false} accessMode="autopilot"
        onDecision={vi.fn()} acknowledgement={{ ...acknowledgement, kind: "action",
          tool_name: "nyxid.service_execution", confirmation: { mandatory: "cma_creation", risk: "change", reason: "delegation" } }} />
    </CardLanguageContext.Provider>);
    expect(await screen.findByText(/CMA 需要使用 shared-model 连接/)).toBeVisible();
    const alert = screen.getByRole("alert");
    fireEvent.click(within(alert).getByRole("button"));
    expect(await screen.findByText("My model")).toBeVisible();
    expect(screen.queryByRole("alert")).toBeNull();
  } finally {
    read.mockRestore();
    useAuthStore.setState({ user: original });
  }
});
