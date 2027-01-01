import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import {
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import { beforeEach, expect, it, vi } from "vitest";
import { claim, draft } from "@/test/credit-offers";
import { CreditOffers } from "./credit-offers";

const api = vi.hoisted(() => ({ get: vi.fn(), post: vi.fn(), patch: vi.fn() }));
vi.mock("@/lib/api-client", async () => ({
  api,
  ApiError: (await import("@/lib/api-error")).ApiError,
}));
const root = "/admin/credits/offers";

function open() {
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false } },
  });
  render(
    <QueryClientProvider client={client}>
      <CreditOffers services={[]} servicesUnavailable={false} />
    </QueryClientProvider>,
  );
}

const button = (name: string) => screen.findByRole("button", { name });
const enter = (name: string, value: string) =>
  fireEvent.change(screen.getByLabelText(name), { target: { value } });
beforeEach(() => {
  vi.resetAllMocks();
  api.get.mockResolvedValue({ items: [draft], next: null });
});

it("previews the exact maximum and reuses the same creation request after a lost response", async () => {
  api.post.mockRejectedValueOnce(new Error()).mockResolvedValueOnce(draft);
  open();
  fireEvent.click(await button("Create offer"));
  enter("Title", "  Welcome credits  ");
  enter("Credits per claim", draft.amount);
  enter("Maximum claims", String(draft.max_claims));
  enter("Starts", "2098-01-01T10:00");
  enter("Ends", "2098-01-02T10:00");
  expect(
    within(screen.getByRole("dialog")).getByText(/2\.000000000002 credits/),
  ).toBeVisible();
  const submit = await button("Save draft");
  await waitFor(() => expect(submit).toBeEnabled());
  fireEvent.click(submit);
  await waitFor(() => expect(api.post).toHaveBeenCalledOnce());
  await waitFor(() => expect(submit).toBeEnabled());
  fireEvent.click(submit);
  await waitFor(() => expect(api.post).toHaveBeenCalledTimes(2));
  const [url, body] = api.post.mock.calls[0]!;
  expect(url).toBe(root);
  expect(body).toMatchObject({
    title: draft.title,
    amount: draft.amount,
    max_claims: draft.max_claims,
    join_at: new Date("2098-01-01T10:00").toISOString(),
    request_id: expect.stringMatching(/^[0-9a-f-]{36}$/),
    all_services: true,
    service_refs: [],
    service_limits: [],
  });
  expect(api.post.mock.calls[1]).toEqual([url, body]);
});

it("locks amount and expiry after a claim and only sends changed terms", async () => {
  const active = { ...draft, state: "active", count: 1 };
  api.get.mockResolvedValue({ items: [active], next: null });
  api.patch.mockResolvedValue(active);
  open();
  fireEvent.click(await button("Edit"));
  expect(screen.getByLabelText("Credits per claim")).toBeDisabled();
  expect(screen.getByLabelText("Days after claim")).toBeDisabled();
  expect(screen.getByLabelText("Expiry")).toBeDisabled();
  enter("Title", "Revised offer");
  const save = await button("Save changes");
  await waitFor(() => expect(save).toBeEnabled());
  fireEvent.click(save);
  await waitFor(() =>
    expect(api.patch).toHaveBeenCalledWith(`${root}/${draft.id}`, {
      version: 1,
      title: "Revised offer",
    }),
  );
});

it("starts, pauses and confirms the final end against the latest version", async () => {
  let current = draft;
  api.get.mockImplementation(async () => ({ items: [current], next: null }));
  api.patch.mockImplementation(async (_, body) => {
    current = { ...current, state: body.state, version: body.version + 1 };
    return current;
  });
  open();
  fireEvent.click(await button("Start"));
  fireEvent.click(await button("Pause"));
  fireEvent.click(await button("End"));
  expect(api.patch).toHaveBeenCalledTimes(2);
  fireEvent.click(await button("End offer"));
  await waitFor(() =>
    expect(api.patch.mock.calls.map(([, body]) => body)).toEqual([
      { version: 1, state: "active" },
      { version: 2, state: "paused" },
      { version: 3, state: "ended" },
    ]),
  );
  expect(await screen.findByText("Ended")).toBeVisible();
  expect(screen.queryByRole("button", { name: "Start" })).toBeNull();
});

it("pages through claims and falls back to email and then id", async () => {
  const url = `${root}/${draft.id}/claims`;
  const second = {
    ...claim,
    id: crypto.randomUUID(),
    user_id: crypto.randomUUID(),
  };
  api.get.mockImplementation(async (path) => {
    if (path === root)
      return { items: [{ ...draft, count: 2, state: "active" }], next: null };
    if (path === url)
      return {
        items: [
          { ...claim, user_name: "Account", user_email: "user@example.test" },
        ],
        next: claim.id,
      };
    return {
      items: [second, { ...claim, user_email: "other@example.test" }],
      next: null,
    };
  });
  open();
  fireEvent.click(await button("View claims"));
  expect(await screen.findByText("Account")).toBeVisible();
  fireEvent.click(await button("Next"));
  expect(await screen.findByText(second.user_id)).toBeVisible();
  expect(screen.getByText("other@example.test")).toBeVisible();
  expect(api.get).toHaveBeenCalledWith(`${url}?after=${claim.id}`);
  fireEvent.click(await button("Previous"));
  expect(await screen.findByText("Account")).toBeVisible();
});
