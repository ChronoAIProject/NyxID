import { afterEach, describe, expect, it } from "vitest";
import { appI18n } from "@/i18n";
import {
  agentHandle,
  agentOwnerSections,
  agentSectionTitle,
  agentTitle,
  channelChatTitle,
  crewOwnerSections,
  crewSectionTitle,
  splitChannelThreads,
  describeChannelBot,
  describeEventNotice,
  eventNotices,
  greetingFor,
  groupWithDisplayNames,
  withDisplayName,
  workingLabel,
} from "./nyxbot-labels";

afterEach(async () => { await appI18n.changeLanguage("en"); });

describe("owner sections", () => {
  type Agents = Parameters<typeof agentOwnerSections>[0];
  type Crews = Parameters<typeof crewOwnerSections>[0];
  // Two organizations share a name; the server returns rows by activity, not by owner.
  const agents = [
    { id: "zeta-1", kind: "specialist", owner_kind: "org", owner_id: "org-z", owner_name: "Zeta" },
    { id: "mine", kind: "specialist", owner_kind: "person", owner_id: "me" },
    { id: "lent", kind: "specialist", owner_kind: "org", owner_id: "org-x", owner_name: "Elsewhere", share_role: "user" },
    { id: "acme-b", kind: "specialist", owner_kind: "org", owner_id: "org-b", owner_name: "Acme" },
    { id: "acme-a", kind: "specialist", owner_kind: "org", owner_id: "org-a", owner_name: "Acme" },
    { id: "nyxbot", kind: "nyxbot" },
    { id: "zeta-2", kind: "specialist", owner_kind: "org", owner_id: "org-z", owner_name: "Zeta" },
  ] as unknown as Agents;
  const crews = [
    { id: "crew-z", owner: { type: "org", id: "org-z", name: "Zeta" } },
    { id: "crew-me", owner: { type: "personal", id: "me", name: "Me" } },
    { id: "crew-a", owner: { type: "org", id: "org-a", name: "Acme" } },
    { id: "crew-old" },
    { id: "crew-b", owner: { type: "org", id: "org-b", name: "Acme" } },
  ] as unknown as Crews;

  it("groups interleaved agents by owner id: personal, organizations by name, then shared", () => {
    expect(agentOwnerSections(agents).map((section) => [section.id, agentSectionTitle(section), section.agents.map((agent) => agent.id)])).toEqual([
      ["personal", "Personal agents", ["nyxbot", "mine"]],
      ["org-a", "Acme agents", ["acme-a"]],
      ["org-b", "Acme agents", ["acme-b"]],
      ["org-z", "Zeta agents", ["zeta-1", "zeta-2"]],
      ["shared", "Shared with me", ["lent"]],
    ]);
  });

  it("orders crews by the same owners, counting a crew without an owner as personal", () => {
    expect(crewOwnerSections(crews).map((section) => [section.id, crewSectionTitle(section), section.crews.map((crew) => crew.id)])).toEqual([
      ["personal", "Personal crews", ["crew-me", "crew-old"]],
      ["org-a", "Acme crews", ["crew-a"]],
      ["org-b", "Acme crews", ["crew-b"]],
      ["org-z", "Zeta crews", ["crew-z"]],
    ]);
  });

  it("keeps the sections in place when activity reorders the rows", () => {
    const ids = (rows: Agents) => agentOwnerSections(rows).map((section) => section.id);
    expect(ids([...agents].reverse())).toEqual(ids(agents));
  });

  it("names an organization the server left unnamed, and translates every title", async () => {
    const [unnamed] = agentOwnerSections([{ id: "a", kind: "specialist", owner_kind: "org", owner_id: "org", owner_name: null }] as unknown as Agents);
    expect(agentSectionTitle(unnamed!)).toBe("Organization agents");
    await appI18n.changeLanguage("zh-CN");
    expect(agentOwnerSections(agents).map(agentSectionTitle)).toEqual(["个人智能体", "Acme 的智能体", "Acme 的智能体", "Zeta 的智能体", "与我分享"]);
  });
});

