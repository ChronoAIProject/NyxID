import { render, screen, cleanup, waitFor } from "@testing-library/react";
import { renderToString } from "react-dom/server";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { catalogCards } from "@/test/skill-template-catalog";
import { HomeTemplates } from "./nyx-home-templates";

const state = vi.hoisted(() => ({ language: "en", search: "", templates: { appOrigin: "https://app.example", apiOrigin: "https://api.example" } as null | { appOrigin: string; apiOrigin: string } }));
vi.mock("../website-context", () => ({ useWebsite: () => ({ language: state.language, siteHref: (path: string) => path + state.search }) }));
vi.mock("../release-config", () => ({ websiteRelease: { get templates() { return state.templates; } } }));
beforeEach(() => { vi.stubGlobal("fetch", vi.fn().mockResolvedValue(new Response(JSON.stringify(catalogCards)))); });
afterEach(() => { cleanup(); vi.unstubAllGlobals(); state.language = "en"; state.search = ""; state.templates = { appOrigin: "https://app.example", apiOrigin: "https://api.example" }; });

describe("public template catalog and handoff", () => {
  it("prerenders no cards and performs no catalog read before hydration", () => {
    const html = renderToString(<HomeTemplates />);
    expect(html).not.toContain("data-template=");
    expect(html).not.toContain(catalogCards[0]!.locales.en!.title);
    expect(fetch).not.toHaveBeenCalled();
  });
  it("uses only configured origins and forwards only the slug and bounded invitation", async () => {
    state.search = "?code=INVITE-42&token=secret&return_to=https%3A%2F%2Fexample.com&utm_source=landing";
    render(<HomeTemplates />);
    const links = await screen.findAllByRole("link");
    expect(links).toHaveLength(catalogCards.length);
    expect(fetch).toHaveBeenCalledWith("https://api.example/api/v1/public/skill-templates", expect.objectContaining({ credentials: "omit", redirect: "error", headers: { Accept: "application/json" } }));
    for (const link of links) {
      const target = new URL(link.getAttribute("href")!);
      expect(target.origin).toBe("https://app.example");
      expect(target.pathname).toBe("/testing/welcome");
      expect([...target.searchParams.keys()].sort()).toEqual(["code", "skill"]);
      expect(target.searchParams.get("code")).toBe("INVITE-42");
    }
  });
  it("uses current Chinese catalog text, falls back to English and omits an oversized invitation", async () => {
    state.language = "zh"; state.search = `?code=${"x".repeat(65)}`;
    render(<HomeTemplates />);
    expect(await screen.findByRole("heading", { name: "合成研究任务" })).toBeVisible();
    expect(screen.getByRole("heading", { name: "Fixture operations task" })).toBeVisible();
    for (const link of screen.getAllByRole("link")) expect(new URL(link.getAttribute("href")!).searchParams.has("code")).toBe(false);
  });
  it.each([[], { error: "unavailable" }])("hides empty or failed catalog results", async (body) => {
    vi.mocked(fetch).mockResolvedValue(new Response(JSON.stringify(body), { status: Array.isArray(body) ? 200 : 503 }));
    render(<HomeTemplates />);
    await waitFor(() => expect(fetch).toHaveBeenCalledTimes(1));
    expect(screen.queryByRole("region", { name: "Try a NyxBot template." })).toBeNull();
    expect(screen.queryByRole("link")).toBeNull();
  });
  it("keeps the section hidden when no origins are configured", () => {
    state.templates = null; render(<HomeTemplates />); expect(fetch).not.toHaveBeenCalled(); expect(screen.queryByRole("link")).toBeNull();
  });
});
