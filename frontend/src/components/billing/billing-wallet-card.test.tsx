import "@/i18n";
import { act, fireEvent, render, renderHook, screen, within, waitFor } from "@testing-library/react";
import { useRef, useState } from "react";
import { DialogFocusReturnContext } from "@/components/ui/dialog-focus-return";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { ApiError } from "@/lib/api-client";
import { TooltipProvider } from "@/components/ui/tooltip";
import { billingWallet } from "@/test/billing-fixture";
import { useBillingProfileEditor } from "./billing-profile-fields";
import { BillingWalletActions, WalletReadinessNotice } from "./billing-wallet-card";
import { billingReadiness } from "@/test/billing-fixture";

const profileMocks = vi.hoisted(() => ({ query: vi.fn(), update: vi.fn(), sync: vi.fn(), provision: vi.fn(), refetch: vi.fn() }));
vi.mock("@/hooks/use-billing", () => ({
  useBillingProfile: profileMocks.query,
  useUpdateBillingProfile: () => ({ mutateAsync: profileMocks.update }),
  useSyncBillingProfile: () => ({ mutateAsync: profileMocks.sync }),
  useProvisionBillingWallet: () => ({ mutateAsync: profileMocks.provision }),
}));
const emptyProfile = {
  owner_id: "11111111-1111-4111-8111-111111111111", version: 0, customer_type: "individual", legal_name: null, registration_number: null, tax_id: null, address: null,
  source: "user_profile", updated_at: null, lago_sync_status: "not_provisioned", lago_synced_version: 0, lago_synced_at: null,
};
beforeEach(() => {
  vi.clearAllMocks();
  profileMocks.query.mockReturnValue({ data: emptyProfile, isLoading: false, isError: false, refetch: profileMocks.refetch });
});

it("keeps personal profile preparation read-only and waits for backend sync", async () => {
  profileMocks.query.mockReturnValue({ data: { ...emptyProfile, version: 1 }, refetch: profileMocks.refetch });
  profileMocks.refetch.mockResolvedValue({ data: { ...emptyProfile, version: 1, lago_sync_status: "synced", lago_synced_version: 1 } });
  const { result } = renderHook(() => useBillingProfileEditor());
  let prepared = false;
  await act(async () => { prepared = await result.current.prepare(); });
  expect(prepared).toBe(true);
  expect(profileMocks.refetch).toHaveBeenCalledOnce();
  expect(profileMocks.provision).not.toHaveBeenCalled();
});

it.each([
  [billingReadiness(null), false, /Preparing your billing wallet/],
  [billingReadiness(null), true, /Automatic checks are paused/],
  [{ ...billingReadiness(null), status: "disabled", reason: "billing_disabled", retryable: false, retry_after_seconds: null }, false, /Billing is not enabled/],
  [{ ...billingReadiness(null), status: "not_eligible", reason: "account_ineligible", retryable: false, retry_after_seconds: null }, false, /not eligible/],
  [{ ...billingReadiness(null), status: "failed", reason: "setup_failed", retryable: false, retry_after_seconds: null }, false, /Contact support/],
] as const)("renders truthful personal readiness and a read-only recovery action %#", async (readiness, paused, message) => {
  const onRetry = vi.fn();
  render(<WalletReadinessNotice readiness={readiness} automaticRefreshPaused={paused} onRetry={onRetry} />);
  expect(screen.getByRole("status")).toHaveTextContent(message);
  await userEvent.click(screen.getByRole("button", { name: "Check again" }));
  expect(onRetry).toHaveBeenCalledOnce();
  expect(screen.queryByRole("button", { name: "Provision Wallet" })).not.toBeInTheDocument();
});

function actions(overrides: Partial<React.ComponentProps<typeof BillingWalletActions>> = {}) {
  return (
    <TooltipProvider>
      <BillingWalletActions
        wallet={billingWallet()}
        loading={false}
        unavailable={false}
        error={null}
        onRetry={vi.fn()}
        onProvision={vi.fn()}
        provisioning={false}
        billingReady
        onTopUp={vi.fn().mockResolvedValue(undefined)}
        topUpPending={false}
        {...overrides}
      />
    </TooltipProvider>
  );
}

