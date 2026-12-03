import type { ReactNode } from "react";
import { fireEvent, render, screen, within } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import type { SkillTemplate } from "@/lib/assistant/skill-templates";
import { catalogTemplates } from "@/test/skill-template-catalog";
import { SkillTemplateAuthLayout } from "./skill-template-preview";
const query = vi.hoisted(() => ({ data: undefined as undefined | import("@/lib/assistant/skill-templates").SkillTemplate[], isPending: true, isError: false }));
vi.mock("@/hooks/use-skill-templates", () => ({ usePublicSkillTemplates: () => query }));
vi.mock("@/hooks/use-theme", () => ({ useApplyTheme: () => undefined, useResolvedTheme: () => "light" }));
vi.mock("@tanstack/react-router", () => ({
  useNavigate: () => vi.fn(), useRouter: () => ({ state: { location: { state: {} } } }),
  Link: ({ to, children }: { to: string; children: ReactNode }) => <a href={to}>{children}</a>,
}));
it("promises review before Start for a skillset", () => {
  const template = { ...catalogTemplates[0]!, kind: "skillset" } as SkillTemplate;
  render(<SkillTemplateAuthLayout slug={template.slug} template={template}>Authentication controls</SkillTemplateAuthLayout>);
  expect(within(screen.getByRole("dialog")).getByText("Sign in to review this workflow in a private NyxBot chat. Nothing is added until you start it.")).toBeVisible();
  expect(screen.queryByText("Continuing adds this skill to your personal NyxBot and starts it in a private chat.")).toBeNull();
});
it("retains the supported legacy skill authentication promise", () => {
  render(<SkillTemplateAuthLayout slug={catalogTemplates[0]!.slug} template={catalogTemplates[0]!}>Authentication controls</SkillTemplateAuthLayout>);
  expect(within(screen.getByRole("dialog")).getByText("Continuing adds this skill to your personal NyxBot and starts it in a private chat.")).toBeVisible();
});

it("keeps the authentication modal and typed form values while catalog metadata loads or disappears", () => {
  query.data = undefined; query.isPending = true; query.isError = false;
  const view = <SkillTemplateAuthLayout slug="new-catalog-task"><input aria-label="Auth field" defaultValue="" /></SkillTemplateAuthLayout>;
  const { rerender } = render(view);
  const input = screen.getByRole("textbox", { name: "Auth field" });
  fireEvent.change(input, { target: { value: "Retained input" } });
  expect(screen.getByRole("dialog")).toBeVisible();
  expect(within(screen.getByRole("dialog")).getByText("Loading templates…")).toBeVisible();
  query.isPending = false; query.isError = true;
  rerender(<SkillTemplateAuthLayout slug="new-catalog-task"><input aria-label="Auth field" defaultValue="" /></SkillTemplateAuthLayout>);
  expect(screen.getByRole("dialog")).toBeVisible();
  expect(screen.getByRole("textbox", { name: "Auth field" })).toBe(input);
  expect(input).toHaveValue("Retained input");
  expect(within(screen.getByRole("dialog")).getByRole("alert")).toHaveTextContent("Templates are unavailable right now");
});
