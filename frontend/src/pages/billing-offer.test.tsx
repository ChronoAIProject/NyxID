import { StrictMode } from "react";
import {
  QueryClient,
  QueryClientProvider,
  focusManager,
} from "@tanstack/react-query";
import {
  act,
  cleanup,
  fireEvent,
  render,
  screen,
  waitFor,
} from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { ApiError } from "@/lib/api-error";
import { formatDateTime } from "@/lib/utils";
import { useAuthStore } from "@/stores/auth-store";
import { receipt, view } from "@/test/credit-offers";
import { BillingOfferPage } from "./billing-offer";

const { get, post, apiClient } = vi.hoisted(() => ({
  get: vi.fn(),
  post: vi.fn(),
  apiClient: vi.fn(),
}));
vi.mock("@/lib/api-client", async () => ({
  api: { get, post },
  apiClient,
  ApiError: (await import("@/lib/api-error")).ApiError,
}));

const path = `/billing/offers/${view.id}`;
const claimed = { ...view, state: "claimed", receipt };
const busy = "Many people are claiming right now. Try again in a moment.";
const error = (status: number, reason?: string) =>
  new ApiError(
    status,
    {
      error: "conflict",
      error_code: 1004,
      message: "Refresh",
      details: { reason },
    },
    new Headers({ "Retry-After": "1" }),
  );

function open(id: string = view.id) {
  const client = new QueryClient();
  render(
    <StrictMode>
      <QueryClientProvider client={client}>
        <BillingOfferPage id={id} />
      </QueryClientProvider>
    </StrictMode>,
  );
  return client;
}

beforeEach(() => {
  useAuthStore.setState({ isLoading: false });
  get.mockReset();
  post.mockReset();
});
afterEach(() => {
  focusManager.setFocused(undefined);
});

it.each([
  ["ended", "This offer has ended."],
  ["paused", "This offer is paused."],
  ["all_claimed", "All credits have been claimed."],
  ["not_started", `Starts ${formatDateTime(view.starts_at)}`],
  ["verify_email", "Verify your email before claiming."],
  ["not_eligible", "This offer is not available for your account."],
])("explains %s without claiming", async (state, message) => {
  get.mockResolvedValueOnce({ ...view, state });
  open();
  expect(await screen.findByText(message)).toBeVisible();
  expect(screen.queryByRole("button", { name: "Claim" })).toBeNull();
  expect(post).not.toHaveBeenCalled();
});

it("builds a sign-in link back to the same offer", async () => {
  get.mockResolvedValueOnce({ ...view, state: "signed_out" });
  open();
  const link = await screen.findByRole<HTMLAnchorElement>("link", {
    name: "Sign in to claim",
  });
  expect(new URL(link.href).searchParams.get("return_to")).toBe(
    `${location.origin}/credits/offers/${view.id}`,
  );
  expect(screen.getByText(view.title)).toBeVisible();
  expect(post).not.toHaveBeenCalled();
});

it("shows a 404 for an invalid offer ID without making a request", () => {
  open("not-a-uuid");
  expect(screen.getByText("404")).toBeVisible();
  expect(screen.getByText("Offer not found")).toBeVisible();
  expect(get).not.toHaveBeenCalled();
  expect(post).not.toHaveBeenCalled();
});

it("shows a 404 when the requested offer is unavailable", async () => {
  get.mockRejectedValueOnce(error(404));
  open();
  expect(await screen.findByText("Offer not found")).toBeVisible();
  expect(get.mock.calls).toEqual([[path]]);
  expect(screen.queryByRole("alert")).toBeNull();
});

it("reads only the linked offer when reopening a receipt", async () => {
  get.mockResolvedValue(claimed);
  open();
  expect(
    await screen.findByText("You’ve claimed these credits."),
  ).toBeVisible();
  expect(get.mock.calls).toEqual([[path]]);
  cleanup();
  useAuthStore.setState({ isLoading: true });
  open();
  expect(get.mock.calls).toEqual([[path]]);
  act(() => useAuthStore.setState({ isLoading: false }));
  expect(
    await screen.findByText("You’ve claimed these credits."),
  ).toBeVisible();
  expect(get.mock.calls).toEqual([[path], [path]]);
  expect(post).not.toHaveBeenCalled();
});

it("reads once, ignores focus and sends a single versioned claim even on a double press", async () => {
  get.mockResolvedValueOnce(view);
  let finish!: (result: typeof claimed) => void;
  post.mockReturnValue(
    new Promise<typeof claimed>((resolve) => {
      finish = resolve;
    }),
  );
  const client = open();
  client.setQueryData(["billing", "credits", "benefits"], {});
  const button = await screen.findByRole("button", { name: "Claim" });
  act(() => {
    focusManager.setFocused(false);
    focusManager.setFocused(true);
  });
  expect(get.mock.calls).toEqual([[path]]);
  expect(post).not.toHaveBeenCalled();
  fireEvent.click(button);
  fireEvent.click(button);
  await waitFor(() => expect(button).toBeDisabled());
  expect(post.mock.calls).toEqual([
    [`${path}/claim`, { version: view.version }],
  ]);
  finish(claimed);
  expect(
    await screen.findByText("You’ve claimed these credits."),
  ).toBeVisible();
  expect(
    screen.getByText(`Expires ${formatDateTime(receipt.expires_at)}`),
  ).toBeVisible();
  expect(
    client.getQueryState(["billing", "credits", "benefits"])?.isInvalidated,
  ).toBe(true);
  expect(get.mock.calls).toEqual([[path]]);
});

