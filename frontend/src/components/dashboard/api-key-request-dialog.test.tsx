import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { transitionAssistantIdentity } from "@/lib/assistant/identity";
import { ApiKeyRequestDialog } from "./api-key-request-dialog";

const { get, post } = vi.hoisted(() => ({ get: vi.fn(), post: vi.fn() }));
vi.mock("@/lib/api-client", () => ({ api: { get, post } }));

const review = {
  name: "Reports",
  predecessor_id: null,
  services: [],
  request_expires_at: "2030-01-01T00:00:00Z",
};
const issued = { full_key: "example-one-time-value", expires_at: "2030-03-01T00:00:00Z" };
const path = "/assistant/nyxagent/key-requests/request";

function openRequest() {
  const client = new QueryClient();
  const dismiss = vi.fn();
  render(
    <QueryClientProvider client={client}>
      <ApiKeyRequestDialog requestId="request" dismiss={dismiss} />
    </QueryClientProvider>,
  );
  return { client, dismiss };
}

describe("NyxBot key request", () => {
  beforeEach(() => {
    transitionAssistantIdentity("owner");
    get.mockReset().mockResolvedValue(review);
    post.mockReset().mockResolvedValue(issued);
  });
  afterEach(() => act(() => transitionAssistantIdentity(null)));

  it("only reads on open and sends one empty issue request from the button", async () => {
    const { client, dismiss } = openRequest();
    const button = await screen.findByRole("button", { name: "Create and show key" });
    expect(get).toHaveBeenCalledWith(path, expect.any(Object));
    expect(screen.getByText(/no service or machine access/)).toBeInTheDocument();
    expect(post).not.toHaveBeenCalled();
    fireEvent.click(button);
    fireEvent.click(button);
    await screen.findByText(issued.full_key);
    expect(post).toHaveBeenCalledExactlyOnceWith(path, {}, expect.any(Object));
    expect(client.getMutationCache().getAll()).toHaveLength(0);
    expect(JSON.stringify(client.getQueriesData({}))).not.toContain(issued.full_key);
    fireEvent.click(screen.getByRole("button", { name: "I have saved it" }));
    expect(screen.queryByText(issued.full_key)).toBeNull();
    expect(dismiss).toHaveBeenCalledOnce();
  });

  it("warns before replacement and never retries an uncertain result", async () => {
    get.mockResolvedValue({ ...review, predecessor_id: "old-key" });
    post.mockRejectedValue(new Error("private transport detail"));
    openRequest();
    const button = await screen.findByRole("button", { name: "Replace and show key" });
    expect(screen.getByText(/request for “Reports”/)).toBeVisible();
    expect(screen.queryByText(/old-key/)).toBeNull();
    expect(screen.getByText(/disables the old key immediately/)).toBeVisible();
    expect(post).not.toHaveBeenCalled();
    fireEvent.click(button);
    await screen.findByText(/Check your Agent Keys before trying again/);
    expect(screen.queryByText(/private transport detail/)).toBeNull();
    expect(screen.queryByRole("button", { name: "Replace and show key" })).toBeNull();
    expect(post).toHaveBeenCalledOnce();
  });

  it("shows the key name on the replacement reveal without exposing the predecessor ID", async () => {
    get.mockResolvedValue({ ...review, predecessor_id: "old-key" });
    openRequest();
    fireEvent.click(await screen.findByRole("button", { name: "Replace and show key" }));
    expect(await screen.findByText("Agent Key “Reports”")).toBeVisible();
    expect(screen.queryByText(/old-key/)).toBeNull();
  });

  it("reviews the exact operations and explains a read-only exclusion", async () => {
    const read = { name: "Mail", slug: "mail", all_operations: false, read_only: true,
      operations: ["List drafts"], has_known_operations: true };
    get.mockResolvedValue({ ...review, services: ["mail", "posts"], service_access: [
      read,
      { ...read, name: "Posts", slug: "posts", read_only: false, operations: ["Publish post"] },
      { ...read, name: "Archive", slug: "archive", has_known_operations: false, operations: [] },
    ] });
    openRequest();
    expect(await screen.findByText("Read only")).toBeVisible();
    expect(screen.getByText("Selected operations only")).toBeVisible();
    expect(screen.getByText("Publish post")).toBeVisible();
    expect(screen.getByText("No access")).toBeVisible();
    expect(screen.getByText(/Read-only access is unavailable/)).toBeVisible();
    fireEvent.click(screen.getAllByText("View operations (1)")[0]!);
    expect(screen.getByText("List drafts")).toBeVisible();
    expect(post).not.toHaveBeenCalled();
  });

  it("clears the secret on an account change", async () => {
    get.mockResolvedValueOnce({ ...review, services: ["reports"] }).mockRejectedValue(new Error());
    openRequest();
    fireEvent.click(await screen.findByRole("button", { name: "Create and show key" }));
    await screen.findByText(issued.full_key);
    act(() => transitionAssistantIdentity("other"));
    expect(screen.queryByText(issued.full_key)).toBeNull();
    await screen.findByText(/This request is unavailable/);
    expect(post).toHaveBeenCalledOnce();
  });

  it("discards late responses even after switching back to the same account", async () => {
    let finish!: (value: typeof issued) => void;
    post.mockReturnValue(new Promise<typeof issued>((resolve) => { finish = resolve; }));
    openRequest();
    fireEvent.click(await screen.findByRole("button", { name: "Create and show key" }));
    act(() => {
      transitionAssistantIdentity("other");
      transitionAssistantIdentity("owner");
    });
    await act(async () => finish(issued));
    await waitFor(() => expect(get).toHaveBeenCalledTimes(2));
    expect(screen.queryByText(issued.full_key)).toBeNull();
  });

  it("refuses malformed reviews without an issue button", async () => {
    get.mockResolvedValue({ name: "incomplete" });
    openRequest();
    await screen.findByText(/This request is unavailable/);
    expect(screen.queryByRole("button", { name: "Create and show key" })).toBeNull();
    expect(post).not.toHaveBeenCalled();
  });
});