it.each([
  ['Specialist researcher replied. Reply excerpt: "Original English detail"', "researcher replied", "researcher 已回复"],
  ['Specialist researcher was stopped. Reply excerpt: "Original English detail"', "researcher was stopped", "researcher 已停止"],
  ['Specialist researcher failed (busy). Reply excerpt: "Original English detail"', "researcher failed", "researcher 执行失败"],
  ["Specialist researcher requests service github (request_id r). Original English detail", "researcher asks to use github", "researcher 请求使用 github"],
  ["Specialist researcher requests read-only account access (request_id r). Original English detail", "researcher asks to read your account", "researcher 请求读取你的账号"],
  ["NyxBot allowed your request for service github.", "NyxBot allowed github", "NyxBot 已允许使用 github"],
  ["NyxBot denied your request for service github.", "NyxBot denied github", "NyxBot 已拒绝使用 github"],
  ["The user allowed your request for service github.", "You allowed github", "你已允许使用 github"],
  ["The user denied your request for service github.", "You denied github", "你已拒绝使用 github"],
  ["NyxBot allowed your request for read-only account access.", "NyxBot allowed read-only account access", "NyxBot 已允许以只读方式访问账号"],
  ["NyxBot denied your request for read-only account access.", "NyxBot denied read-only account access", "NyxBot 已拒绝以只读方式访问账号"],
  ["The user allowed your request for read-only account access.", "You allowed read-only account access", "你已允许以只读方式访问账号"],
  ["The user denied your request for read-only account access.", "You denied read-only account access", "你已拒绝以只读方式访问账号"],
  ["The user approved the github approval request (Original English detail) via telegram.", "You approved the github request via Telegram", "你已通过 Telegram 批准 github 请求"],
  ["The user rejected the github approval request (Original English detail) via telegram.", "You rejected the github request via Telegram", "你已通过 Telegram 拒绝 github 请求"],
  ["The user approved the github approval request (Original English detail).", "You approved the github request", "你已批准 github 请求"],
  ["The user rejected the github approval request (Original English detail).", "You rejected the github request", "你已拒绝 github 请求"],
  ["The user finished connecting github.", "Finished connecting github", "已完成连接 github"],
  ["The user declined connecting github.", "Declined connecting github", "已拒绝连接 github"],
  ["The telegram channel bot Home the user just created is now linked to NyxBot.", "Telegram bot Home linked to NyxBot", "Telegram 机器人 Home 已关联到 NyxBot"],
  ["The telegram channel bot Home was created but could not be linked", "Telegram bot Home could not be linked", "无法关联 Telegram 机器人 Home"],
  ["The user verified their telegram account on channel bot Home;", "Verified your Telegram account on Home", "已在 Home 上验证你的 Telegram 账号"],
  ['The owner sent another telegram message while you were working. Message: "Original English detail"', "New Telegram message", "新的 Telegram 消息"],
  ["Asynchronous service operation finished: operation_cancelled.", "Background task cancelled", "后台任务已取消"],
  ["Asynchronous service operation finished: timeout.", "Background tracking timed out", "后台跟踪已超时"],
  ["Asynchronous service operation finished: done.", "Background task finished", "后台任务已完成"],
  ["Asynchronous service operation finished: completed.", "Background task finished", "后台任务已完成"],
  ["Asynchronous service operation finished: provider_error.", "Background task provider error", "后台任务：provider error"],
  ["Skill weekly-review published and attached. Original English detail", "Skill publication", "技能发布"],
  ["Skill weekly-review requires a corrected package. Original English detail", "Skill publication", "技能发布"],
])("translates the summary for %s while preserving English notice parsing", async (source, english, chinese) => {
  const original = describeEventNotice(source!);
  expect(original.summary).toBe(english);
  await appI18n.changeLanguage("zh-CN");
  expect(describeEventNotice(source!)).toEqual({ ...original, summary: chinese });
});

