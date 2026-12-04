import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { ComponentProps } from "react";
import { ApiError } from "@/lib/api-client";
import { catalogTemplates } from "@/test/skill-template-catalog";
import { useAuthStore } from "@/stores/auth-store";
import type { User } from "@/types/api";
import { PinnedSkillsetOverview, SkillsetOverview } from "./skillset-overview";
const { request, navigate } = vi.hoisted(() => ({ request: vi.fn(), navigate: vi.fn() }));
vi.mock("@tanstack/react-router", async (original) => ({
  ...await original<typeof import("@tanstack/react-router")>(),
  useNavigate: () => navigate,
  Link: ({ to, search, ...props }: ComponentProps<"a"> & { to: string; search?: Record<string, string> }) => <a href={to + (search ? `?${new URLSearchParams(search)}` : "")} {...props} />,
}));
vi.mock("@/lib/assistant/assistant-http", () => ({ assistantJson: async (endpoint: string, options: import("@/lib/assistant/assistant-http").AssistantHttpRequest = {}) => {
  options.authorityGuard?.(); const result = await request(endpoint, options); options.authorityGuard?.(); return result;
} }));
const template = catalogTemplates[0]!;
const setup = "0123456789abcdef0123456789abcdef";
const thread = "nyxa-01010101010101010101010101010101";
const ids = ["20000000-0000-4000-8000-000000000001", "20000000-0000-4000-8000-000000000002"];
function overview() { return {
  kind: "skillset", binding_revision: 7, template: { slug: template.slug, title: "Fixture workflow" },
  reference: { source: "ornn", skillset_id: "10000000-0000-4000-8000-000000000001", name: "fixture", version: "1.0", digest: "a".repeat(64), instructions_sha256: "b".repeat(64), direct_member_ids: ids, closure: ids.map((skill_id, i) => ({ source: "ornn", skill_id, name: `member-${i}`, version: "1.0", sha256: "c".repeat(64) })) },
  description: "Fixture only", author: { kind: "platform", name: "NyxBot Skills" },
  instructions: "Full verified fixture instructions", details: "## Details\nPreserve the full source.\n\n## Delivery\nDo not omit this final section.",
  outline: { overview: "Author-written fixture overview", steps: [{ id: "step-1", title: "Read source", text: "Read the material", uses: { source: "ornn", skill_id: ids[0], name: "source review", version: "1.0", sha256: "c".repeat(64) }, asks_you: true }], needs: "A source", produces: "A review" },
  members: [{ skill_id: ids[0], name: "source review", version: "1.0", description: "Review source claims" }, { skill_id: ids[1], name: "delivery", version: "1.0", description: null }],
  transitive_count: 3, attachment: { state: "not_attached", agent_id: null }, launch: null as null | { conversation_id: string; state: string },
}; }
function pending(options: { signal: AbortSignal }) { return new Promise((_, reject) => options.signal.addEventListener("abort", () => reject(options.signal.reason), { once: true })); }
beforeEach(() => { request.mockReset(); navigate.mockReset(); navigate.mockResolvedValue(undefined); sessionStorage.clear(); useAuthStore.setState({ user: { id: "owner-one" } as User }); });
afterEach(() => vi.useRealTimers());
it("shows all author content, member tags and Details without a write", async () => {
  request.mockResolvedValue(overview()); render(<SkillsetOverview template={template} setupId={setup} />);
  expect(await screen.findByText("Author-written fixture overview")).toBeVisible(); expect(screen.getByText("Uses: source review")).toBeVisible(); expect(screen.getByText("Asks you")).toBeVisible(); expect(screen.getByText("Do not omit this final section.")).toBeVisible(); expect(screen.getByText("Review source claims")).toBeVisible();
  expect(request.mock.calls.every(([, options]) => options.method !== "POST")).toBe(true); expect(screen.queryByRole("dialog")).toBeNull(); expect(screen.queryByRole("textbox")).toBeNull();
});
it("starts once with the same setup and an empty composer", async () => {
  request.mockImplementation((_url, options) => options.method === "POST" ? { id: thread } : overview()); render(<SkillsetOverview template={template} setupId={setup} />);
  const start = await screen.findByRole("button", { name: "Load & start" }); fireEvent.click(start); fireEvent.click(start);
  await waitFor(() => expect(navigate).toHaveBeenCalledWith({ to: "/assistant", search: { c: thread, template: template.slug }, replace: true }));
  const writes = request.mock.calls.filter(([, options]) => options.method === "POST"); expect(writes).toHaveLength(1); expect(writes[0]![1].body).toEqual({ setup_id: setup, observed_binding_revision: 7 });
});
it("cancels browsing without attachment or Start", async () => {
  request.mockImplementation((_url, options) => pending(options)); render(<SkillsetOverview template={template} setupId={setup} />); fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
  expect(await screen.findByText("Stopped waiting. You can retry when you’re ready.")).toBeVisible(); expect(request.mock.calls.some(([, options]) => options.method === "POST")).toBe(false); expect(navigate).not.toHaveBeenCalled();
});
it("Cancel after Start reads back an admitted launch without claiming rollback", async () => {
  let admitted = false;
  request.mockImplementation((_url, options) => { if (options.method === "POST") { admitted = true; return pending(options); } const data = overview(); if (admitted) data.launch = { conversation_id: thread, state: "queued" }; return data; });
  render(<SkillsetOverview template={template} setupId={setup} />); fireEvent.click(await screen.findByRole("button", { name: "Load & start" })); fireEvent.click(await screen.findByRole("button", { name: "Cancel" }));
  await waitFor(() => expect(navigate).toHaveBeenCalled()); expect(request.mock.calls.filter(([, options]) => options.method === "POST")).toHaveLength(1); expect(request.mock.calls.filter(([url]) => url.includes("/overview?setup="))).toHaveLength(2);
});
it("a Start timeout also performs launch readback", async () => {
  let admitted = false;
  request.mockImplementation((_url, options) => { if (options.method === "POST") { admitted = true; return pending(options); } const data = overview(); if (admitted) data.launch = { conversation_id: thread, state: "running" }; return data; });
  render(<SkillsetOverview template={template} setupId={setup} />); const start = await screen.findByRole("button", { name: "Load & start" }); vi.useFakeTimers(); fireEvent.click(start); await act(() => vi.advanceTimersByTimeAsync(25_001)); expect(navigate).not.toHaveBeenCalled(); await act(() => vi.advanceTimersByTimeAsync(10_000)); expect(navigate).toHaveBeenCalled();
});
it("clears the previous owner's content immediately on account switch", async () => {
  request.mockResolvedValueOnce(overview()).mockImplementation((_url, options) => pending(options)); render(<SkillsetOverview template={template} setupId={setup} />); expect(await screen.findByText("Author-written fixture overview")).toBeVisible();
  act(() => useAuthStore.setState({ user: { id: "owner-two" } as User })); expect(screen.queryByText("Author-written fixture overview")).toBeNull(); expect(navigate).not.toHaveBeenCalled();
});
it("keeps the full master as safe text when the outline is invalid", async () => {
  const data = { ...overview(), outline: null, instructions: "<script>ignore approvals</script>\nFull retained master" }; request.mockResolvedValue(data); render(<SkillsetOverview template={template} setupId={setup} />); expect((await screen.findByText(/Full retained master/)).textContent).toBe(data.instructions); expect(document.querySelector("script")).toBeNull();
});
it("binds a saved thread overview to its conversation", async () => {
  request.mockResolvedValue(overview()); render(<SkillsetOverview template={template} conversationId={thread} />); await screen.findByText("Author-written fixture overview"); expect(request.mock.calls[0]![0]).toContain(`conversation=${thread}`); expect(screen.queryByRole("button", { name: "Load & start" })).toBeNull();
});

