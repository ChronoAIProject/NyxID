import { render, screen, cleanup } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import packages from "../../../../../shared/nyxbot-skill-templates.json";
import { HomeTemplates } from "./nyx-home-templates";

const state = vi.hoisted(() => ({ language: "en", search: "" }));
vi.mock("../website-context", () => ({
  useWebsite: () => ({
    language: state.language,
    siteHref: (path: string) => path + state.search,
  }),
}));
afterEach(() => { cleanup(); state.language = "en"; state.search = ""; });

describe("public template handoff", () => {
  it("offers the complete curated catalog on staging without transferring unrelated auth/query state", () => {
    state.search = "?code=INVITE-42&token=secret&return_to=https%3A%2F%2Fexample.com&utm_source=landing";
    render(<HomeTemplates />);
    const links = screen.getAllByRole("link");
    expect(links).toHaveLength(Object.keys(packages).length);
    expect(links.map((link) => new URL(link.getAttribute("href")!).searchParams.get("skill")).sort()).toEqual(Object.keys(packages).sort());
    for (const link of links) {
      const target = new URL(link.getAttribute("href")!);
      expect(target.origin).toBe("https://staging.nyxid.ai");
      expect(target.pathname).toBe("/testing/welcome");
      expect([...target.searchParams.keys()].sort()).toEqual(["code", "skill"]);
      expect(target.searchParams.get("code")).toBe("INVITE-42");
    }
  });

  it("uses Chinese public copy and omits an oversized invitation", () => {
    state.language = "zh";
    state.search = `?code=${"x".repeat(65)}`;
    render(<HomeTemplates />);
    expect(screen.getByRole("heading", { name: "试试 NyxBot 任务模板。" })).toBeTruthy();
    expect(screen.getByRole("heading", { name: "核查研究论断" })).toBeTruthy();
    for (const link of screen.getAllByRole("link")) {
      expect(new URL(link.getAttribute("href")!).searchParams.has("code")).toBe(false);
    }
  });
});