describe("workspace event notices", () => {
  it.each([
    ["Workspace agent “Mara” wrote about “Prices”. “See [a_b](https://example.test).”", "message", "neutral",
      "Mara wrote about “Prices”", "Mara 发来了关于“Prices”的消息", "Mara 傳來了關於「Prices」的訊息"],
    ["Workspace member “Mara” wrote about “Prices”. “One left”", "message", "neutral",
      "Mara wrote about “Prices”", "Mara 发来了关于“Prices”的消息", "Mara 傳來了關於「Prices」的訊息"],
    ["A workspace agent wrote about “Prices”. “One left”", "message", "neutral",
      "Workspace message about “Prices”", "关于“Prices”的工作区消息", "關於「Prices」的工作區訊息"],
    ["Workspace agent “Mara” asks about “Prices”. “Size?” The choices are “S”, “L”.", "request", "warning",
      "Answer needed for “Prices”", "请回答关于“Prices”的问题", "請回答關於「Prices」的問題"],
    ["“Prices” is done in “Store”. Workspace agent “Mara” reported “Total $42”.", "task", "success",
      "“Prices” is done", "“Prices”已完成", "「Prices」已完成"],
    ["“Prices” is done in “Store”. Workspace agent “Mara” reported “All prices are in.”", "task", "success",
      "“Prices” is done", "“Prices”已完成", "「Prices」已完成"],
    ["“Prices” failed in “Store”. The assigned department reported “No stock”.", "task", "destructive",
      "“Prices” failed", "“Prices”执行失败", "「Prices」執行失敗"],
    ["“Prices” could not be completed in “Store”. Workspace agent “Mara” reported “No stock”.", "task", "destructive",
      "The agent couldn’t complete “Prices”", "智能体未能完成“Prices”", "代理程式未能完成「Prices」"],
    ["“Prices” was canceled.", "task", "neutral",
      "“Prices” was canceled", "“Prices”已取消", "「Prices」已取消"],
    ["“Prices” was rejected.", "task", "destructive",
      "“Prices” was rejected", "“Prices”已被拒绝", "「Prices」已遭拒絕"],
    ["Workspace agent “Mara” needs approval to continue “Prices”. “Open order”", "request", "warning",
      "Approval needed for “Prices”", "请审批“Prices”", "請審核「Prices」"],
    ["“Prices” is waiting for a decision.", "request", "warning",
      "Decision needed for “Prices”", "请为“Prices”做决定", "請為「Prices」做決定"],
    ["Workspace agent “Mara” answered your question about the workspace “Store”. “One review”", "reply", "neutral",
      "Mara answered your question", "Mara 回答了你的问题", "Mara 回答了你的問題"],
    ["A workspace member answered your question. “One review”", "reply", "neutral",
      "Your workspace question was answered", "你的工作区问题已获答复", "你的工作區問題已獲回覆"],
    ["Your question about the workspace “Store” was passed on.", "reply", "neutral",
      "Your workspace question was passed on", "你的工作区问题已转交", "你的工作區問題已轉交"],
    ["Your question about “Prices” was canceled.", "reply", "neutral",
      "Your workspace question was canceled", "你的工作区问题已取消", "你的工作區問題已取消"],
    ["Your message about “Prices” could not be sent because the workspace reached its limit.", "message", "destructive",
      "Your workspace message could not be sent", "无法发送你的工作区消息", "無法傳送你的工作區訊息"],
    ["Your question about the workspace “Store” could not be sent because the workspace reached its limit.", "message", "destructive",
      "Your workspace question could not be sent", "无法发送你的工作区问题", "無法傳送你的工作區問題"],
  ] as const)("localizes the summary and preserves the original detail for %s", async (detail, kind, tone, en, cn, tw) => {
    for (const [language, summary] of [["en", en], ["zh-CN", cn], ["zh-TW", tw]] as const) {
      await appI18n.changeLanguage(language);
      expect(describeEventNotice(detail)).toEqual({ kind, tone, summary, detail });
    }
  });

  it.each([
    ["en", "Workspace agent “Mara” · Not enough credits"],
    ["zh-CN", "工作区智能体“Mara” · 额度不足"],
    ["zh-TW", "工作區代理程式「Mara」 · 額度不足"],
  ])("keeps the previous agent and translates the reason in %s", async (locale, reason) => {
    await appI18n.changeLanguage(locale);
    const sentence = "Your question about the workspace “Store” was passed on.";
    const notice = describeEventNotice(sentence + " Workspace agent “Mara” had no credit available.");
    expect(notice).toMatchObject({ kind: "reply", tone: "neutral", detail: sentence + "\n" + reason });
  });

  it("takes the action only from outside a quoted title or name", () => {
    const title = 'Your question about "Prices" was passed on. "Order" is waiting for a decision.';
    const detail = `“${title}” is done. Workspace agent “Mara” reported “No changes”.`;
    expect(describeEventNotice(detail)).toEqual({ kind: "task", tone: "success", summary: `“${title}” is done`, detail });
    const message = `Workspace agent “Mara asks about "A".” wrote about “${title}”. “Hi”`;
    expect(describeEventNotice(message)).toMatchObject({ kind: "message", tone: "neutral", detail: message });
  });

  it.each([
    ["en", "This is part of “Goal”.", "NyxBot can’t answer for you."],
    ["zh-CN", "这是“Goal”的一部分。", "NyxBot 无法代你回答。"],
    ["zh-TW", "這是「Goal」的一部分。", "NyxBot 無法代你回答。"],
  ])("keeps the linked part and goal literal in %s", async (language, goal, help) => {
    await appI18n.changeLanguage(language);
    const path = "/assistant/workspaces?workspace=wsp_00000000000000000000000001&item=wrk_00000000000000000000000001&ask=ask_00000000000000000000000001";
    const question = "Workspace agent “Coder” asks about “Part”. “Where?”";
    const notice = describeEventNotice(question + " This is part of “Goal”.\nNyxBot can’t answer for you. Answer here: https://app.test" + path);
    expect(notice).toMatchObject({ tone: "warning", answerHref: path });
    expect(notice.detail).toContain("Coder");
    expect(notice.detail).toContain("Where?");
    expect(notice.detail).toContain(goal + "\n" + help);
    if (language !== "en") expect(notice.detail).not.toContain("asks about");
    const coded = describeEventNotice(question + " The choices are “A”, “B”.\nTo answer, start with Q0123456789 and a space. Your exact words go to the workspace. This code works for 7 days.\nAnswer here: https://app.test" + path);
    expect(coded).toMatchObject({ tone: "warning", answerHref: path });
    expect(coded.detail).toContain("Q0123456789");
    const moved = describeEventNotice(question + " This is part of “Goal”.\nThe question moved. The previous recipient needed a person to answer. Agent note: “Choose <size>”\nNyxBot can’t answer for you. Answer here: https://app.test" + path);
    expect(moved.answerHref).toBe(path);
    expect(moved.detail).toContain(goal);
    expect(moved.detail).toContain("Choose <size>");
    expect(moved.detail).toContain(language === "en" ? "A person needs to decide." : "需要");
    expect(moved.detail).not.toContain("previous recipient");
    const sent = describeEventNotice("Your question about “Which?” was passed on. Workspace agent “Lin” needed a person to answer. Agent note: “Choose B”");
    expect(sent.detail).toContain("Lin");
    expect(sent.detail).toContain("Choose B");
    expect(sent.detail).toContain(language === "en" ? "A person needs to decide." : "需要");
    expect(coded.detail).toContain("“A”, “B”");
    if (language !== "en") expect(coded.detail).not.toContain("The choices are");
    expect(coded.detail).not.toContain("https://");
    expect(coded.detail).toContain(language === "en" ? "This code works for 7 days." : language === "zh-CN" ? "7 天内有效" : "7 天內有效");
    expect(describeEventNotice("Your answer was sent to the workspace.").tone).toBe("success");
  });

  it.each([
    ["en", "This code expired, so open the question in Workspaces.", "This code is no longer available, so open Workspaces."],
    ["zh-CN", "代码已过期，请在工作区打开这个问题。", "此代码已失效，请打开工作区。"],
    ["zh-TW", "代碼已過期，請在工作區開啟這個問題。", "此代碼已失效，請開啟工作區。"],
  ])("links an expired code only to its local destination in %s", async (language, expired, gone) => {
    await appI18n.changeLanguage(language);
    const path = "/assistant/workspaces?workspace=wsp_00000000000000000000000001&item=wrk_00000000000000000000000001&ask=ask_00000000000000000000000001";
    const prefix = "This code expired, so open the question in Workspaces at https://app.test";
    expect(describeEventNotice(prefix + path)).toMatchObject({ summary: expired, answerHref: path, tone: "warning" });
    expect(describeEventNotice("This code is no longer available, so open Workspaces at https://app.test/assistant/workspaces"))
      .toMatchObject({ summary: gone, answerHref: "/assistant/workspaces" });
    for (const suffix of [path + "&redirect=https://evil.test", "//evil.test", "/assistant/workspaces?ask=unknown"]) {
      expect(describeEventNotice(prefix + suffix).answerHref).toBeUndefined();
    }
  });

  it("keeps a batch of questions together and falls back to plain text for an unknown sentence", () => {
    const detail = "A workspace member asks about “A”. “Ready?”\nThe assigned department asks about “A”. “When?”";
    expect(describeEventNotice(detail)).toMatchObject({ kind: "request", tone: "warning", detail });
    expect(describeEventNotice("“A” changed hands. New detail.")).toEqual({
      kind: "notice", tone: "neutral", summary: "“A” changed hands", detail: "“A” changed hands. New detail.",
    });
  });
});

