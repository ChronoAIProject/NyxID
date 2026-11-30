import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { ConsentsPage } from "./consents";

const deletedId = "79557a31-84f7-444a-b9f8-75be2f5baa5a";
const fixtures = vi.hoisted(() => ({ viewMode: "grid", services: true, restricted: false, revoke: vi.fn() }));

vi.mock("@tanstack/react-router", () => ({
  useRouterState: () => ({ tab: "apps" }),
  useNavigate: () => vi.fn(),
}));
vi.mock("@/components/shared/view-toggle", () => ({
  useViewMode: () => [fixtures.viewMode, vi.fn()],
  ViewToggle: () => null,
}));
vi.mock("@/hooks/use-consents", () => ({
  useMyConsents: () => ({
    data: { consents: [{
      id: "consent",
      client_id: "client",
      client_name: "Example app",
      scopes: "openid proxy",
      granted_at: "2026-11-11T00:00:00Z",
      expires_at: null,
      authorization: {
        status: "partially_authorized", machine_reason: "consent_machine_scope_missing",
        required_action: { kind: "reauthorize", start: "from_application" },
      },
      allowed_service_ids: ["active", deletedId, "paused", "authorized-id", "unnamed-id"],
      // Older replicas used the identifier as the placeholder's label.
      allowed_services: fixtures.services ? [
        { id: "active", label: "Example service", deleted: false },
        { id: deletedId, label: deletedId, deleted: true },
        { id: "paused", label: "Paused shared service", deleted: false, disabled: true },
        { id: "authorized-id", label: "owned-service-slug", deleted: false },
        { id: "unnamed-id", label: "—", deleted: false },
      ] : undefined,
    }, ...(fixtures.restricted ? [{
      id: "restricted-consent", client_id: "restricted-client", client_name: "NyxID staging",
      scopes: "openid", granted_at: "2026-11-11T00:00:00Z", expires_at: null,
      allow_all_services: false, allowed_service_ids: [], allowed_services: [],
      // Dedicated browser registration has no ordinary Machine status.
      authorization: undefined,
    }] : [])] },
  }),
  useRevokeConsent: () => ({ mutateAsync: fixtures.revoke }),
}));
vi.mock("@/components/shared/machine-grant-card", () => ({
  MachineGrantCard: () => null,
}));

afterEach(cleanup);
beforeEach(() => {
  fixtures.viewMode = "grid";
  fixtures.services = true;
  fixtures.restricted = false;
  fixtures.revoke.mockReset().mockResolvedValue({ message: "Consent revoked" });
});

it.each(["grid", "table"])("qualifies base consent and masks deleted services in the %s view and responsive cards", (mode) => {
  fixtures.viewMode = mode;
  const { container } = render(<ConsentsPage />);
  const copies = mode === "grid" ? 1 : 2;
  expect(screen.getAllByText("App consent granted")).toHaveLength(copies);
  expect(screen.getAllByText("App consent expiry")).toHaveLength(copies);
  expect(screen.getAllByText("Partially authorized")).toHaveLength(copies);
  expect(screen.getAllByText("Machine access omitted from consent")).toHaveLength(copies);
  expect(screen.getAllByText("How to reconnect")).toHaveLength(copies);
  expect(screen.getAllByText("Never")).toHaveLength(copies);
  expect(screen.getAllByText("Example service")).toHaveLength(copies);
  expect(screen.getAllByText("Deleted service")).toHaveLength(copies);
  expect(screen.getAllByText("Paused shared service (disabled)")).toHaveLength(copies);
  expect(screen.getAllByText("owned-service-slug")).toHaveLength(copies);
  expect(screen.getAllByText("Service details unavailable")).toHaveLength(copies);
  expect(container.innerHTML).not.toContain("unnamed-id");
  expect(container.innerHTML).not.toContain(deletedId);
});

it("shows when an older list response omits service details", () => {
  fixtures.viewMode = "grid";
  fixtures.services = false;
  render(<ConsentsPage />);
  expect(screen.getByText("Service details unavailable")).toBeInTheDocument();
});

it.each(["grid", "table"])("keeps the restricted staging label and disconnect alongside ordinary app status in %s", async (mode) => {
  fixtures.viewMode = mode;
  fixtures.restricted = true;
  render(<ConsentsPage />);
  const labels = screen.getAllByText("NyxID staging");
  expect(labels).toHaveLength(mode === "grid" ? 1 : 2);
  expect(screen.getAllByText("Partially authorized")).toHaveLength(mode === "grid" ? 1 : 2);
  for (const label of labels) {
    const entry = label.closest("tr") ?? label.parentElement;
    if (!entry) throw new Error("The staging label must belong to an app entry");
    expect(within(entry).queryByText("Unavailable")).not.toBeInTheDocument();
    expect(within(entry).queryByText("Partially authorized")).not.toBeInTheDocument();
    expect(within(entry).queryByText("How to reconnect")).not.toBeInTheDocument();
  }
  const [label] = labels;
  const card = label?.parentElement;
  if (!card) throw new Error("The staging app card must exist");
  fireEvent.click(within(card).getByRole("button", { name: "" }));
  const dialog = await screen.findByRole("dialog");
  expect(within(dialog).getByText(/NyxID staging/)).toBeInTheDocument();
  fireEvent.click(within(dialog).getByRole("button", { name: "Revoke Access" }));
  expect(fixtures.revoke).toHaveBeenCalledWith("restricted-client");
});