it("keeps the receipt visible until credits arrive and refreshes balances", async () => {
  get
    .mockResolvedValueOnce({
      ...claimed,
      receipt: { ...receipt, pending: true },
    })
    .mockResolvedValueOnce(claimed);
  const client = open();
  client.setQueryData(["billing", "credits"], {});
  expect(
    await screen.findByText("Your credits will arrive in a moment."),
  ).toBeVisible();
  expect(screen.getByText("1.000000000001 credits")).toBeVisible();
  expect(
    screen.getByText(`Expires ${formatDateTime(receipt.expires_at)}`),
  ).toBeVisible();
  await waitFor(
    () =>
      expect(client.getQueryState(["billing", "credits"])?.isInvalidated).toBe(
        true,
      ),
    { timeout: 5000 },
  );
  expect(
    screen.queryByText("Your credits will arrive in a moment."),
  ).toBeNull();
  expect(post).not.toHaveBeenCalled();
});

it("does not re-enable Claim after an uncertain outcome until a read succeeds", async () => {
  get
    .mockResolvedValueOnce(view)
    .mockRejectedValueOnce(error(500))
    .mockResolvedValueOnce(claimed);
  post.mockRejectedValue(error(500));
  open();
  fireEvent.click(await screen.findByRole("button", { name: "Claim" }));
  const retry = await screen.findByRole("button", { name: "Retry" });
  expect(screen.queryByRole("button", { name: "Claim" })).toBeNull();
  fireEvent.click(retry);
  expect(
    await screen.findByText("You’ve claimed these credits."),
  ).toBeVisible();
  expect(post).toHaveBeenCalledTimes(1);
});

it.each([
  [429, undefined],
  [409, "busy"],
] as const)(
  "waits for Retry-After on %s without replay",
  async (status, reason) => {
    get.mockResolvedValueOnce(view);
    post.mockRejectedValue(error(status, reason));
    open();
    const button = await screen.findByRole("button", { name: "Claim" });
    fireEvent.click(button);
    expect(await screen.findByText(busy)).toBeVisible();
    expect(button).toBeDisabled();
    await waitFor(() => expect(button).toBeEnabled(), { timeout: 2500 });
    expect(post).toHaveBeenCalledTimes(1);
    expect(get.mock.calls).toEqual([[path]]);
  },
);

it("refreshes terms after a conflict and requires a new press for the new version", async () => {
  get
    .mockResolvedValueOnce(view)
    .mockResolvedValueOnce({ ...view, version: 2, title: "New terms" });
  post
    .mockRejectedValueOnce(error(409, "stale"))
    .mockResolvedValueOnce(claimed);
  open();
  fireEvent.click(await screen.findByRole("button", { name: "Claim" }));
  expect(await screen.findByText("New terms")).toBeVisible();
  expect(post).toHaveBeenCalledOnce();
  const button = screen.getByRole("button", { name: "Claim" });
  await waitFor(() => expect(button).toBeEnabled());
  fireEvent.click(button);
  await waitFor(() =>
    expect(post).toHaveBeenLastCalledWith(`${path}/claim`, { version: 2 }),
  );
});

it("verifies a session without replaying the claim", async () => {
  get.mockResolvedValue(view);
  post.mockRejectedValueOnce(
    new ApiError(403, {
      error: "mfa_step_up_required",
      error_code: 2003,
      message: "Verify",
    }),
  );
  apiClient.mockResolvedValueOnce({});
  open();
  fireEvent.click(await screen.findByRole("button", { name: "Claim" }));
  fireEvent.change(await screen.findByLabelText("Authenticator code"), {
    target: { value: "123456" },
  });
  fireEvent.click(screen.getByRole("button", { name: "Verify & continue" }));
  await waitFor(() =>
    expect(apiClient).toHaveBeenCalledWith(
      "/auth/mfa/step-up",
      expect.anything(),
    ),
  );
  expect(await screen.findByRole("button", { name: "Claim" })).toBeEnabled();
  expect(post).toHaveBeenCalledOnce();
});

it("retries a rate-limited read only", async () => {
  get.mockRejectedValueOnce(error(429)).mockResolvedValueOnce(view);
  open();
  expect(await screen.findByText(busy)).toBeVisible();
  expect(
    await screen.findByRole("button", { name: "Claim" }, { timeout: 2500 }),
  ).toBeEnabled();
  expect(post).not.toHaveBeenCalled();
});
