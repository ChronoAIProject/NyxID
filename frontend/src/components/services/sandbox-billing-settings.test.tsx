import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { SandboxBillingSettings } from "./sandbox-billing-settings";
const serviceId = "11111111-1111-4111-8111-111111111111";
const producerId = "22222222-2222-4222-8222-222222222222";
const rawProducerId = "33333333-3333-4333-8333-333333333333";
const mock = vi.hoisted(() => ({
  save: vi.fn(),
  settings: {
    service_id: "11111111-1111-4111-8111-111111111111",
    revision: 0,
    authorized_producer_service_account_id: null as string | null,
    standing_receiver_client_id: null as string | null,
    standing_low_limit_credits: null as string | null,
  },
  error: false,
}));
vi.mock("@/hooks/use-sandbox-billing-settings", () => ({
  useSandboxBillingSettings: () => ({
    data: mock.settings,
    isPending: false,
    isError: mock.error,
    refetch: vi.fn(),
  }),
  useUpdateSandboxBillingSettings: () => ({
    mutateAsync: mock.save,
    isPending: false,
  }),
}));
vi.mock("@/hooks/use-service-accounts", () => ({
  useServiceAccounts: () => ({
    data: {
      service_accounts: [
        {
          id: "22222222-2222-4222-8222-222222222222",
          name: "CMA producer",
          is_active: true,
          allowed_scopes: "proxy billing:sandbox:write",
        },
        {
          id: "33333333-3333-4333-8333-333333333333",
          name: "Raw producer",
          purpose: "general",
          is_active: true,
          allowed_scopes: " billing:sandbox-usage:read\t\n billing:sandbox-usage:write ",
        },
        {
          id: "raw-read-only",
          name: "Raw reader",
          purpose: "general",
          is_active: true,
          allowed_scopes: "billing:sandbox-usage:read",
        },
        {
          id: "raw-write-only",
          name: "Raw writer",
          purpose: "general",
          is_active: true,
          allowed_scopes: "billing:sandbox-usage:write",
        },
        {
          id: "similar-scope",
          name: "Similar scope",
          purpose: "general",
          is_active: true,
          allowed_scopes: "billing:sandbox-usage:read billing:sandbox-usage:write-other",
        },
        {
          id: "wildcard-scope",
          name: "Wildcard scope",
          purpose: "general",
          is_active: true,
          allowed_scopes: "billing:sandbox-usage:*",
        },
        {
          id: "inactive",
          name: "Inactive",
          purpose: "general",
          is_active: false,
          allowed_scopes: "billing:sandbox:write",
        },
        {
          id: "curator",
          name: "Curator",
          purpose: "curation",
          is_active: true,
          allowed_scopes: "billing:sandbox:write",
        },
        {
          id: "unscoped",
          name: "Unscoped",
          purpose: "general",
          is_active: true,
          allowed_scopes: "proxy",
        },
      ],
    },
    isPending: false,
    isError: false,
  }),
}));
vi.mock("@/hooks/use-admin-oauth-clients", () => ({
  useAdminOAuthClients: () => ({
    data: {
      clients: [
        {
          id: serviceId,
          client_name: "Standing receiver",
          identity_event_url: "https://example.test/receiver",
          is_active: true,
        },
        { id: producerId, client_name: "No receiver", is_active: true },
      ],
    },
  }),
}));
vi.mock("sonner", () => ({ toast: { success: vi.fn() } }));
describe("Sandbox billing producer settings", () => {
  beforeEach(() => {
    mock.error = false;
    mock.settings = {
      service_id: serviceId,
      revision: 0,
      authorized_producer_service_account_id: null,
      standing_receiver_client_id: null,
      standing_low_limit_credits: null,
    };
    mock.save.mockReset();
  });
  it("selects only eligible accounts and saves with the loaded revision", async () => {
    mock.save.mockResolvedValue({
      ...mock.settings,
      revision: 1,
      authorized_producer_service_account_id: producerId,
    });
    render(<SandboxBillingSettings serviceId={serviceId} />);
    const save = screen.getByRole("button", { name: "Save Sandbox settings" });
    expect(save).toBeDisabled();
    expect(
      screen.queryByRole("option", { name: /Inactive|Curator|Unscoped/ }),
    ).not.toBeInTheDocument();
    fireEvent.change(
      screen.getByLabelText("Authorized producer service account"),
      { target: { value: producerId } },
    );
    await waitFor(() => expect(save).toBeEnabled());
    await userEvent.click(save);
    await waitFor(() =>
      expect(mock.save).toHaveBeenCalledWith({
        authorized_producer_service_account_id: producerId,
        expected_revision: 0,
      }),
    );
    await waitFor(() => expect(save).toBeDisabled());
    expect(
      screen.getByRole("link", { name: /Billing Settings/ }),
    ).toHaveAttribute("href", "/admin/billing?tab=settings");
  });
  it("saves a raw-only producer with both scopes and the loaded revision", async () => {
    const user = userEvent.setup();
    mock.settings = { ...mock.settings, revision: 7 };
    mock.save.mockResolvedValue({
      ...mock.settings,
      revision: 8,
      authorized_producer_service_account_id: rawProducerId,
    });
    render(<SandboxBillingSettings serviceId={serviceId} />);
    expect(screen.getByRole("option", { name: /CMA producer/ })).toBeInTheDocument();
    expect(screen.getByRole("option", { name: /Raw producer/ })).toBeInTheDocument();
    expect(
      screen.queryByRole("option", { name: /Raw reader|Raw writer|Similar scope|Wildcard scope/ }),
    ).not.toBeInTheDocument();
    await user.selectOptions(
      screen.getByLabelText("Authorized producer service account"),
      rawProducerId,
    );
    await user.click(screen.getByRole("button", { name: "Save Sandbox settings" }));
    await waitFor(() =>
      expect(mock.save).toHaveBeenCalledWith({
        authorized_producer_service_account_id: rawProducerId,
        expected_revision: 7,
      }),
    );
  });
  it("clears explicitly and displays a retained-window refusal", async () => {
    mock.settings = {
      ...mock.settings,
      revision: 4,
      authorized_producer_service_account_id: producerId,
    };
    mock.save.mockRejectedValue(
      new Error(
        "Submit evidence for funded Sandbox windows before changing the producer",
      ),
    );
    render(<SandboxBillingSettings serviceId={serviceId} />);
    fireEvent.change(
      screen.getByLabelText("Authorized producer service account"),
      { target: { value: "" } },
    );
    await userEvent.click(
      screen.getByRole("button", { name: "Save Sandbox settings" }),
    );
    await waitFor(() =>
      expect(mock.save).toHaveBeenCalledWith({
        authorized_producer_service_account_id: null,
        expected_revision: 4,
      }),
    );
    expect(
      await screen.findByText(
        /Submit evidence for funded Sandbox windows before changing/,
      ),
    ).toBeInTheDocument();
  });
  it("blocks a stale draft until the changed settings are reloaded", async () => {
    const view = render(<SandboxBillingSettings serviceId={serviceId} />);
    fireEvent.change(
      screen.getByLabelText("Authorized producer service account"),
      { target: { value: producerId } },
    );
    mock.settings = { ...mock.settings, revision: 1 };
    view.rerender(<SandboxBillingSettings serviceId={serviceId} />);
    expect(
      screen.getByRole("button", { name: "Save Sandbox settings" }),
    ).toBeDisabled();
    expect(mock.save).not.toHaveBeenCalled();
  });
  it("explains the producer and limit requirements when a receiver is selected", async () => {
    const user = userEvent.setup();
    render(<SandboxBillingSettings serviceId={serviceId} />);
    await user.selectOptions(screen.getByLabelText("Credit standing receiver"), serviceId);
    expect(await screen.findByText("Select a producer before enabling credit standing.")).toBeVisible();
    expect(await screen.findByText("Set a low credit limit before enabling credit standing.")).toBeVisible();
    await user.selectOptions(screen.getByLabelText("Authorized producer service account"), producerId);
    expect(await screen.findByText("Choose a producer with billing:sandbox-usage:read.")).toBeVisible();
    expect(screen.getByRole("button", { name: "Save Sandbox settings" })).toBeDisabled();
    expect(mock.save).not.toHaveBeenCalled();
  });
  it("requires a positive exact limit for the selected receiver", async () => {
    const user = userEvent.setup();
    mock.settings.authorized_producer_service_account_id = rawProducerId;
    mock.save.mockResolvedValue({
      ...mock.settings,
      standing_receiver_client_id: serviceId,
      standing_low_limit_credits: "0.000000000001",
      revision: 1,
    });
    render(<SandboxBillingSettings serviceId={serviceId} />);
    expect(screen.queryByRole("option", { name: /No receiver/ })).toBeNull();
    const save = screen.getByRole("button", { name: "Save Sandbox settings" });
    await user.selectOptions(screen.getByLabelText("Credit standing receiver"), serviceId);
    const limit = screen.getByLabelText("Low credit limit (credits)");
    for (const value of ["0", "-1", "0.0000000000001"]) {
      fireEvent.change(limit, { target: { value } });
      expect(save).toBeDisabled();
    }
    fireEvent.change(limit, { target: { value: "0.000000000001" } });
    await waitFor(() => expect(save).toBeEnabled());
    await user.click(save);
    expect(mock.save).toHaveBeenCalledWith({
      authorized_producer_service_account_id: rawProducerId,
      standing_receiver_client_id: serviceId,
      standing_low_limit_credits: "0.000000000001",
      expected_revision: 0,
    });
  });
  it("clears standing without changing the saved limit or producer", async () => {
    const user = userEvent.setup();
    mock.settings = {
      ...mock.settings,
      authorized_producer_service_account_id: rawProducerId,
      standing_receiver_client_id: serviceId,
      standing_low_limit_credits: "3.125",
    };
    mock.save.mockResolvedValue({
      ...mock.settings, standing_receiver_client_id: null, revision: 1,
    });
    render(<SandboxBillingSettings serviceId={serviceId} />);
    expect(screen.getByLabelText("Low credit limit (credits)")).toHaveValue("3.125");
    await user.selectOptions(screen.getByLabelText("Credit standing receiver"), "");
    await user.click(screen.getByRole("button", { name: "Save Sandbox settings" }));
    expect(mock.save).toHaveBeenCalledWith({
      authorized_producer_service_account_id: rawProducerId,
      standing_receiver_client_id: null,
      expected_revision: 0,
    });
  });
  it("does not offer an editor when settings cannot be loaded", () => {
    mock.error = true;
    render(<SandboxBillingSettings serviceId={serviceId} />);
    expect(screen.getByRole("alert")).toHaveTextContent(
      "Could not load Sandbox settings",
    );
    expect(
      screen.queryByRole("button", { name: "Save Sandbox settings" }),
    ).not.toBeInTheDocument();
  });
});