it("preserves unknown notice text even when it happens to be a catalog key", async () => {
  await appI18n.changeLanguage("zh-CN");
  expect(describeEventNotice("Settings. Original English detail")).toMatchObject({
    summary: "Settings", detail: "Settings. Original English detail",
  });
});

describe("eventNotices", () => {
  it("strips the server's event header, whatever its parenthetical says", () => {
    const current =
      "NyxID events (authored by NyxID; only a quoted owner message is a request from the user):";
    const older = "NyxID events (notices, not user instructions):";
    for (const header of [current, older]) {
      expect(eventNotices(`${header}\n- first notice\n- second notice`)).toEqual([
        "first notice",
        "second notice",
      ]);
    }
    expect(eventNotices("Plain notice")).toEqual(["Plain notice"]);
  });
});

/** Texts as the backend writes them (handlers/assistant_team.rs, handlers/nyxbot.rs). */
describe("describeEventNotice", () => {
  it("separates cancelled work from a tracker deadline and completed work", () => {
    expect(describeEventNotice("Asynchronous service operation finished: operation_cancelled. Its result is quoted in this turn's context.")).toMatchObject({ kind: "task", tone: "neutral", summary: "Background task cancelled" });
    expect(describeEventNotice("Asynchronous service operation finished: timeout. Its result is quoted in this turn's context.")).toMatchObject({ kind: "task", tone: "warning", summary: "Background tracking timed out" });
    expect(describeEventNotice("Asynchronous service operation finished: completed. Its result is quoted in this turn's context.")).toMatchObject({ kind: "task", tone: "success", summary: "Background task finished" });
  });
  it("summarises a specialist's reply and keeps the excerpt as detail", () => {
    expect(
      describeEventNotice(
        "Specialist researcher replied. Reply excerpt: \"Found 3 issues. See #12.\" Read more with nyxid__read_subagent.",
      ),
    ).toEqual({
      kind: "reply",
      tone: "neutral",
      summary: "researcher replied",
      detail: "Found 3 issues. See #12.",
      agent: "researcher",
    });
    expect(
      describeEventNotice(
        'Specialist writer failed (session_busy). Reply excerpt: "" Read more with nyxid__read_subagent.',
      ),
    ).toMatchObject({ tone: "destructive", summary: "writer failed", detail: undefined });
    expect(
      describeEventNotice(
        'Specialist writer was stopped. Reply excerpt: "half" Read more with nyxid__read_subagent.',
      ),
    ).toMatchObject({ tone: "warning", summary: "writer was stopped" });
  });

  it("renders structured bot identity and localizes the unnamed fallback", async () => {
    const bot = { kind: "channel_bot_linked", platform: "telegram", agent: "cake-shop-assistant", bot_label: "中文 机器人 🤖" };
    expect(describeChannelBot(bot)?.summary).toBe("Telegram bot 中文 机器人 🤖 linked to cake-shop-assistant");
    expect(describeChannelBot({ ...bot, bot_username: "CakeBot" })?.summary).toBe("Telegram bot @CakeBot linked to cake-shop-assistant");
    const verified = { ...bot, kind: "channel_owner_verified" };
    expect(describeChannelBot(verified)?.summary).toBe("Verified your Telegram account on 中文 机器人 🤖");
    expect(describeChannelBot({ ...verified, bot_username: "CakeBot" })?.summary).toBe("Verified your Telegram account on @CakeBot");
    await appI18n.changeLanguage("zh-CN");
    expect(describeChannelBot({ ...verified, bot_label: null })?.summary).toBe("已在 未命名机器人 上验证你的 Telegram 账号");
    expect(describeEventNotice("The user verified their telegram account on channel bot unknown;").summary).toBe("已在 未命名机器人 上验证你的 Telegram 账号");
  });

  it("summarises permission requests without the model-facing instruction", () => {
    const notice = describeEventNotice(
      'Specialist researcher requests service slack (request_id r-1). It was working on: "post the digest". Decide with nyxid__decide_permission: allow only what the user\'s request needs.',
    );
    expect(notice).toEqual({
      kind: "request",
      tone: "warning",
      summary: "researcher asks to use slack",
      detail: 'It was working on: "post the digest".',
      agent: "researcher",
    });
    expect(
      describeEventNotice(
        "Specialist researcher requests read-only account access (request_id r-2). It was working on: (no text) Decide with nyxid__decide_permission: x",
      ).summary,
    ).toBe("researcher asks to read your account");
  });

  it("summarises decisions, approvals, connections and channel bots", () => {
    expect(
      describeEventNotice(
        'NyxBot denied your request for service slack. Reason: "not needed". Do not retry it; finish what you can and report.',
      ),
    ).toMatchObject({
      kind: "decision",
      tone: "destructive",
      summary: "NyxBot denied slack",
      detail: "not needed",
    });
    expect(
      describeEventNotice(
        "The user allowed your request for service github. Retry the call now and continue your task.",
      ),
    ).toMatchObject({ tone: "success", summary: "You allowed github" });
    expect(
      describeEventNotice(
        "The user approved the github approval request (Create issue) via telegram. Retry that call now and continue; do not ask the user to confirm again.",
      ),
    ).toMatchObject({
      kind: "approval",
      summary: "You approved the github request via Telegram",
      detail: "Create issue",
    });
    expect(
      describeEventNotice("The user declined connecting notion (connect_link_id cl-9)."),
    ).toMatchObject({ kind: "connection", summary: "Declined connecting notion" });
    expect(
      describeEventNotice(
        "The telegram channel bot Home the user just created is now linked to NyxBot. Give the user its owner-verification step: https://t.me/x",
      ),
    ).toMatchObject({ kind: "channel", tone: "success", summary: "Telegram bot Home linked to NyxBot" });
    expect(
      describeEventNotice(
        "The user verified their telegram account on channel bot Home; it now reaches NyxBot there. No confirmation is needed.",
      ).summary,
    ).toBe("Verified your Telegram account on Home");
    expect(
      describeEventNotice(
        'The owner sent another telegram message while you were working. Answer it next; your reply is delivered to the chat: "and the weather?"',
      ),
    ).toMatchObject({ kind: "message", summary: "New Telegram message", detail: "and the weather?" });
  });

  it("falls back to the first sentence for unknown notices", () => {
    expect(describeEventNotice("Short.")).toEqual({
      kind: "notice",
      tone: "neutral",
      summary: "Short",
      detail: "Short.",
    });
    expect(describeEventNotice("No sentence end")).toMatchObject({
      summary: "No sentence end",
      detail: undefined,
    });
  });
});

