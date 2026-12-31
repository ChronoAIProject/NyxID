import { cleanup, render, screen, within } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { appI18n } from "@/i18n";
import { NewChatEmptyState } from "./new-chat-empty-state";

const channels = [{ platform: "telegram", name: "Telegram" }, { platform: "slack", name: "Slack" }];

afterEach(async () => { cleanup(); await appI18n.changeLanguage("en"); });

it("names the connected channels after the way to write, as text and not as controls", () => {
  render(<NewChatEmptyState name="NyxBot" channels={channels} onWrite={vi.fn()} />);
  const list = screen.getByRole("list", { name: "Connected channels" });
  expect(within(list).getAllByRole("listitem").map((item) => item.textContent)).toEqual(["Telegram", "Slack"]);
  expect([...list.querySelectorAll("[data-channel-platform]")].map((glyph) => [glyph.getAttribute("data-channel-platform"), glyph.getAttribute("aria-hidden")]))
    .toEqual([["telegram", "true"], ["slack", "true"]]);
  expect(screen.getAllByRole("button")).toEqual([screen.getByRole("button", { name: "Write a message" })]);
  expect(screen.queryByRole("link")).toBeNull();
  expect(screen.getByRole("button").compareDocumentPosition(list)).toBe(Node.DOCUMENT_POSITION_FOLLOWING);
});

it("leaves the row out without channels and where nobody can write", () => {
  const { rerender } = render(<NewChatEmptyState name="NyxBot" onWrite={vi.fn()} />);
  expect(screen.queryByText("Connected channels")).toBeNull();
  rerender(<NewChatEmptyState name="NyxBot" channels={channels} />);
  expect(screen.queryByText("Connected channels")).toBeNull();
  expect(screen.queryByRole("list")).toBeNull();
});

it.each([["zh-CN", "已连接的频道"], ["zh-TW", "已連結的頻道"]])("labels the row in %s", async (language, label) => {
  await appI18n.changeLanguage(language);
  render(<NewChatEmptyState name="NyxBot" channels={channels} onWrite={vi.fn()} />);
  expect(screen.getByRole("list", { name: label })).toBeVisible();
});
