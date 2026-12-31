import { appI18n } from "@/i18n";
import { cleanup, render, screen, within } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import {
  notificationSchema,
  type NotificationKind,
} from "@/schemas/assistant-notifications";
import { notificationSentence } from "@/lib/assistant/notification-presentation";
import { NotificationRow } from "./notifications-panel";
vi.mock("@tanstack/react-router", () => ({ useNavigate: () => vi.fn() }));
afterEach(cleanup);
const agent = {
  type: "agent",
  id: "researcher",
  name: "researcher",
  display_name: "Researcher",
  kind: "specialist",
};
const fixture = (kind: NotificationKind, extra = {}) =>
  notificationSchema.parse({
    id: "n",
    kind,
    actor: agent,
    source: {
      type: "conversation",
      id: "c",
      label: "Launch plan",
      agent_id: "researcher",
    },
    preview: "The release checklist is ready.",
    count: 3,
    created_at: new Date().toISOString(),
    updated_at: new Date().toISOString(),
    ...extra,
  });
it.each([
  ["automation_result", "Morning digest finished", "automation"],
  ["automation_problem", "Morning digest failed", "automation"],
  ["needs_decision", "Researcher needs your decision in Launch plan", "agent"],
  ["agent_update", "Researcher reported back in Launch plan", "agent"],
  ["chat_update", "Researcher replied in Launch plan on Lark", "agent"],
  ["group_mention", "Researcher mentioned you in Launch plan", "agent"],
] as const)(
  "renders %s with its avatar, badge and sentence",
  (kind, sentence, avatar) => {
    const item = fixture(kind, {
      platform: "lark",
      ...(avatar === "automation"
        ? {
            actor: {
              type: "automation",
              id: "trigger",
              name: "Morning digest",
            },
          }
        : {}),
    });
    const { container } = render(
      <ul>
        <NotificationRow item={item} onOpen={vi.fn()} />
      </ul>,
    );
    const row = screen.getByRole("button", {
      name: `${sentence}, unread${kind === "needs_decision" ? ", needs your decision" : ""}`,
    });
    expect(row).toHaveTextContent(sentence);
    expect(row).toHaveTextContent("The release checklist is ready.");
    expect(row).toHaveTextContent("3 new");
    const unread = within(row).getByText("Unread");
    expect(unread).toHaveAttribute("aria-hidden", "true");
    expect(unread.nextElementSibling?.tagName).toBe("TIME");
    expect(row).toHaveAccessibleDescription("3 new");
    expect(
      container.querySelector(`[data-notification-avatar="${avatar}"]`),
    ).toBeTruthy();
    expect(
      container.querySelector(`[data-notification-badge="${kind}"]`),
    ).toBeTruthy();
    if (avatar === "agent")
      expect(
        container.querySelector("[data-notification-avatar] > span"),
      ).toHaveClass("h-8", "w-8");
    if (kind === "chat_update")
      expect(
        container.querySelector('[data-channel-platform="lark"]'),
      ).toBeTruthy();
  },
);
it("uses the sidebar's crew stack and falls back to the system identity", () => {
  const item = fixture("group_mention", {
    source: {
      type: "collaboration_group",
      id: "g",
      label: "Launch crew",
      group_id: "g",
    },
    participants: [agent, { ...agent, id: "writer", name: "Writer" }],
  });
  const { container, rerender } = render(
    <ul>
      <NotificationRow item={item} onOpen={vi.fn()} />
    </ul>,
  );
  expect(
    container.querySelector('[data-notification-avatar="crew"] > span'),
  ).toHaveClass("-space-x-1.5");
  expect(screen.getByRole("button").querySelectorAll("strong")).toHaveLength(2);
  rerender(
    <ul>
      <NotificationRow
        item={fixture("agent_update", {
          actor: { type: "system", name: "NyxID" },
        })}
        onOpen={vi.fn()}
      />
    </ul>,
  );
  expect(
    container.querySelector('[data-notification-avatar="system"]'),
  ).toBeTruthy();
  expect(screen.getByRole("button")).toHaveTextContent(
    "NyxID replied in Launch plan",
  );
});
it.each([
  [{ outcome: "paused" }, "was paused"],
  [{ outcome: "skipped", reason: "queue_full" }, "was skipped"],
  [
    { outcome: "failed", reason: "result_delivery_failed" },
    "could not deliver its result",
  ],
])(
  "uses stable terminal codes for automation wording (%j)",
  (extra, action) => {
    const item = fixture("automation_problem", {
      actor: { type: "automation", name: "Digest" },
      ...extra,
    });
    expect(notificationSentence(item).text).toBe(`Digest ${action}`);
  },
);

it.each(["group", "collaboration_group"] as const)(
  "reuses the stacked avatar for %s sources, including decisions",
  (type) => {
    const item = fixture("needs_decision", {
      source: { type, id: "g", group_id: "g", label: "Launch crew" },
      participants: [agent],
    });
    const { container } = render(
      <ul>
        <NotificationRow item={item} onOpen={vi.fn()} />
      </ul>,
    );
    expect(
      container.querySelector('[data-notification-avatar="crew"] > span'),
    ).toHaveClass("-space-x-1.5");
    expect(
      container.querySelector('[data-notification-badge="needs_decision"]'),
    ).toBeTruthy();
    expect(screen.getByRole("button")).toHaveTextContent(
      "Researcher needs your decision in Launch crew",
    );
  },
);
it.each(["channel_chat", "conversation"] as const)(
  "uses the agent and platform mark for %s chat sources",
  (type) => {
    const item = fixture("chat_update", {
      source: { type, id: "c", conversation_id: "c", label: "Launch room" },
      platform: "telegram",
    });
    const { container } = render(
      <ul>
        <NotificationRow item={item} onOpen={vi.fn()} />
      </ul>,
    );
    expect(
      container.querySelector('[data-notification-avatar="agent"]'),
    ).toBeTruthy();
    expect(
      container.querySelector('[data-channel-platform="telegram"]'),
    ).toBeTruthy();
    expect(screen.getByRole("button")).toHaveTextContent(
      "Researcher replied in Launch room on Telegram",
    );
  },
);

