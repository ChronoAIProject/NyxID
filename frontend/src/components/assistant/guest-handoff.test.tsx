import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { GuestHandoff } from "./guest-handoff";

const { mutate, settings } = vi.hoisted(() => ({
  mutate: vi.fn(),
  settings: {
    enabled: true, eligible: true, failure: null,
    machines: [{ id: "node", name: "Machine" }],
    destination: { node_id: "node", directory: "/inbox", include_text: false },
  },
}));
vi.mock("@/hooks/use-guest-handoff", async (original) => ({
  ...(await original<typeof import("@/hooks/use-guest-handoff")>()),
  useGuestHandoff: () => ({ query: { data: settings }, update: { mutate, isPending: false, isError: false } }),
}));
afterEach(() => { cleanup(); mutate.mockClear(); settings.enabled = true; });

it("submits only the owner-selected destination and text setting", async () => {
  render(<GuestHandoff agentId="a" disabled={false} />);
  fireEvent.change(screen.getByLabelText("Existing folder"), { target: { value: "/receipts" } });
  fireEvent.click(screen.getByRole("switch"));
  const save = screen.getByRole("button", { name: "Save handoff" });
  await waitFor(() => expect(save).toBeEnabled());
  fireEvent.click(save);
  await waitFor(() => expect(mutate).toHaveBeenCalledWith({
    node_id: "node", directory: "/receipts", include_text: true,
  }));
});

it("keeps revocation available after rollout is disabled", () => {
  settings.enabled = false;
  render(<GuestHandoff agentId="a" disabled={false} />);
  expect(screen.queryByRole("button", { name: "Save handoff" })).toBeNull();
  fireEvent.click(screen.getByRole("button", { name: "Clear handoff" }));
  expect(mutate).toHaveBeenCalledWith(null);
});