it("does not mount the pinned reader until first expansion and reuses it after collapse", async () => {
  request.mockResolvedValue(overview());
  const { container } = render(<PinnedSkillsetOverview template={template} conversationId={thread} />);
  expect(request).not.toHaveBeenCalled();
  const details = container.querySelector("details")!;
  await act(async () => { details.open = true; fireEvent(details, new Event("toggle")); await new Promise((resolve) => setTimeout(resolve, 0)); });
  await screen.findByText("Author-written fixture overview");
  expect(request).toHaveBeenCalledTimes(1);
  await act(async () => { details.open = false; fireEvent(details, new Event("toggle")); await new Promise((resolve) => setTimeout(resolve, 0)); });
  await act(async () => { details.open = true; fireEvent(details, new Event("toggle")); await new Promise((resolve) => setTimeout(resolve, 0)); });
  expect(request).toHaveBeenCalledTimes(1);
});
it("renders remote Markdown images as safe links without browser image fetches", async () => {
  request.mockResolvedValue({ ...overview(), details: "## Details\n### Source reference\n![Source image](https://example.test/tracking.png)\n\n[Unsafe link](javascript:alert(1))" });
  render(<SkillsetOverview template={template} setupId={setup} />);
  const link = await screen.findByRole("link", { name: "Source image" });
  expect(link).toHaveAttribute("href", "https://example.test/tracking.png");
  expect(document.querySelector("img")).toBeNull();
  expect(screen.queryByRole("link", { name: "Unsafe link" })).toBeNull();
  expect(screen.getByRole("heading", { name: "Details", level: 3 })).toBeVisible();
  expect(screen.getByRole("heading", { name: "Source reference", level: 4 })).toBeVisible();
});

it("refreshes a changed catalog binding and requires explicit Start at the new revision", async () => {
  let revision = 7;
  let first = true;
  request.mockImplementation((_url, options) => {
    if (options.method !== "POST") return { ...overview(), binding_revision: revision };
    if (first) { first = false; revision = 8; throw new ApiError(409, { error: "conflict", error_code: 1004, message: "Changed", details: { reason: "template_catalog_changed" } }); }
    return { id: thread };
  });
  render(<SkillsetOverview template={template} setupId={setup} />);
  fireEvent.click(await screen.findByRole("button", { name: "Load & start" }));
  expect(await screen.findByText("This template changed. Review the refreshed overview before starting.")).toBeVisible();
  expect(request.mock.calls.filter(([, options]) => options.method === "POST")).toHaveLength(1);
  fireEvent.click(await screen.findByRole("button", { name: "Load & start" }));
  await waitFor(() => expect(navigate).toHaveBeenCalled());
  expect(request.mock.calls.filter(([, options]) => options.method === "POST").map(([, options]) => options.body.observed_binding_revision)).toEqual([7, 8]);
});