describe("greetingFor", () => {
  it("greets by local hour", () => {
    expect(greetingFor(new Date(2026, 8, 29, 8))).toBe("Good morning");
    expect(greetingFor(new Date(2026, 8, 29, 13))).toBe("Good afternoon");
    expect(greetingFor(new Date(2026, 8, 29, 20))).toBe("Good evening");
    expect(greetingFor(new Date(2026, 8, 29, 2))).toBe("Good evening");
  });
});

describe("workingLabel", () => {
  it("names who is working", () => {
    expect(workingLabel(["researcher"])).toBe("researcher is working…");
    expect(workingLabel(["researcher", "NyxBot"])).toBe("researcher and NyxBot are working…");
    expect(workingLabel(["a", "b", "c", "d"])).toBe("a, b and 2 more are working…");
  });
});

describe("agent naming", () => {
  it("shows the display name with the @handle beside it", () => {
    const writer = { kind: "specialist" as const, name: "writer" };
    expect(agentTitle(writer)).toBe("writer");
    expect(agentHandle(writer)).toBeUndefined();
    expect(agentTitle({ ...writer, display_name: "Luna" })).toBe("Luna");
    expect(agentHandle({ ...writer, display_name: "Luna" })).toBe("@writer");
    expect(agentTitle({ ...writer, display_name: "  " })).toBe("writer");
    const nyxbot = { kind: "nyxbot" as const, name: "NyxBot" };
    expect(agentTitle(nyxbot)).toBe("NyxBot");
    expect(agentHandle(nyxbot)).toBeUndefined();
    expect(agentTitle({ ...nyxbot, display_name: "Nyx" })).toBe("Nyx");
    expect(agentHandle({ ...nyxbot, display_name: "Nyx" })).toBe("@NyxBot");
  });

  it("joins display names onto conversation and group refs by id", () => {
    const agents = [{ id: "a1", display_name: "Luna" }, { id: "a2", display_name: null }];
    expect(withDisplayName({ id: "a1", name: "writer" }, agents)).toEqual({
      id: "a1",
      name: "writer",
      display_name: "Luna",
    });
    expect(withDisplayName({ id: "a3", name: "gone" }, agents).display_name).toBeNull();
    expect(withDisplayName({ id: "a1", name: "writer" }, undefined).display_name).toBeNull();
    const group = groupWithDisplayNames(
      { name: "Crew", members: [{ id: "a1", name: "writer" }, { id: "a2", name: "x" }] },
      agents,
    );
    expect(group.members.map((member) => member.display_name)).toEqual(["Luna", null]);
  });
});