describe("Add credits for the USD 1 whole-credit wallet", () => {
  it("converts USD budgets using the Stripe offer and resets to USD 20 on reopening", async () => {
    const user = userEvent.setup();
    const onTopUp = vi.fn().mockResolvedValue(undefined);
    render(actions({ onTopUp, wallet: billingWallet({ stripe_funded: true,
      stripe_purchase_offer: { unit_amount_minor: 80, minimum_credits: 13, maximum_credits: 500 } }) }));
    await user.click(screen.getByRole("button", { name: "Add credits" }));
    const dialog = within(screen.getByRole("dialog"));
    const input = dialog.getByRole("spinbutton");
    const submit = dialog.getByRole("button", { name: "Continue to payment" });
    expect(input).toHaveValue(25);
    expect(dialog.getByText("25 credits · Subtotal: USD 20.00")).toBeVisible();
    expect(dialog.getByText(/Top-ups are untaxed prepayments/)).toBeVisible();
    for (const value of ["12", "501", "25.0000000000000001"]) {
      fireEvent.change(input, { target: { value } });
      expect(submit, value).toBeDisabled();
    }
    const preset = dialog.getByRole("button", { name: "US$50" });
    await user.click(preset);
    expect(preset).toHaveAttribute("aria-pressed", "true");
    expect(dialog.getByText("62 credits · Subtotal: USD 49.60")).toBeVisible();
    await user.click(submit);
    expect(onTopUp).toHaveBeenLastCalledWith(62);
    await user.click(dialog.getByRole("button", { name: "Cancel" }));
    await user.click(screen.getByRole("button", { name: "Add credits" }));
    expect(screen.getByRole("spinbutton")).toHaveValue(25);
  });

  it.each([
    [undefined, "10000001", "10,000,000", "10000000"],
    [{ unit_amount_minor: 80, minimum_credits: 13, maximum_credits: 500 }, "501", "500", "500"],
  ] as const)("describes the purchase maximum when the amount exceeds it (%s)", async (offer, over, limit, valid) => {
    render(actions({ topUpOpen: true, wallet: billingWallet({ stripe_funded: !!offer, stripe_purchase_offer: offer }) }));
    const input = screen.getByRole("spinbutton");
    const pay = screen.getByRole("button", { name: "Continue to payment" });
    fireEvent.change(input, { target: { value: over } });
    const message = `Maximum purchase: ${limit} credits.`;
    expect(input).toHaveAccessibleDescription(message);
    expect(screen.getByText(message)).toBeVisible();
    expect(pay).toBeDisabled();
    fireEvent.change(input, { target: { value: valid } });
    expect(input).toHaveAccessibleDescription(/Subtotal/);
    expect(pay).toBeEnabled();
  });

  it("selects US$20 and sends the exact whole-credit quantity for each dollar preset", async () => {
    const user = userEvent.setup();
    const onTopUp = vi.fn().mockResolvedValue(undefined);
    render(actions({ onTopUp }));
    await user.click(screen.getByRole("button", { name: "Add credits" }));
    const dialog = within(screen.getByRole("dialog"));
    const input = dialog.getByRole("spinbutton", { name: "Or enter credits" });
    expect(input).toHaveValue(20);
    expect(dialog.getByRole("button", { name: "US$20" })).toHaveAttribute("aria-pressed", "true");
    expect(dialog.getByText(/Minimum purchase: 10 credits/)).toBeVisible();
    for (const amount of [20, 50, 100, 500]) {
      await user.click(dialog.getByRole("button", { name: `US$${amount}` }));
      expect(input).toHaveValue(amount);
      expect(dialog.getByText(`${amount} credits · Subtotal: USD ${amount}.00`)).toBeVisible();
      await user.click(dialog.getByRole("button", { name: "Continue to payment" }));
      expect(onTopUp).toHaveBeenLastCalledWith(amount);
    }
  });

  it("enforces minimum, custom whole credits, maximum and overflow before submitting", async () => {
    const user = userEvent.setup();
    const onTopUp = vi.fn().mockResolvedValue(undefined);
    render(actions({ onTopUp, topUpOpen: true }));
    const dialog = within(screen.getByRole("dialog"));
    const input = dialog.getByRole("spinbutton");
    const submit = dialog.getByRole("button", { name: "Continue to payment" });
    expect(input).toHaveAttribute("min", "10");
    expect(input).toHaveAttribute("max", "10000000");
    for (const [value, valid] of [
      ["9", false], ["10", true], ["11", true], ["20", true],
      ["50", true], ["100", true], ["500", true], ["10000000", true],
      ["10000001", false], ["9223372036854775808", false],
      ["1e309", false], ["10.5", false], ["-1", false], ["", false],
    ] as const) {
      fireEvent.change(input, { target: { value } });
      if (valid) {
        expect(submit, value).toBeEnabled();
        await user.click(submit);
        expect(onTopUp).toHaveBeenLastCalledWith(Number(value));
      } else {
        expect(submit, value).toBeDisabled();
        const calls = onTopUp.mock.calls.length;
        await user.click(submit);
        expect(onTopUp).toHaveBeenCalledTimes(calls);
      }
    }
  });

  it.each(["20.0000000000000001", "19.9999999999999999"])(
    "rejects fractional credit text that rounds to an integer before checkout (%s)",
    async (value) => {
      const user = userEvent.setup();
      const onTopUp = vi.fn().mockResolvedValue(undefined);
      render(actions({ onTopUp, topUpOpen: true }));
      const dialog = within(screen.getByRole("dialog"));
      const input = dialog.getByRole("spinbutton", { name: "Or enter credits" }) as HTMLInputElement;
      const submit = dialog.getByRole("button", { name: "Continue to payment" });

      fireEvent.change(input, { target: { value } });
      expect(input.value).toBe(value);
      expect(submit).toBeDisabled();
      const subtotal = document.getElementById(input.getAttribute("aria-describedby") ?? "");
      expect(subtotal).toHaveTextContent(/^—$/);
      expect(dialog.getAllByRole("button", { name: /^US\$/ })).toHaveLength(4);
      expect(dialog.queryByRole("button", { name: /^US\$/, pressed: true })).not.toBeInTheDocument();

      await user.click(submit);
      expect(onTopUp).not.toHaveBeenCalled();
      expect(profileMocks.update).not.toHaveBeenCalled();
      expect(profileMocks.sync).not.toHaveBeenCalled();
      expect(profileMocks.provision).not.toHaveBeenCalled();
    },
  );

  it("restores a consistent preview and checkout after an invalid fractional entry", async () => {
    const user = userEvent.setup();
    const onTopUp = vi.fn().mockResolvedValue(undefined);
    render(actions({ onTopUp, topUpOpen: true }));
    const dialog = within(screen.getByRole("dialog"));
    const input = dialog.getByRole("spinbutton") as HTMLInputElement;
    const submit = dialog.getByRole("button", { name: "Continue to payment" });

    fireEvent.change(input, { target: { value: "20.0000000000000001" } });
    expect(submit).toBeDisabled();
    fireEvent.change(input, { target: { value: "20.0" } });
    expect(input.value).toBe("20.0");
    expect(dialog.getByText("20 credits · Subtotal: USD 20.00")).toBeVisible();
    expect(dialog.getByRole("button", { name: "US$20", pressed: true })).toBeVisible();
    expect(submit).toBeEnabled();
    await user.click(submit);
    expect(onTopUp).toHaveBeenCalledExactlyOnceWith(20);

    await user.click(dialog.getByRole("button", { name: "US$50" }));
    expect(dialog.getByRole("button", { name: "US$50", pressed: true })).toBeVisible();
    expect(dialog.getByText("50 credits · Subtotal: USD 50.00")).toBeVisible();
    await user.click(submit);
    expect(onTopUp).toHaveBeenNthCalledWith(2, 50);
  });

  it("resets after cancel/reopen and external opening while preserving pending edits", async () => {
    const user = userEvent.setup();
    const view = render(actions());
    await user.click(screen.getByRole("button", { name: "Add credits" }));
    fireEvent.change(screen.getByRole("spinbutton"), { target: { value: "37" } });
    await user.click(screen.getByRole("button", { name: "Cancel" }));
    await user.click(screen.getByRole("button", { name: "Add credits" }));
    expect(screen.getByRole("spinbutton")).toHaveValue(20);
    fireEvent.change(screen.getByRole("spinbutton"), { target: { value: "51" } });
    view.rerender(actions({ topUpPending: true }));
    expect(screen.getByRole("spinbutton")).toHaveValue(51);
    expect(screen.getByRole("spinbutton")).toBeDisabled();
    view.rerender(actions({ topUpPending: false }));
    expect(screen.getByRole("spinbutton")).toHaveValue(51);
    expect(screen.getByRole("spinbutton")).toBeEnabled();
    view.rerender(actions({ topUpOpen: false }));
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    view.rerender(actions({ topUpOpen: true }));
    expect(screen.getByRole("spinbutton")).toHaveValue(20);
  });
});

