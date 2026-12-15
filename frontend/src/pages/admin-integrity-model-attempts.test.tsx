import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, expect, it, vi } from "vitest";
import { AdminIntegrityPage } from "./admin-integrity";

const state = vi.hoisted(() => ({ role: "admin", get: vi.fn(), post: vi.fn() }));
vi.mock("@/lib/api-client", () => ({ api: { get: state.get, post: state.post } }));
vi.mock("@/stores/auth-store", () => ({
  useAuthStore: (select: (value: { user: { role: string } }) => unknown) =>
    select({ user: { role: state.role } }),
}));

const attempt = {
  attempt_id: "00000000-0000-4000-8000-000000000001",
  reason: "missing_or_invalid_final_evidence",
  public_model: "nyxid/example",
  provider_status: 200,
  status: "over_cap",
  held_credits: "5.818",
  age_seconds: 432000,
};

function openIntegrity(role: string) {
  state.role = role;
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  state.get.mockImplementation(async (path: string) => {
    if (path === "/admin/chain-verification") {
      return {
        chains: [],
        startup_diagnostics: state.post.mock.calls.length ? [] : [{
          code: "platform_model_usage_pending",
          summary: "Platform model consumption needs review",
          detail: "Above five credits: 1.",
          remediation: "Check authoritative evidence.",
          severity: "action",
          detected_at: "2026-11-17T01:00:00Z",
        }],
      };
    }
    return {
      items: [attempt, { ...attempt, attempt_id: "other", status: "waiting" }],
      next_cursor: null,
    };
  });
  state.post.mockResolvedValue({ attempt_id: attempt.attempt_id, held_credits: "5.818" });
  render(<QueryClientProvider client={client}><AdminIntegrityPage /></QueryClientProvider>);
}

afterEach(() => {
  cleanup();
  vi.clearAllMocks();
});

it("reviews only held attempts, requires a reason and refreshes Integrity", async () => {
  const user = userEvent.setup();
  openIntegrity("admin");
  await user.click(await screen.findByRole("button", { name: "Write off" }));
  expect(state.get).toHaveBeenCalledWith("/admin/billing/model-attempts");
  const dialog = within(screen.getByRole("dialog"));
  expect(dialog.getByText(attempt.attempt_id)).toBeVisible();
  expect(dialog.getByText(/missing_or_invalid_final_evidence/)).toBeVisible();
  expect(dialog.getByText(/5.818 credits held.*432000 seconds old/)).toBeVisible();
  const confirm = dialog.getByRole("button", { name: "Write off" });
  const reason = dialog.getByLabelText("Write-off reason");
  await user.type(reason, "   ");
  expect(confirm).toBeDisabled();
  await user.type(reason, "Review complete");
  await user.click(confirm);
  await waitFor(() => expect(state.post).toHaveBeenCalledWith(
    `/admin/billing/model-attempts/${attempt.attempt_id}/write-off`, { reason: "Review complete" },
  ));
  await waitFor(() => expect(screen.queryByText("Startup diagnostics")).not.toBeInTheDocument());
});

it("keeps the diagnostic read-only for operators", async () => {
  openIntegrity("operator");
  expect(await screen.findByText("Platform model consumption needs review")).toBeVisible();
  expect(screen.queryByRole("button", { name: "Write off" })).not.toBeInTheDocument();
  expect(state.get).not.toHaveBeenCalledWith("/admin/billing/model-attempts");
});
