import { appI18n } from "@/i18n";
import { act, fireEvent, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { BillingProfileCard } from "./billing-profile-card";
const mocks = vi.hoisted(() => ({
  profile: vi.fn(),
  update: vi.fn(),
  sync: vi.fn(),
  provision: vi.fn(),
}));
vi.mock("@/hooks/use-billing", () => ({
  useBillingProfile: mocks.profile,
  useUpdateBillingProfile: () => ({ mutateAsync: mocks.update }),
  useSyncBillingProfile: () => ({ mutateAsync: mocks.sync }),
  useProvisionBillingWallet: () => ({ mutateAsync: mocks.provision }),
}));
const profile = {
  owner_id: "11111111-1111-4111-8111-111111111111",
  version: 2,
  customer_type: "company",
  legal_name: "Acme",
  registration_number: "UEN",
  tax_id: "GST-ID",
  address: {
    line1: "10 Marina Blvd",
    line2: null,
    city: "Singapore",
    state: null,
    postal_code: "018983",
    country: "SG",
  },
  source: "user_profile",
  updated_at: null,
  lago_sync_status: "synced",
  lago_synced_version: 2,
  lago_synced_at: null,
};
beforeEach(() => {
  vi.clearAllMocks();
  mocks.profile.mockReturnValue({
    data: profile,
    isLoading: false,
    refetch: vi.fn(),
  });
  mocks.update.mockImplementation(async (body) => ({
    ...profile,
    ...body,
    version: 3,
    lago_synced_version: 3,
  }));
});
afterEach(async () => { await act(() => appI18n.changeLanguage("en")); });
describe("persistent billing details", () => {
  it("edits and clears optional fields with full-replace semantics for either payment flow", async () => {
    render(<BillingProfileCard ownerId="org" />);
    expect(mocks.profile).toHaveBeenCalledWith("org");
    expect(
      screen.getByRole("button", { name: "Save billing details" }),
    ).toBeDisabled();
    expect(screen.getByLabelText("Legal / company name")).toHaveValue("Acme");
    expect(screen.getByText(/Changes apply to future invoices/)).toBeVisible();
    await userEvent.clear(screen.getByLabelText("GST / tax ID (optional)"));
    await userEvent.click(
      screen.getByRole("button", { name: "Save billing details" }),
    );
    expect(mocks.update).toHaveBeenCalledWith({
      customer_type: "company",
      legal_name: "Acme",
      registration_number: "UEN",
      tax_id: null,
      address: profile.address,
    });
  });
  it("retries pending sync without rewriting the profile or losing its fields", async () => {
    mocks.profile.mockReturnValue({
      data: {
        ...profile,
        lago_sync_status: "pending_retry",
        lago_synced_version: 1,
      },
      refetch: vi.fn(),
    });
    mocks.sync.mockResolvedValue({
      ...profile,
      lago_sync_status: "pending_retry",
    });
    render(<BillingProfileCard />);
    expect(screen.getByText("Billing details waiting to sync")).toBeVisible();
    await userEvent.click(
      screen.getByRole("button", { name: "Retry syncing billing details" }),
    );
    expect(mocks.sync).toHaveBeenCalledWith();
    expect(mocks.update).not.toHaveBeenCalled();
    expect(screen.getByLabelText("Legal / company name")).toHaveValue("Acme");
    expect(screen.getByRole("alert")).toHaveTextContent(
      "Retry syncing before continuing",
    );
  });
  it("keeps edits when a provider refetch arrives and allows discarding locally", async () => {
    const view = render(<BillingProfileCard />);
    await userEvent.clear(screen.getByLabelText("Legal / company name"));
    await userEvent.type(
      screen.getByLabelText("Legal / company name"),
      "Draft name",
    );
    mocks.profile.mockReturnValue({
      data: { ...profile, legal_name: "Other saved name", version: 3 },
      refetch: vi.fn(),
    });
    view.rerender(<BillingProfileCard />);
    expect(screen.getByLabelText("Legal / company name")).toHaveValue(
      "Draft name",
    );
    await userEvent.click(screen.getByRole("button", { name: "Discard" }));
    expect(screen.getByLabelText("Legal / company name")).toHaveValue(
      "Other saved name",
    );
  });
});


it("keeps a saved supplementary-character name intact when editing and saving details", async () => {
  const legalName = "\u{1F680}".repeat(150);
  mocks.profile.mockReturnValue({ data: { ...profile, legal_name: legalName }, isLoading: false, refetch: vi.fn() });
  render(<BillingProfileCard />);
  const name = screen.getByLabelText("Legal / company name");
  expect(name).toHaveValue(legalName);
  expect(name).toHaveAttribute("maxlength", "400");
  expect(screen.getByLabelText("Company registration / UEN (optional)")).toHaveAttribute("maxlength", "128");
  expect(screen.getByLabelText("City")).toHaveAttribute("maxlength", "200");
  expect(screen.getByLabelText("Postal code")).toHaveAttribute("maxlength", "64");
  expect(screen.getByLabelText("Country code")).toHaveAttribute("maxlength", "2");
  await userEvent.clear(screen.getByLabelText("GST / tax ID (optional)"));
  await userEvent.click(screen.getByRole("button", { name: "Save billing details" }));
  expect(mocks.update).toHaveBeenCalledWith({ customer_type: "company", legal_name: legalName, registration_number: "UEN", tax_id: null, address: profile.address });
  expect(name).toHaveValue(legalName);
});

it("validates the scalar cap when the native UTF-16 ceiling permits more BMP text", async () => {
  render(<BillingProfileCard />);
  fireEvent.change(screen.getByLabelText("Legal / company name"), { target: { value: "A".repeat(201) } });
  await userEvent.click(screen.getByRole("button", { name: "Save billing details" }));
  expect(mocks.update).not.toHaveBeenCalled();
  const name = screen.getByLabelText("Legal / company name");
  expect(name).toHaveAttribute("aria-invalid", "true");
  expect(name).toHaveAccessibleDescription(/200 characters/);
});

it("translates an existing legal-name error and lets the corrected draft save", async () => {
  render(<BillingProfileCard />);
  const name = screen.getByLabelText("Legal / company name");
  const save = screen.getByRole("button", { name: "Save billing details" });
  const overlong = "🚀".repeat(201);
  fireEvent.change(name, { target: { value: overlong } });
  await userEvent.click(save);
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
  await userEvent.click(save);
  expect(name).toHaveAccessibleDescription("請輸入公司法定名稱。");
  expect(mocks.update).not.toHaveBeenCalled();
  expect(mocks.sync).not.toHaveBeenCalled();
  expect(mocks.provision).not.toHaveBeenCalled();
  const corrected = "🚀".repeat(200);
  fireEvent.change(name, { target: { value: corrected } });
  await userEvent.click(save);
  expect(mocks.update).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ legal_name: corrected }));
  expect(name).toHaveAttribute("aria-invalid", "false");
});