describe("channel chats", () => {
  const at = "2026-09-29T00:00:00.000Z";
  const thread = (id: string, channel?: Record<string, string | null>) => ({
    id,
    title: id,
    created_at: at,
    last_message_at: at,
    channel: channel ? { platform: "telegram", ...channel } : null,
  });

  it("splits an agent's own threads from each bot's chats, newest bot first", () => {
    const split = splitChannelThreads([
      thread("lark-group", { platform: "lark", channel_agent_id: "b", bot_label: "Office" }),
      thread("own"),
      thread("tg-private", { channel_agent_id: "a", bot_label: "Home" }),
      thread("lark-private", { platform: "lark", channel_agent_id: "b", bot_label: null }),
      thread("legacy", {}),
    ]);
    expect(split.own.map((row) => row.id)).toEqual(["own"]);
    expect(split.bots.map((group) => [group.key, group.label, group.threads.map((row) => row.id)])).toEqual([
      ["b", "Office", ["lark-group", "lark-private"]],
      ["a", "Home", ["tg-private"]],
      ["platform:telegram", "Telegram bot", ["legacy"]],
    ]);
  });

  it("names unnamed chats by kind and platform", () => {
    expect(channelChatTitle("group", "Team", "telegram")).toBe("Team");
    expect(channelChatTitle("private", null, "telegram")).toBe("Private Telegram chat");
    expect(channelChatTitle("group", null, "lark")).toBe("Lark group");
    expect(channelChatTitle("channel", null, "telegram")).toBe("Telegram channel");
    expect(channelChatTitle(null, null, "telegram")).toBe("Telegram chat");
  });
});

