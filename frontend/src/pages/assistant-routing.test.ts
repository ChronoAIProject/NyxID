import { describe, expect, it } from "vitest";
import { assistantChatSurface } from "@/lib/assistant/conversation-ids";
import { parseAssistantSearch } from "@/lib/assistant/search";
import { parseSkillGallerySearch } from "@/lib/assistant/skill-templates";

describe("assistantChatSurface", () => {
  it("routes flag-enabled drafts and direct ids through the Direct seam", () => {
    expect(
      assistantChatSurface({
        directEnabled: true,
        drafting: true,
        selectedConversationId: "nyxid-chat-existing",
      }),
    ).toBe("direct");
    expect(
      assistantChatSurface({
        directEnabled: true,
        drafting: false,
        selectedConversationId: "direct-local",
      }),
    ).toBe("direct");
  });

  it("opens guest threads in NyxAgent only when enabled", () => {
    const guest = {
      directEnabled: true,
      drafting: false,
      selectedConversationId: "org-guest-" + "a".repeat(32),
    };
    expect(assistantChatSurface({ ...guest, nyxagentEnabled: true })).toBe("nyxagent");
    expect(assistantChatSurface(guest)).toBe("unavailable");
  });

  it("leaves retired conversations and disabled chat unavailable", () => {
    expect(
      assistantChatSurface({
        directEnabled: true,
        drafting: false,
        selectedConversationId: "nyxid-chat-existing",
      }),
    ).toBe("unavailable");
    expect(
      assistantChatSurface({
        directEnabled: true,
        drafting: false,
        selectedConversationId: "chatc-legacy",
      }),
    ).toBe("unavailable");
    expect(
      assistantChatSurface({
        directEnabled: false,
        drafting: false,
      }),
    ).toBe("unavailable");
  });
});

describe("skill template links", () => {
  const skill = "research-paper-writing-rigor";

  it("accepts slug syntax without requiring catalog presence and ignores injected input", () => {
    expect(parseAssistantSearch({ skill, prompt: "untrusted prompt" })).toEqual({ skill });
    expect(parseAssistantSearch({ skill: "unknown" })).toEqual({ skill: "unknown" });
    expect(parseAssistantSearch({ skill: "../unsafe" })).toEqual({});
    expect(parseAssistantSearch({ skill: [skill, skill] })).toEqual({});
  });

  it.each(["c", "draft", "agent", "g", "machine", "card", "proposal", "details", "connection", "panel"])(
    "ignores a template when the %s selector is present",
    (key) => {
      expect(parseAssistantSearch({ skill, [key]: "somewhere-else" }).skill).toBeUndefined();
    },
  );

  it("allows a gallery overview hint on a persisted NyxBot conversation", () => {
    const c = "nyxa-" + "a".repeat(32);
    expect(parseAssistantSearch({ c, template: skill })).toEqual({ c, template: skill });
    expect(parseAssistantSearch({ c, template: "unknown" })).toEqual({ c, template: "unknown" });
    expect(parseAssistantSearch({ template: skill })).toEqual({});
  });

  it("retains only a syntactically valid gallery slug and a bounded invite code", () => {
    expect(parseSkillGallerySearch({ skill, code: "TEST-1234", return_to: "https://example.com" }))
      .toEqual({ skill, code: "TEST-1234" });
    expect(parseSkillGallerySearch({ skill: "unknown", code: "a".repeat(65) })).toEqual({ skill: "unknown" });
  });
});
