import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, expect, it, vi } from "vitest";
import { WorkspaceReviews } from "./workspace-reviews";
import { workspaceLimitNotice } from "@/lib/assistant/nyxbot-labels";
import { Capacity } from "./workspace-capacity";

const api = vi.hoisted(() => ({ enabled: true, get: vi.fn(), write: vi.fn() }));
vi.mock("@/hooks/use-feature-flag", () => ({ useFeature: () => api.enabled }));
vi.mock("@/stores/auth-store", () => ({ useAuthStore: () => "editor" }));
vi.mock("@/lib/assistant/assistant-http", () => ({ assistantJson: api.get, assistantHttp: api.write }));

const row = { id: "request", workspace_name: "Design", item_title: "Publish draft", workspace_id: "studio", item: "post", agent: "atlas", agent_id: "agent", organization_id: "company" };
const card = { ...row, version: "reviewed", summary: "Publish", request: '{"name":"post","arguments":{"text":"<script>test</script>","id":9007199254740993}}'  };
function mount() {
  render(<QueryClientProvider client={new QueryClient()}><WorkspaceReviews /></QueryClientProvider>);
  return userEvent.setup();
}
afterEach(() => { cleanup(); api.enabled = true; vi.resetAllMocks(); });

it("does not read or show company requests with the feature off", () => {
  api.enabled = false;
  mount();
  expect(api.get).not.toHaveBeenCalled();
  expect(screen.queryByText("Workspace approvals")).toBeNull();
});

it("requires the full request and sends only the reviewed version and decision", async () => {
  api.get.mockResolvedValueOnce({ items: [row] }).mockResolvedValueOnce(card).mockResolvedValue({ items: [] });
  const user = mount();
  await user.click(await screen.findByText("Review full request"));
  expect(await screen.findByText(/<script>test/)).not.toBeVisible();
  await user.click(screen.getByText("Details"));
  expect(screen.getByText(/<script>test/)).toBeVisible();
  expect(screen.getByText(/9007199254740993/)).toBeVisible();
  await user.click(screen.getByText("Allow"));
  await waitFor(() => expect(api.write).toHaveBeenCalledWith("/assistant/nyxagent/workspaces/reviews/request",
    expect.objectContaining({ body: { version: "reviewed", allow: true }, reportErrors: false })));
  expect(await screen.findByText("Request approved")).toBeVisible();
});

it("never offers a blind decision when the request has changed", async () => {
  api.get.mockResolvedValueOnce({ items: [row] }).mockResolvedValueOnce({ ...card, item: "other" });
  const user = mount();
  await user.click(await screen.findByText("Review full request"));
  expect(await screen.findByText("Refresh")).toBeVisible();
  expect(screen.queryByText("Allow")).toBeNull();
});

it("refuses a missing or incomplete operation", async () => {
  api.get.mockResolvedValueOnce({ items: [row] }).mockResolvedValueOnce({ ...card, request: '{"name":"post"}' });
  const user = mount();
  await user.click(await screen.findByText("Review full request"));
  expect(await screen.findByText("Refresh")).toBeVisible();
  expect(screen.queryByText("Allow")).toBeNull();
});

it("distinguishes funding and the current reviewer's action from an approval wait", () => {
  render(<><Capacity wait={{ work: "question", reason: "organization_credit", organization: "Studio" }}/>
    <Capacity wait={{ work: "start", reason: "approval" }}/><Capacity wait={{ work: "start", reason: "review" }}/></>);
  expect(screen.getByText("Studio · The organization’s credit or billing setup needs attention.")).toBeVisible();
  expect(screen.getByText("Waiting for approval")).toBeVisible();
  expect(screen.getByText(/Waiting for you/)).toBeVisible();
});

it.each([
  ["add_credits", "add credits", "Add credits to the organization’s wallet."],
  ["wallet_suspended", "wallet is suspended", "The organization’s wallet is suspended."],
  ["payment_review", "payment review", "An organization payment is under review."],
  ["billing_setup", "set up billing", "Organization billing is not set up."],
] as const)("explains %s on the item and in the administrator notice", (funding, text, notice) => {
  render(<Capacity wait={{ work: "start", reason: "organization_credit", organization: "Studio", funding }}/>);
  expect(screen.getByText(/Studio/)).toHaveTextContent(text);
  const message = "Workspace work is waiting. " + notice;
  expect(workspaceLimitNotice(message)).toBe(message);
});

it("keeps checked requests accessible by name when another workspace cannot be read", async () => {
  api.get.mockResolvedValueOnce({ items: [row], partial: true });
  mount();
  expect(await screen.findByText("atlas · Design · Publish draft")).toBeVisible();
  expect(screen.getByText(/Some workspace requests/)).toBeVisible();
  expect(screen.getByText("Review full request")).toBeEnabled();
  expect(screen.queryByText(/studio/)).toBeNull();
});

it("skips an empty page without showing an empty approvals box", async () => {
  api.get.mockResolvedValueOnce({ items: [], next: "next" }).mockResolvedValueOnce({ items: [] });
  mount();
  await waitFor(() => expect(api.get).toHaveBeenCalledTimes(2));
  expect(screen.queryByText("Workspace approvals")).toBeNull();
});

it("explains confirmation and temporary billing delays separately", () => {
  render(<><Capacity wait={{ work: "question", reason: "provider_retry" }} />
    <Capacity wait={{ work: "start", reason: "organization_wait" }} />
    <Capacity wait={{ work: "start", reason: "needs_confirmation" }} /></>);
  expect(screen.getByText("Waiting for the organization agent to be available.")).toBeVisible();
  expect(screen.getByText(/automatically/)).toBeVisible();
  expect(screen.getByText(/administrator needs to confirm/)).toBeVisible();
});

it("qualifies workspace review cards with the visible organization name", async () => {
  api.get.mockResolvedValueOnce({ items: [{ ...row, belongs_to: "North" }] }).mockResolvedValueOnce({ ...card, belongs_to: "North" });
  const user = mount();
  await user.click(await screen.findByText("Review full request"));
  expect(await screen.findByText("atlas of North")).toBeVisible();
  expect(screen.getByText("atlas of North · Design · Publish draft")).toBeVisible();
});
