import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { useAuthStore } from "@/stores/auth-store";
import type { User } from "@/types/api";
import { PluginsView } from "./plugins-view";

vi.mock("@tanstack/react-router", () => ({
  Link: ({ children, to }: { children: React.ReactNode; to: string }) => <a href={to}>{children}</a>,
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
  let custom: { id: string; label: string; credential_type: string } | undefined;
  vi.stubGlobal("fetch", vi.fn(async (url: string, init?: RequestInit) => {
    const { pathname, search, searchParams } = new URL(url, "http://localhost");
    if (pathname === "/api/v1/assistant/nyxagent/platform-models") {
      return Response.json({ models: [], next_after: null, own_key_providers: [
        { slug: null, name: "", protocol: null, connections: [] },
      ] });
    }
    if (pathname === "/api/v1/assistant/nyxagent/own-models/custom-id" && init?.method === "PUT") {
      return new Response(null, { status: 204 });
    }
    if (pathname === "/api/v1/keys") {
      if (init?.method === "POST") {
        custom = { id: "custom-id", label: JSON.parse(String(init.body)).label, credential_type: "none" };
        return Response.json(custom);
      }
      const keys = connected.map((slug) => ({
        id: slug, label: slug, credential_type: "api_key", catalog_service_slug: slug,
      }));
      return Response.json({ keys: custom ? [...keys, custom] : keys });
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

it("adds a custom model endpoint from the keyboard and stays in Plugins after saving", async () => {
  useAuthStore.setState(({ user }) => ({
    user: { ...user!, capabilities: { enabled_features: ["assistant:own-model-keys", "inference:platform-models"] } },
  }));
  const user = userEvent.setup();
  const location = window.location.href;
  openPlugins();
  const opener = await screen.findByRole("button", { name: "Add a model connection" });
  await user.click(opener);
  const panel = screen.getByRole("dialog");
  expect(panel.querySelector('a[href^="/keys"]')).toBeNull();
  const custom = within(panel).getByRole("button", { name: "Custom OpenAI-compatible endpoint" });
  expect(custom).toHaveAccessibleDescription(/Any service that works like OpenAI/);
  custom.focus();
  await user.keyboard("{Enter}");
  // The form loads on demand, and a busy machine can need more than the usual second.
  const url = await screen.findByLabelText("Base URL", {}, { timeout: 10_000 });
  expect(url).toHaveFocus();
  await user.type(url, "https://models.example.com/v1");
  await user.click(screen.getByLabelText("No key required"));
  await user.type(screen.getByLabelText(/Model IDs/), "model-a, model-b");
  await user.click(screen.getByRole("button", { name: "Save models" }));
  await waitFor(() => expect(opener).toHaveFocus());
  expect(screen.queryByRole("dialog")).toBeNull();
  const saved = within(screen.getByRole("region", { name: "Connected" }));
  expect(await saved.findByRole("button", { name: "Manage models.example.com" })).toBeVisible();
  expect(window.location.href).toBe(location);
  const writes = vi.mocked(fetch).mock.calls.flatMap(([url, init]) =>
    init?.body ? [[init.method, new URL(String(url), location).pathname, JSON.parse(String(init.body))]] : [],
  );
  expect(writes).toEqual([
    ["POST", "/api/v1/keys", expect.objectContaining({ endpoint_url: "https://models.example.com/v1", label: "models.example.com", auth_method: "none" })],
    ["PUT", "/api/v1/assistant/nyxagent/own-models/custom-id", expect.objectContaining({ protocol: "openai_completions", models: ["model-a", "model-b"] })],
  ]);
}, 20_000);

it("returns focus to the custom row on Escape when personal models are unavailable", async () => {
  const user = userEvent.setup();
  openPlugins();
  const opener = await screen.findByRole("button", { name: "Add a model connection" });
  await user.click(opener);
  const custom = screen.getByRole("button", { name: "Custom OpenAI-compatible endpoint" });
  await user.click(custom);
  expect(await screen.findByRole("alert")).toHaveTextContent("Custom model endpoints are unavailable for this account.");
  expect(screen.queryByLabelText("Base URL")).toBeNull();
  await user.keyboard("{Escape}");
  await waitFor(() => expect(custom).toHaveFocus());
  await user.keyboard("{Escape}");
  await waitFor(() => expect(opener).toHaveFocus());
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
