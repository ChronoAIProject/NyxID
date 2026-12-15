import { appI18n } from "@/i18n";
import { act, fireEvent, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { Dialog, DialogContent } from "@/components/ui/dialog";
import { MAX_TOP_UP_CREDITS, type BillingProfile } from "@/schemas/billing";
import { AddCreditsForm } from "./add-credits-form";

const mocks = vi.hoisted(() => ({
  update: vi.fn(),
  sync: vi.fn(),
  provision: vi.fn(),
  refetch: vi.fn(),
}));

const profile: BillingProfile = {
  owner_id: "11111111-1111-4111-8111-111111111111",
  version: 2,
  customer_type: "company",
  legal_name: "Acme",
  registration_number: null,
  tax_id: null,
  address: null,
  source: "user_profile",
  updated_at: null,
  lago_sync_status: "synced",
  lago_synced_version: 2,
  lago_synced_at: null,
};

vi.mock("@/hooks/use-billing", () => ({
  useBillingProfile: () => ({ data: profile, isLoading: false, refetch: mocks.refetch }),
  useUpdateBillingProfile: () => ({ mutateAsync: mocks.update }),
  useSyncBillingProfile: () => ({ mutateAsync: mocks.sync }),
  useProvisionBillingWallet: () => ({ mutateAsync: mocks.provision }),
}));

beforeEach(() => {
  vi.clearAllMocks();
  mocks.update.mockImplementation(async (body) => ({
    ...profile,
    ...body,
    version: 3,
    lago_synced_version: 3,
  }));
});
afterEach(async () => { await act(() => appI18n.changeLanguage("en")); });

function checkout() {
  const onTopUp = vi.fn(async () => {});
  const dialog = (maximum?: number) => (
    <Dialog open>
      <DialogContent>
        <AddCreditsForm
          pending={false}
          purchaseAvailable
          onTopUp={onTopUp}
          onCancel={vi.fn()}
          offer={maximum === undefined ? undefined : {
            minimum_credits: 10,
            maximum_credits: maximum,
            unit_amount_minor: 100,
          }}
        />
      </DialogContent>
    </Dialog>
  );
  const view = render(dialog());
  return { onTopUp, setMaximum: (maximum: number) => view.rerender(dialog(maximum)) };
}

it("translates a checkout legal-name error while keeping the draft and focus", async () => {
  const { onTopUp } = checkout();
  await userEvent.click(screen.getByText("Company / invoice details (optional)"));
  const name = screen.getByLabelText("Legal / company name");
  const pay = screen.getByRole("button", { name: "Continue to payment" });
  const overlong = "A".repeat(201);
  fireEvent.change(name, { target: { value: overlong } });
  await userEvent.click(pay);
  expect(name).toHaveAccessibleDescription("Use 200 characters or fewer for the legal name.");
  name.focus();
  const descriptionId = name.getAttribute("aria-describedby");
  for (const [language, description] of [
    ["zh-CN", "公司法定名称最多可输入 200 个字符。"],
    ["zh-TW", "公司法定名稱最多可輸入 200 個字元。"],
  ]) {
    await act(() => appI18n.changeLanguage(language));
    expect(name).toHaveValue(overlong);
    expect(name).toHaveFocus();
    expect(name).toHaveAttribute("aria-invalid", "true");
    expect(name).toHaveAttribute("aria-describedby", descriptionId);
    expect(name).toHaveAccessibleDescription(description);
  }
  fireEvent.change(name, { target: { value: " " } });
  await userEvent.click(pay);
  expect(name).toHaveAccessibleDescription("請輸入公司法定名稱。");
  for (const mutation of [...Object.values(mocks), onTopUp]) expect(mutation).not.toHaveBeenCalled();

  const corrected = "A".repeat(200);
  fireEvent.change(name, { target: { value: corrected } });
  await userEvent.click(pay);
  expect(mocks.update).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ legal_name: corrected }));
  expect(onTopUp).toHaveBeenCalledExactlyOnceWith(20);
  expect(name).toHaveAttribute("aria-invalid", "false");
});

it.each([
  { language: "en", correction: "Maximum purchase: 100 credits.", payLabel: "Continue to payment" },
  { language: "zh-CN", correction: "单次最多可购买 100 额度。", payLabel: "继续付款" },
  { language: "zh-TW", correction: "單次最多可購買 100 額度。", payLabel: "繼續付款" },
])("associates the live offer overflow and clears it on recovery in $language", async ({ language, correction, payLabel }) => {
  await act(() => appI18n.changeLanguage(language));
  const { onTopUp, setMaximum } = checkout();
  setMaximum(500);
  const amount = screen.getByRole("spinbutton");
  const pay = screen.getByRole("button", { name: payLabel });
  fireEvent.change(amount, { target: { value: "500" } });
  const subtotalId = amount.getAttribute("aria-describedby");
  expect(amount).toHaveAccessibleDescription(/500/);

  setMaximum(100);
  expect(amount).toHaveValue(500);
  expect(amount).toHaveAttribute("max", "100");
  expect(pay).toBeDisabled();
  await userEvent.click(pay);
  for (const mutation of [...Object.values(mocks), onTopUp]) expect(mutation).not.toHaveBeenCalled();
  expect(screen.getByText(correction)).toBeVisible();
  expect(amount).toHaveAccessibleDescription(correction);
  expect(amount).toBeInvalid();
  expect(amount).toHaveAttribute("aria-invalid", "true");
  expect(amount).toHaveAttribute("aria-describedby", "topup-limit");

  setMaximum(500);
  expect(amount).toHaveValue(500);
  expect(amount).not.toBeInvalid();
  expect(amount).toHaveAttribute("aria-describedby", subtotalId);
  expect(screen.queryByText(correction)).not.toBeInTheDocument();
  setMaximum(100);
  fireEvent.change(amount, { target: { value: "100" } });
  expect(amount).not.toBeInvalid();
  expect(amount).toHaveAttribute("aria-describedby", subtotalId);
  expect(pay).toBeEnabled();
  fireEvent.change(amount, { target: { value: "" } });
  expect(amount).toHaveAttribute("aria-describedby", subtotalId);
  expect(amount).toHaveAccessibleDescription("—");
  expect(pay).toBeDisabled();
});

it("clears an overflow above the global ceiling when a preset is selected", async () => {
  const { onTopUp } = checkout();
  const amount = screen.getByRole("spinbutton");
  fireEvent.change(amount, { target: { value: String(MAX_TOP_UP_CREDITS + 1) } });
  expect(amount).toHaveAttribute("aria-invalid", "true");
  expect(amount).toHaveAccessibleDescription("Maximum purchase: 10,000,000 credits.");
  expect(screen.getByRole("button", { name: "Continue to payment" })).toBeDisabled();
  await userEvent.click(screen.getByRole("button", { name: "US$50" }));
  expect(amount).toHaveValue(50);
  expect(amount).not.toBeInvalid();
  expect(amount).toHaveAccessibleDescription(/^50 credits · Subtotal: USD\s50\.00$/);
  expect(onTopUp).not.toHaveBeenCalled();
});