it.each([
  "telegram",
  "lark",
  "feishu",
  "discord",
  "slack",
  "whatsapp",
  "x",
  "twitter",
  "unknown",
])(
  "renders a single bare %s platform glyph without a nested bot badge",
  (platform) => {
    const { container } = render(
      <ul>
        <NotificationRow
          item={fixture("chat_update", { platform })}
          onOpen={vi.fn()}
        />
      </ul>,
    );
    const badge = container.querySelector(
      '[data-notification-badge="chat_update"]',
    )!;
    expect(badge.children).toHaveLength(1);
    expect(badge.firstElementChild?.tagName.toLowerCase()).toBe("svg");
    expect(badge.querySelectorAll("svg")).toHaveLength(1);
    expect(
      badge.querySelector(`[data-channel-platform="${platform}"]`),
    ).toBeTruthy();
    expect(badge.querySelector(".lucide-bot, [data-slug]")).toBeNull();
    if (platform === "unknown")
      expect(badge.querySelector(".lucide-message-square")).toBeTruthy();
  },
);

it.each([
  [
    "channel chat",
    "chat_update",
    {
      title: "Launch · support bot · Guest group chat",
      source: {
        type: "channel_chat",
        id: "c",
        channel_id: "ch",
        label: "Guest group chat",
      },
    },
    "Launch · support bot",
  ],
  [
    "linked chat",
    "chat_update",
    { source: { type: "conversation", id: "c", label: "Morgan · Telegram" } },
    "Researcher",
  ],
  [
    "matching bot label",
    "chat_update",
    {
      title: "Launch plan · Launch plan",
      source: {
        type: "channel_chat",
        id: "c",
        channel_id: "ch",
        label: "Launch plan",
      },
    },
    null,
  ],
  ["thread", "agent_update", {}, null],
  ["decision", "needs_decision", {}, null],
  [
    "crew",
    "agent_update",
    {
      source: { type: "group", id: "g", group_id: "g", label: " Launch plan " },
    },
    null,
  ],
  [
    "mention",
    "group_mention",
    {
      source: {
        type: "collaboration_group",
        id: "g",
        group_id: "g",
        label: "Launch crew",
      },
    },
    null,
  ],
  ["automation with a named runner", "automation_result", {}, "Researcher"],
  [
    "automation without a named runner",
    "automation_result",
    { actor: { type: "automation", name: "Morning digest" } },
    null,
  ],
  [
    "automation problem without a named runner",
    "automation_problem",
    { actor: { type: "automation", name: "Morning digest" } },
    null,
  ],
] as const)(
  "keeps only additional chip context for %s",
  (_scenario, kind, extra, context) => {
    const item = fixture(kind, extra);
    const { container } = render(
      <ul>
        <NotificationRow item={item} onOpen={vi.fn()} />
      </ul>,
    );
    const chip = container.querySelector("[data-notification-context]");
    expect(chip?.textContent ?? null).toBe(context);
    if (chip)
      expect(chip.textContent).not.toBe(notificationSentence(item).target);
    expect(container.querySelector("time")).toBeTruthy();
  },
);

it("translates a private workspace limit notice while preserving ordinary message previews", async () => {
  const preview = "Your agents reached the hourly start limit in Workspaces. Queued work continues when room opens.";
  await appI18n.changeLanguage("zh-CN");
  try {
    render(<ul>
      <NotificationRow item={fixture("agent_update", { preview, reason: "workspace_limit" })} onOpen={vi.fn()} />
      <NotificationRow item={fixture("agent_update", { preview })} onOpen={vi.fn()} />
    </ul>);
    expect(screen.getByText(/你的智能体已达到工作区每小时的工作启动上限/)).toBeVisible();
    expect(screen.getByText(preview)).toBeVisible();
  } finally {
    await appI18n.changeLanguage("en");
  }
});

it("includes the localized workspace request in the accessible name", async () => {
  const item = fixture("needs_decision", {
    actor: { type: "system", name: "The workspace" },
    source: { type: "workspace_ask", id: "w", label: "Workspace", sender_fallback: true, title_fallback: true },
    preview: "Review the result", reason: "workspace_review",
  });
  try {
    await appI18n.changeLanguage("zh-CN");
    render(<NotificationRow item={item} onOpen={vi.fn()} />);
    const button = screen.getByRole("button");
    expect(button).toHaveAccessibleName(/审核结果/);
    expect(button).not.toHaveTextContent(/workspace/i);
  } finally {
    await appI18n.changeLanguage("en");
  }
});

it("localizes unavailable workspace previews in the bell", async () => {
  const item = fixture("needs_decision", {
    source: { type: "workspace_ask", id: "w", label: "Workspace", title_fallback: true },
    preview: "Workspace details unavailable", reason: "workspace_unavailable",
  });
  try {
    await appI18n.changeLanguage("zh-CN");
    render(<NotificationRow item={item} onOpen={vi.fn()} />);
    expect(screen.getByRole("button")).toHaveAccessibleName(/工作区详细信息不可用/);
  } finally {
    await appI18n.changeLanguage("en");
  }
});