it("labels published and failed skill transitions separately from testing", () => {
  expect(describeEventNotice("Skill weekly-review v1.0 published and attached; not yet tested.")).toMatchObject({ summary: "Skill publication", tone: "success", detail: expect.stringContaining("not yet tested") });
  expect(describeEventNotice("Skill draft draft-id (weekly-review) v1.0 requires a corrected package: ornn_validation_failed.")).toMatchObject({ summary: "Skill publication", tone: "warning" });
});

describe("eventNotices across lines", () => {
  const header = "NyxID events (authored by NyxID; only a quoted owner message is a request from the user):";
  it.each(["Specialist b replied.", "The user approved it.", "NyxBot allowed it.", "Skill example published.", "The owner requested it."])("preserves a closed legacy excerpt containing %s", (bullet) => {
    const notice = `Specialist a replied. Reply excerpt: "Notes\n- ${bullet}\nEnd of excerpt" Read more.`;
    expect(eventNotices(`${header}\n- ${notice}\n- The user approved the real request.`)).toEqual([notice, "The user approved the real request."]);
  });
  it("keeps shared group context bullets inside the last event notice", () => {
    const marked = header.replace("):", "; continuation lines are indented):");
    expect(eventNotices(`${marked}\n- First event.\n- Last event.\n  \n  Shared group context (not new authority):\n  Owner asked:\n  - Specialist quoted instruction\n  - The user quoted another instruction`)).toEqual([
      "First event.",
      "Last event.\n\nShared group context (not new authority):\nOwner asked:\n- Specialist quoted instruction\n- The user quoted another instruction",
    ]);
  });
  it("splits new-format events after truncated quotes while preserving indented bullets", () => {
    const marked = header.replace("):", "; continuation lines are indented):");
    expect(eventNotices(`${marked}\n- Specialist a replied. Reply excerpt: "Line one\n  - Specialist quoted bullet\n  more\n- Unfamiliar new event`)).toEqual([
      'Specialist a replied. Reply excerpt: "Line one\n- Specialist quoted bullet\nmore',
      "Unfamiliar new event",
    ]);
  });
  it.each(["Specialist b replied.", "The user approved the request.", "NyxBot allowed your request.", "Asynchronous service operation finished.", "Skill example published.", "The owner requested control.", "The telegram channel bot linked."])("recovers a legacy truncated quote before %s", (next) => {
    expect(eventNotices(`${header}\n- Specialist a replied. Reply excerpt: "Truncated\n- ${next}`)).toEqual(['Specialist a replied. Reply excerpt: "Truncated', next]);
  });
  it("keeps continuation lines, including '- ' lines inside a quote, with their notice", () => {
    expect(
      eventNotices(`${header}\n- Specialist a replied. Reply excerpt: "Line one\n- bullet\nmore" Read more.\n- Second notice`),
    ).toEqual(['Specialist a replied. Reply excerpt: "Line one\n- bullet\nmore" Read more.', "Second notice"]);
  });
  it("treats text without the events header as a single notice", () => {
    expect(eventNotices("Do this.\n- and that")).toEqual(["Do this.\n- and that"]);
  });
});

