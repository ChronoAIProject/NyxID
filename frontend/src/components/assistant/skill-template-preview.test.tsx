import type { ReactNode } from "react";
import { render, screen, within } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { SKILL_TEMPLATES, type SkillTemplate } from "@/lib/assistant/skill-templates";
import { SkillTemplateAuthLayout } from "./skill-template-preview";
vi.mock("@/hooks/use-theme", () => ({ useApplyTheme: () => undefined, useResolvedTheme: () => "light" }));
vi.mock("@tanstack/react-router", () => ({
  useNavigate: () => vi.fn(), useRouter: () => ({ state: { location: { state: {} } } }),
  Link: ({ to, children }: { to: string; children: ReactNode }) => <a href={to}>{children}</a>,
}));
it("promises review before Start for a skillset", () => {
  const template = { ...SKILL_TEMPLATES[0], kind: "skillset" } as SkillTemplate;
  render(<SkillTemplateAuthLayout template={template}>Authentication controls</SkillTemplateAuthLayout>);
  expect(within(screen.getByRole("dialog")).getByText("Sign in to review this workflow in a private NyxBot chat. Nothing is added until you start it.")).toBeVisible();
  expect(screen.queryByText("Continuing adds this skill to your personal NyxBot and starts it in a private chat.")).toBeNull();
});
it("retains the supported legacy skill authentication promise", () => {
  render(<SkillTemplateAuthLayout template={SKILL_TEMPLATES[0]}>Authentication controls</SkillTemplateAuthLayout>);
  expect(within(screen.getByRole("dialog")).getByText("Continuing adds this skill to your personal NyxBot and starts it in a private chat.")).toBeVisible();
});
