import { render, screen, within } from "@testing-library/react";
import type { ComponentProps } from "react";
import { beforeEach, expect, it, vi } from "vitest";
import { FEATURE_FLAG } from "@/lib/feature-flags";
import { catalogTemplates } from "@/test/skill-template-catalog";
import { AssistantLearnPage } from "./assistant-learn";
const { useFeature } = vi.hoisted(() => ({ useFeature: vi.fn<(flag: string) => boolean>() }));
vi.mock("@tanstack/react-router", async (original) => ({
  ...await original<typeof import("@tanstack/react-router")>(),
  Link: ({ to, search, ...rest }: ComponentProps<"a"> & { to: string; search?: Record<string, string | boolean> }) => <a href={to + (search ? `?${new URLSearchParams(Object.entries(search).map(([key, value]) => [key, String(value)]))}` : "")} {...rest} />,
}));
vi.mock("@/hooks/use-skill-templates", () => ({ useSkillTemplates: () => ({ data: catalogTemplates, isPending: false, isError: false }) }));
vi.mock("@/hooks/use-feature-flag", () => ({ useFeature }));
beforeEach(() => { useFeature.mockImplementation((flag) => flag === FEATURE_FLAG.NYXAGENT_ENGINE); });
it("shows only the current database catalog tasks and categories", () => {
  render(<AssistantLearnPage />);
  const browse = within(screen.getByRole("region", { name: "Browse by task" }));
  expect(browse.getAllByRole("link", { name: "Try this" })).toHaveLength(2);
  for (const category of ["Research", "Operations"]) expect(browse.getByRole("region", { name: category })).toBeVisible();
  expect(browse.getByText("Export")).toBeVisible();
});
it("links every task directly to the common workspace overview with no modal or starter", () => {
  render(<AssistantLearnPage />);
  for (const template of catalogTemplates) {
    const heading = screen.getAllByRole("heading", { name: template.title() }).at(-1)!;
    const card = heading.closest("li")!;
    expect(within(card).getByRole("link", { name: "Try this" })).toHaveAttribute("href", `/assistant?skill=${template.slug}&from=learn`);
  }
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(screen.queryByRole("textbox")).toBeNull();
});
it("retains the workspace tour and setup guides", () => {
  render(<AssistantLearnPage />);
  expect(screen.getByRole("link", { name: /Workspace tour/ })).toHaveAttribute("href", "/assistant?tour=true");
  expect(screen.getByRole("link", { name: /Usage guides/ })).toHaveAttribute("href", "/docs");
});
it("keeps the guides available without fetching private templates when the engine is disabled", () => {
  useFeature.mockReturnValue(false); render(<AssistantLearnPage />);
  expect(screen.queryAllByRole("link", { name: "Try this" })).toHaveLength(0);
  expect(screen.queryByRole("link", { name: /Workspace tour/ })).toBeNull();
});
