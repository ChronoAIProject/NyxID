import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { useAuthStore } from "@/stores/auth-store";
import type { User } from "@/types/api";
import { PluginsView } from "./plugins-view";

vi.mock("@tanstack/react-router", () => ({
  Link: ({ children }: { children: React.ReactNode }) => <a>{children}</a>,
}));

let connected: string[];
let requests: string[];
let intersect: () => void;
let pending: AbortSignal | undefined;

const app = (slug: string) => ({
  slug, name: slug, service_type: "http", requires_credential: true, description: "App",
});
const first = Array.from({ length: 24 }, (_, index) => app(`App${index}`));

beforeEach(() => {
  useAuthStore.setState({ user: { id: "owner" } as User });
  connected = ["Saved"];
  pending = undefined;
  requests = [];
  vi.stubGlobal("IntersectionObserver", class {
    constructor(callback: (entries: { isIntersecting: boolean }[]) => void) {
      intersect = () => callback([{ isIntersecting: true }]);
    }
    observe() {}
    disconnect() {}
  });
  vi.stubGlobal("fetch", vi.fn(async (url: string, init?: RequestInit) => {
    const { pathname, search, searchParams } = new URL(url, "http://localhost");
    if (pathname === "/api/v1/keys") {
      return Response.json({ keys: connected.map((slug) => ({
        id: slug, label: slug, credential_type: "api_key", catalog_service_slug: slug,
      })) });
    }
    requests.push(search);
    if (searchParams.has("slugs")) return Response.json({ entries: connected.map(app) });
    if (searchParams.has("models_only")) return Response.json({ entries: [app("chrono-llm")] });
    if (searchParams.get("q") === "legacy") return Response.json({ entries: [...first, app("Legacy")] });
    if (searchParams.get("q") === "slow") {
      pending = init?.signal ?? undefined;
      return new Promise<Response>((_, reject) => {
        pending?.addEventListener("abort", () => reject(new DOMException("Cancelled", "AbortError")));
      });
    }
    if (searchParams.has("q")) return Response.json({ entries: [app("Server result")] });
    if (searchParams.has("cursor")) return Response.json({ entries: [app("Saved"), app("Last")] });
    return Response.json({ entries: first, next_cursor: "opaque" });
  }));
});

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  useAuthStore.setState({ user: null });
});

function openPlugins() {
  render(
    <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false, gcTime: 0 } } })}>
      <PluginsView />
    </QueryClientProvider>,
  );
}

it("loads 24 solid cards, walks the cursor and excludes connected apps on later pages", async () => {
  openPlugins();
  await screen.findByRole("button", { name: "Show more" });
  expect(screen.getAllByRole("article")).toHaveLength(24);
  for (const card of document.querySelectorAll("[data-plugin-card]")) {
    expect(card.outerHTML).not.toContain("backdrop-blur");
  }
  await waitFor(() => expect(requests).toContain("?slugs=Saved"));
  expect(requests).toContain("?limit=24");
  expect(requests).not.toContain("");
  expect(requests).not.toContain("?models_only=true");
  act(() => intersect());
  expect(await screen.findByText("Last")).toBeVisible();
  expect(requests).toContain("?limit=24&cursor=opaque");
  expect(screen.queryByRole("button", { name: "Connect Saved" })).toBeNull();
  expect(screen.getByText("End of results")).toBeVisible();
  fireEvent.click(screen.getByRole("button", { name: "Add a model connection" }));
  expect(await screen.findByText("chrono-llm")).toBeVisible();
  expect(requests).toContain("?models_only=true");
});

it("keeps a sentinel when an entire page is connected", async () => {
  connected = first.map((entry) => entry.slug);
  openPlugins();
  await screen.findByRole("button", { name: "Show more" });
  expect(screen.queryAllByRole("article")).toHaveLength(0);
  act(() => intersect());
  expect(await screen.findByText("Last")).toBeVisible();
});

it("filters an oversized response from a replica that ignores q and limit", async () => {
  openPlugins();
  await screen.findByRole("button", { name: "Show more" });
  fireEvent.change(screen.getByRole("searchbox"), { target: { value: "legacy" } });
  expect(await screen.findByText("Legacy")).toBeVisible();
  expect(screen.getAllByRole("article")).toHaveLength(1);
});

it("debounces searches, aborts stale requests and restarts at the first server page", async () => {
  openPlugins();
  await screen.findByRole("button", { name: "Show more" });
  act(() => intersect());
  await screen.findByText("Last");
  const input = screen.getByRole("searchbox");
  fireEvent.change(input, { target: { value: "s" } });
  fireEvent.change(input, { target: { value: "slow" } });
  await waitFor(() => expect(pending).toBeDefined());
  fireEvent.change(input, { target: { value: "  other  " } });
  expect(await screen.findByText("Server result")).toBeVisible();
  expect(pending?.aborted).toBe(true);
  expect(requests.filter((url) => url.includes("q="))).toEqual(["?limit=24&q=slow", "?limit=24&q=other"]);
  expect(screen.queryByText("Last")).toBeNull();
  expect(screen.getByRole("button", { name: "Manage Saved" })).toBeVisible();
});