function DetailCheckout({ panel = false, target = "available", initiallyOpen = false, onTopUp = vi.fn() }: {
  readonly panel?: boolean;
  readonly target?: "available" | "hidden" | "disabled" | "removed";
  readonly initiallyOpen?: boolean;
  readonly onTopUp?: (amount: number) => Promise<void>;
}) {
  const [open, setOpen] = useState(initiallyOpen);
  const invoker = useRef<HTMLElement | null>(null);
  return <DialogFocusReturnContext value={panel}>
    <button data-assistant-account-fallback="menu">Account fallback</button>
    {target !== "removed" && <button hidden={target === "hidden"} disabled={target === "disabled"}
      onClick={(event) => { invoker.current = event.currentTarget; setOpen(true); }}>Detail Add credits</button>}
    <div hidden={!initiallyOpen}>{actions({ topUpOpen: open, onTopUpOpenChange: setOpen, topUpInvokerRef: invoker, onTopUp })}</div>
  </DialogFocusReturnContext>;
}

describe("controlled Add credits focus return", () => {
  it.each([false, true])("returns to an explicit detail invoker without requiring click focus (panel=%s)", async panel => {
    const onTopUp = vi.fn();
    profileMocks.query.mockReturnValue({ data: { ...emptyProfile, version: 1, lago_sync_status: "pending_retry" }, isLoading: false });
    render(<DetailCheckout panel={panel} onTopUp={onTopUp} />);
    const invoker = screen.getByRole("button", { name: "Detail Add credits" });
    expect(invoker).not.toHaveFocus();
    // A real click activation need not focus its button (e.g. Safari).
    fireEvent.click(invoker);
    const dialog = within(await screen.findByRole("dialog"));
    await userEvent.click(dialog.getByRole("button", { name: "Continue to payment" }));
    expect(await dialog.findByRole("alert")).toHaveTextContent("not ready for payment");
    await userEvent.click(dialog.getByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    await waitFor(() => expect(invoker).toHaveFocus());
    expect(onTopUp).not.toHaveBeenCalled();
    fireEvent.click(invoker);
    await userEvent.keyboard("{Escape}");
    await waitFor(() => expect(invoker).toHaveFocus());
  });

  it.each(["hidden", "disabled", "removed"] as const)("retains the account fallback when the explicit invoker becomes %s", async target => {
    const view = render(<DetailCheckout panel />);
    fireEvent.click(screen.getByRole("button", { name: "Detail Add credits" }));
    await screen.findByRole("dialog");
    view.rerender(<DetailCheckout panel target={target} />);
    await userEvent.click(screen.getByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    await waitFor(() => expect(screen.getByRole("button", { name: "Account fallback" })).toHaveFocus());
  });

  it("preserves the registered summary fallback for an initial controlled open without an invoker", async () => {
    render(<DetailCheckout initiallyOpen />);
    await userEvent.click(within(await screen.findByRole("dialog")).getByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(screen.getByRole("button", { name: "Add credits" })).toHaveFocus());
  });
});


describe("billing profile checkout gate", () => {
  async function company() {
    await userEvent.click(screen.getByText("Company / invoice details (optional)"));
    await userEvent.selectOptions(screen.getByLabelText("Customer type"), "company");
    await userEvent.type(screen.getByLabelText("Legal / company name"), "Acme Pte Ltd");
    await userEvent.type(screen.getByLabelText("Company registration / UEN (optional)"), "202412345A");
  }
  const companyProfile = { ...emptyProfile, version: 1, customer_type: "company", legal_name: "Acme Pte Ltd", registration_number: "202412345A" };
  it("saves a non-GST company before payment with GST ID independently null", async () => {
    const onTopUp = vi.fn().mockResolvedValue(undefined);
    profileMocks.update.mockResolvedValue({ ...companyProfile, lago_sync_status: "synced", lago_synced_version: 1 });
    render(actions({ topUpOpen: true, onTopUp }));
    await company();
    await userEvent.click(screen.getByRole("button", { name: "Continue to payment" }));
    expect(profileMocks.update).toHaveBeenCalledWith({ customer_type: "company", legal_name: "Acme Pte Ltd", registration_number: "202412345A", tax_id: null, address: null });
    expect(onTopUp).toHaveBeenCalledWith(20);
    expect(profileMocks.update.mock.invocationCallOrder[0]).toBeLessThan(onTopUp.mock.invocationCallOrder[0]!);
  });
  it("provisions first-time details and only tops up after read-only profile polling is synced", async () => {
    const onTopUp = vi.fn().mockResolvedValue(undefined);
    profileMocks.update.mockResolvedValue(companyProfile);
    profileMocks.provision.mockResolvedValue({});
    profileMocks.refetch.mockResolvedValue({ data: { ...companyProfile, lago_sync_status: "synced", lago_synced_version: 1 } });
    render(actions({ topUpOpen: true, ownerId: "org", onTopUp }));
    await company();
    await userEvent.click(screen.getByRole("button", { name: "Continue to payment" }));
    expect(profileMocks.provision).toHaveBeenCalledWith({ owner_id: "org" });
    expect(profileMocks.refetch).toHaveBeenCalledOnce();
    expect(profileMocks.sync).not.toHaveBeenCalled();
    expect(onTopUp).toHaveBeenCalledWith(20);
    expect(profileMocks.provision.mock.invocationCallOrder[0]).toBeLessThan(profileMocks.refetch.mock.invocationCallOrder[0]!);
    expect(profileMocks.refetch.mock.invocationCallOrder[0]).toBeLessThan(onTopUp.mock.invocationCallOrder[0]!);
  });
  it.each(["pending_retry", "held_tax_guard"])("blocks %s details and exposes Retry or support guidance", async status => {
    const onTopUp = vi.fn();
    const profile = { ...companyProfile, lago_sync_status: status };
    profileMocks.query.mockReturnValue({ data: profile, isLoading: false, refetch: profileMocks.refetch });
    profileMocks.sync.mockResolvedValue(profile);
    render(actions({ topUpOpen: true, onTopUp }));
    await userEvent.click(screen.getByRole("button", { name: "Continue to payment" }));
    expect(onTopUp).not.toHaveBeenCalled();
    expect(screen.getByRole("alert")).toHaveTextContent(status === "held_tax_guard" ? "Contact support before continuing" : "Retry syncing before continuing");
    expect(screen.queryByText(/proceed anyway/i)).not.toBeInTheDocument();
    if (status === "pending_retry") {
      await userEvent.click(screen.getByRole("button", { name: "Retry syncing billing details" }));
      expect(profileMocks.sync).toHaveBeenCalledWith();
    } else {
      expect(screen.queryByRole("button", { name: "Retry syncing billing details" })).not.toBeInTheDocument();
      expect(profileMocks.sync).not.toHaveBeenCalled();
    }
    expect(profileMocks.update).not.toHaveBeenCalled();
  });
  it("retains inputs and blocks checkout on save failure", async () => {
    profileMocks.update.mockRejectedValue(new Error("unavailable"));
    const onTopUp = vi.fn();
    render(actions({ topUpOpen: true, onTopUp }));
    await company();
    await userEvent.click(screen.getByRole("button", { name: "Continue to payment" }));
    expect(onTopUp).not.toHaveBeenCalled();
    expect(screen.getByLabelText("Legal / company name")).toHaveValue("Acme Pte Ltd");
    expect(screen.getByRole("alert")).toHaveTextContent("Your inputs are kept");
  });
  it("requires a company name but accepts individuals without company details", async () => {
    render(actions({ topUpOpen: true }));
    await userEvent.click(screen.getByText("Company / invoice details (optional)"));
    await userEvent.selectOptions(screen.getByLabelText("Customer type"), "company");
    await userEvent.click(screen.getByRole("button", { name: "Continue to payment" }));
    expect(profileMocks.update).not.toHaveBeenCalled();
    expect(screen.getByText("Enter the company legal name.")).toBeVisible();
  });
});


it("bounds read-only first-time polling to five attempts and keeps payment blocked", async () => {
  vi.useFakeTimers();
  const profile = { ...emptyProfile, version: 1, legal_name: "Acme", customer_type: "company" };
  profileMocks.query.mockReturnValue({ data: profile, refetch: profileMocks.refetch });
  profileMocks.provision.mockResolvedValue({});
  profileMocks.refetch.mockResolvedValue({ data: profile });
  const { result } = renderHook(() => useBillingProfileEditor("org"));
  let preparing: Promise<boolean>;
  try {
    await act(async () => { preparing = result.current.prepare(); await Promise.resolve(); });
    await act(async () => { await vi.advanceTimersByTimeAsync(10_000); });
    expect(await preparing!).toBe(false);
    expect(profileMocks.refetch).toHaveBeenCalledTimes(5);
    expect(profileMocks.sync).not.toHaveBeenCalled();
    expect(profileMocks.update).not.toHaveBeenCalled();
    expect(result.current.error).toContain("Retry syncing before continuing");
  } finally { vi.useRealTimers(); }
});

it("never launches checkout after closing while first-time provisioning is in flight", async () => {
  let finish: () => void = () => {};
  profileMocks.query.mockReturnValue({ data: { ...emptyProfile, version: 1 }, refetch: profileMocks.refetch });
  profileMocks.provision.mockReturnValue(new Promise<void>(resolve => { finish = resolve; }));
  const onTopUp = vi.fn();
  const view = render(actions({ topUpOpen: true, onTopUp, ownerId: "org" }));
  await userEvent.click(screen.getByRole("button", { name: "Continue to payment" }));
  view.unmount();
  await act(async () => { finish(); await Promise.resolve(); });
  expect(onTopUp).not.toHaveBeenCalled();
  expect(profileMocks.refetch).not.toHaveBeenCalled();
});


it("refuses stale synced profile data older than the submitted version", async () => {
  profileMocks.update.mockResolvedValue({ ...emptyProfile, version: 2, customer_type: "company", legal_name: "Acme" });
  profileMocks.provision.mockResolvedValue({});
  profileMocks.refetch.mockResolvedValue({ data: { ...emptyProfile, version: 1, lago_sync_status: "synced", lago_synced_version: 1 } });
  const onTopUp = vi.fn();
  render(actions({ topUpOpen: true, onTopUp }));
  await userEvent.click(screen.getByText("Company / invoice details (optional)"));
  await userEvent.selectOptions(screen.getByLabelText("Customer type"), "company");
  await userEvent.type(screen.getByLabelText("Legal / company name"), "Acme");
  await userEvent.click(screen.getByRole("button", { name: "Continue to payment" }));
  expect(onTopUp).not.toHaveBeenCalled();
  expect(screen.getByRole("alert")).toHaveTextContent("Retry syncing before continuing");
});


describe("profile read failures and authoritative checkout refusal", () => {
  it.each([404, 500])("keeps untouched checkout available after profile GET %s", async status => {
    const onTopUp = vi.fn().mockResolvedValue(undefined);
    profileMocks.query.mockReturnValue({ data: undefined, isLoading: false, isError: true, error: new ApiError(status, { error: "unavailable", error_code: -1, message: "Unavailable" }), refetch: profileMocks.refetch });
    render(actions({ topUpOpen: true, onTopUp }));
    const submit = screen.getByRole("button", { name: "Continue to payment" });
    expect(submit).toBeEnabled();
    await userEvent.click(submit);
    expect(onTopUp).toHaveBeenCalledExactlyOnceWith(20);
    expect(profileMocks.update).not.toHaveBeenCalled();
    expect(profileMocks.provision).not.toHaveBeenCalled();
  });
  it.each([404, 500])("keeps edited, unsavable details blocked after profile GET %s", async status => {
    const onTopUp = vi.fn();
    profileMocks.query.mockReturnValue({ data: undefined, isLoading: false, isError: true, error: new ApiError(status, { error: "unavailable", error_code: -1, message: "Unavailable" }), refetch: profileMocks.refetch });
    render(actions({ topUpOpen: true, onTopUp }));
    await userEvent.click(screen.getByText("Company / invoice details (optional)"));
    await userEvent.type(screen.getByLabelText("Legal / company name"), "Unsaved company");
    await userEvent.click(screen.getByRole("button", { name: "Continue to payment" }));
    expect(onTopUp).not.toHaveBeenCalled();
    expect(profileMocks.update).not.toHaveBeenCalled();
    expect(screen.getByLabelText("Legal / company name")).toHaveValue("Unsaved company");
    expect(screen.getByLabelText("Legal / company name")).toBeEnabled();
    await userEvent.click(screen.getByRole("button", { name: "Retry" }));
    expect(profileMocks.refetch).toHaveBeenCalledOnce();
  });
  it("shows a 409 sync refusal inline, refetches, and keeps the details editable", async () => {
    const navigate = vi.fn();
    const onTopUp = vi.fn(async () => {
      await Promise.reject(new ApiError(409, { error: "billing_profile_sync_pending", error_code: 11309, message: "Sync pending" }));
      navigate();
    });
    render(actions({ topUpOpen: true, onTopUp }));
    await userEvent.click(screen.getByRole("button", { name: "Continue to payment" }));
    expect(onTopUp).toHaveBeenCalledExactlyOnceWith(20);
    expect(screen.getByRole("alert")).toHaveTextContent("Retry syncing before continuing");
    expect(profileMocks.refetch).toHaveBeenCalledOnce();
    await userEvent.click(screen.getByText("Company / invoice details (optional)"));
    expect(screen.getByLabelText("Legal / company name")).toBeEnabled();
    await userEvent.type(screen.getByLabelText("Legal / company name"), "Still editable");
    expect(screen.getByLabelText("Legal / company name")).toHaveValue("Still editable");
    expect(navigate).not.toHaveBeenCalled();
  });
});


it("does not treat a failed profile read after submitted unsynced details as untouched checkout", async () => {
  const pending = { ...emptyProfile, version: 1, customer_type: "company", legal_name: "Saved company", lago_sync_status: "pending_retry" };
  profileMocks.update.mockImplementation(async () => {
    profileMocks.query.mockReturnValue({ data: pending, isLoading: false, isError: false, refetch: profileMocks.refetch });
    return pending;
  });
  const onTopUp = vi.fn();
  const view = render(actions({ topUpOpen: true, onTopUp }));
  await userEvent.click(screen.getByText("Company / invoice details (optional)"));
  await userEvent.selectOptions(screen.getByLabelText("Customer type"), "company");
  await userEvent.type(screen.getByLabelText("Legal / company name"), "Saved company");
  await userEvent.click(screen.getByRole("button", { name: "Continue to payment" }));
  profileMocks.query.mockReturnValue({ data: undefined, isLoading: false, isError: true, refetch: profileMocks.refetch });
  view.rerender(actions({ topUpOpen: true, onTopUp }));
  await userEvent.click(screen.getByRole("button", { name: "Continue to payment" }));
  expect(onTopUp).not.toHaveBeenCalled();
  expect(screen.getByLabelText("Legal / company name")).toHaveValue("Saved company");
  expect(screen.getByRole("button", { name: "Retry" })).toBeEnabled();
});


it("preserves the 11308 payment-review server refusal as the single inline error", async () => {
  const onTopUp = vi.fn().mockRejectedValue(new ApiError(409, {
    error: "wallet_payment_review", error_code: 11308,
    message: "Your wallet is on hold while a payment is reviewed. Contact support before trying again.",
  }));
  render(actions({ topUpOpen: true, onTopUp }));
  await userEvent.click(screen.getByRole("button", { name: "Continue to payment" }));
  expect(screen.getAllByRole("alert")).toHaveLength(1);
  expect(screen.getByRole("alert")).toHaveTextContent("Your wallet is on hold while a payment is reviewed. Contact support before trying again.");
  expect(screen.queryByText("Failed to create top-up checkout")).not.toBeInTheDocument();
  expect(onTopUp).toHaveBeenCalledExactlyOnceWith(20);
  expect(profileMocks.refetch).not.toHaveBeenCalled();
  expect(screen.getByRole("spinbutton")).toBeEnabled();
});