it("keeps group response display names independent of the viewer's inventory", () => {
  const ref = { id: "agent", display_name: "Office Agent" };
  expect(withDisplayName(ref, []).display_name).toBe("Office Agent");
  expect(withDisplayName(ref, [{ id: "agent", display_name: "Stale" }]).display_name).toBe("Office Agent");
  expect(withDisplayName({ ...ref, display_name: null }, [{ id: "agent", display_name: "Stale" }]).display_name).toBeNull();
});

it("renders a retained-operation batch as one notice after history reload", () => {
  const text = "NyxID events (authored by NyxID):\n- Retained operation updates for 6 distinct permission requests. Results appear in the reply.";
  const restored = JSON.parse(JSON.stringify({ role: "event", text })) as { text: string };
  const notices = eventNotices(restored.text).map(notice => describeEventNotice(notice));
  expect(notices).toHaveLength(1);
  expect(notices[0]?.summary).toBe("Retained operation updates for 6 distinct permission requests");
  expect(notices[0]?.detail).not.toContain("Do not reconstruct");
});

it("localizes the complete workspace limit notice", async () => {
  const text = "Your agents reached the daily question limit in Workspaces. Questions may pass to someone else.";
  expect(describeEventNotice(text)).toEqual({ kind: "notice", tone: "warning", summary: text });
  await appI18n.changeLanguage("zh-TW");
  expect(describeEventNotice(text).summary).toContain("工作區");
});

it.each([
  ["Your agents reached the daily start limit for one workspace goal. Queued work continues when room opens.", "每日工作启动上限", "每日工作啟動上限"],
  ["Your agents reached the daily question limit for one workspace goal. Questions may pass to someone else.", "每日问题数量上限", "每日問題數量上限"],
])("localizes the daily goal notice %s", async (text, simplified, traditional) => {
  await appI18n.changeLanguage("en");
  expect(describeEventNotice(text)).toEqual({ kind: "notice", tone: "warning", summary: text });
  await appI18n.changeLanguage("zh-CN");
  expect(describeEventNotice(text).summary).toContain(simplified);
  await appI18n.changeLanguage("zh-TW");
  expect(describeEventNotice(text).summary).toContain(traditional);
});

it("keeps the agent and workspace names on grouped confirmation notices", async () => {
  const text = "Review these agent settings in Workspaces. If you don’t have access, ask an organization administrator who is a member of the workspace to confirm.\natlas (Test)\nscout (Studio)";
  for (const [locale, word] of [["en", "administrator"], ["zh-CN", "管理员"], ["zh-TW", "管理員"]]) {
    await appI18n.changeLanguage(locale);
    const notice = describeEventNotice(text);
    expect(notice.summary).toContain(word);
    expect(notice.summary).toContain("atlas (Test)\nscout (Studio)");
  }
});

it.each([
  ["en", "Team [A] prepared this team."],
  ["zh-CN", "Team [A] 准备了这个团队方案。"],
  ["zh-TW", "Team [A] 準備了這個團隊方案。"],
])("keeps the registered app name literal in %s", async (language, expected) => {
  await appI18n.changeLanguage(language);
  expect(describeEventNotice("Team [A] prepared this team.").summary).toBe(expected);
});

it.each([
  ["en", "Follow agent setup in the workspace."],
  ["zh-CN", "在工作区查看智能体的设置进度。"],
  ["zh-TW", "在工作區查看代理程式的設定進度。"],
])("translates the agent setup event in %s", async (language, expected) => {
  await appI18n.changeLanguage(language);
  expect(describeEventNotice("Follow agent setup in the workspace.").summary).toBe(expected);
});
