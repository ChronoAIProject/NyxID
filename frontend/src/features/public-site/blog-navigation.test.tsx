import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { createMemoryHistory, createRootRoute, createRoute, createRouter, Outlet, RouterProvider } from "@tanstack/react-router";
import { WebsitePage } from "../website-a/website-page";
import { publicRouter } from "./router";

vi.mock("@cms-blog-snapshot", () => ({ default: {
  schemaVersion: 1, websiteId: "website", revision: "b".repeat(64),
  articles: (["en", "zh"] as const).map((locale) => ({
    id: `article-${locale}`, slug: locale === "en" ? "approved-entry" : "approved-cn", locale,
    translationGroupId: "entry", title: locale === "en" ? "Approved entry" : "已审核文章",
    description: "An approved publication with a readable summary.", bodyMarkdown: "## Article body\n\nVerified editorial content.",
    publishedAt: "2026-12-04T01:00:00.000Z", updatedAt: "2026-12-04T02:00:00.000Z", author: { name: "Editor" },
    source: { releaseId: "release", revisionId: "revision", approvalId: "approval", contentDigest: "a".repeat(64) },
  })),
} }));

beforeEach(() => {
  vi.stubGlobal("matchMedia", () => ({ matches: true, addEventListener() {}, removeEventListener() {} }));
});
afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  window.history.replaceState({}, "", "/");
});

function applicationRouter(path: string) {
  const root = createRootRoute({ component: Outlet });
  const page = createRoute({ getParentRoute: () => root, path: "$", component: WebsitePage });
  return createRouter({ routeTree: root.addChildren([page]), history: createMemoryHistory({ initialEntries: [path] }) });
}

it.each(["/blog", "/blog/approved-entry", "/zh/blog/approved-cn"])(
  "shows the same approved content through app navigation and direct public entry: %s",
  async (path) => {
    const bodies: string[] = [];
    for (const router of [applicationRouter(path), publicRouter(path)]) {
      await router.load();
      const view = render(<RouterProvider router={router} />);
      await screen.findByRole("heading", { level: 1 });
      bodies.push(view.container.querySelector(".public-blog")!.innerHTML);
      if (path !== "/blog") expect(view.container.querySelector('#nav a[lang="zh-CN"]')?.getAttribute("href")).toBe("/zh/blog/approved-cn");
      cleanup();
    }
    expect(bodies[0]).toBe(bodies[1]);
  },
);
