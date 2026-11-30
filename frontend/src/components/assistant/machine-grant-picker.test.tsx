vi.mock("@tanstack/react-router", () => ({
  useRouter: () => undefined,
  Link: ({ to, search, children }: { to: string; search?: Record<string, string>; children: React.ReactNode }) => <a href={to + (search ? "?" + new URLSearchParams(search).toString() : "")}>{children}</a>,
}));
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { MachineGrantPicker } from "./machine-grant-picker";

const { nodes, logins } = vi.hoisted(() => ({ nodes: vi.fn(), logins: vi.fn() }));
vi.mock("@/hooks/use-nodes", () => ({ useNodes: nodes }));
vi.mock("@/hooks/use-saved-logins", () => ({ useSavedLogins: logins }));
beforeEach(() => {
  nodes.mockReturnValue({ data: [], error: null });
  logins.mockReturnValue({ data: [], error: null });
});

afterEach(cleanup);

it.each([
  ["machines", "Machines", "Pair a machine first, then grant it here."],
  ["logins", "Saved logins", "Save a login first, then grant it here."],
] as const)("tells the owner how to get a %s grant candidate instead of deferring to NyxBot", (kind, legend, hint) => {
  render(<MachineGrantPicker kind={kind} value={[]} onChange={vi.fn()} />);
  const group = screen.getByRole("group", { name: legend });
  expect(group).toHaveTextContent("None available.");
  expect(group).toHaveTextContent(hint);
  // A specialist you talk to directly reports missing access to you; nothing here says NyxBot steps in.
  expect(group).not.toHaveTextContent(/NyxBot/);
});

it("still lists an unavailable granted id so the owner can remove it", () => {
  render(<MachineGrantPicker kind="machines" value={["node-gone"]} onChange={vi.fn()} />);
  expect(screen.getByRole("checkbox", { name: "node-gone (unavailable)" })).toBeChecked();
  expect(screen.queryByText(/None available/)).not.toBeInTheDocument();
});

it.each(["machines", "logins"] as const)("shows %s loading and retry separately from the empty state without dropping selections", (kind) => {
  const query = kind === "machines" ? nodes : logins;
  query.mockReturnValue({ data: undefined, isPending: true });
  const view = render(<MachineGrantPicker kind={kind} value={["selected"]} onChange={vi.fn()} />);
  expect(screen.getByRole("status")).toHaveTextContent(/Loading/);
  expect(screen.queryByText("None available.")).toBeNull();
  expect(screen.getByRole("checkbox", { name: "selected (loading…)" })).toBeChecked();
  const refetch = vi.fn();
  query.mockReturnValue({ data: undefined, error: new Error("Unavailable"), refetch });
  view.rerender(<MachineGrantPicker kind={kind} value={["selected"]} onChange={vi.fn()} />);
  expect(screen.getByRole("alert")).toHaveTextContent("Your selections are kept.");
  expect(screen.queryByText("None available.")).toBeNull();
  fireEvent.click(screen.getByRole("button", { name: "Retry" }));
  expect(refetch).toHaveBeenCalledOnce();
  expect(screen.getByRole("checkbox", { name: "selected (could not load)" })).toBeChecked();
});

it("fetches only the requested inventory and keeps read-only retry available", () => {
  const refetch = vi.fn();
  nodes.mockReturnValue({ error: new Error("offline"), refetch });
  render(<MachineGrantPicker kind="machines" disabled value={["selected"]} onChange={vi.fn()} />);
  expect(nodes).toHaveBeenCalledWith({ enabled: true });
  expect(logins).toHaveBeenCalledWith("all", false);
  expect(screen.getByRole("checkbox", { name: "selected (could not load)" })).toBeDisabled();
  fireEvent.click(screen.getByRole("button", { name: "Retry" }));
  expect(refetch).toHaveBeenCalledOnce();
});
it("disambiguates saved logins by origin, username hint and confirmation", () => {
  logins.mockReturnValue({ data: [{ id: "work", label: "GitHub", allowed_origins: ["https://github.com"], username_hint: "w***", confirm_each_sign_in: true }] });
  render(<MachineGrantPicker kind="logins" value={[]} onChange={vi.fn()} />);
  expect(logins).toHaveBeenCalledWith("all", true);
  expect(nodes).toHaveBeenCalledWith({ enabled: false });
  expect(screen.getByRole("checkbox", { name: /GitHub/ })).toHaveTextContent("https://github.com · w*** · Confirms each sign-in");
});
