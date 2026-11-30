import { confirmChanges } from "@/test-helpers/confirm-changes";
import {
  cleanup,
  fireEvent,
  render,
  screen,
  waitFor,
} from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { MachineSettings } from "./machine-settings";
import type { NodeInfo } from "@/types/nodes";
const save = vi.hoisted(() => vi.fn());
const grant = vi.hoisted(() => vi.fn());
vi.mock("@tanstack/react-router", () => ({
  Link: ({ children, to, search }: { children: React.ReactNode; to: string; search?: { agent?: string; details?: string; machine?: string } }) => <a href={`${to}${search?.agent ? `?agent=${search.agent}${search.details ? `&details=${search.details}` : ""}${search.machine ? `&machine=${search.machine}` : ""}` : ""}`}>{children}</a>,
}));
vi.mock("@/hooks/use-machines", () => ({
  useVerifiedUpdaterImage: () => ({
    data: {
      version: "0.41.0",
      image:
        "ghcr.io/chronoaiproject/nyxid/nyxid-machine-updater@sha256:" +
        "ab".repeat(32),
    },
  }),
  useMachineSettings: () => ({ mutateAsync: save }),
  useMachineUpdatePolicy: () => ({ mutateAsync: vi.fn() }),
}));
const { agentRows } = vi.hoisted(() => ({ agentRows: { current: undefined as Record<string, unknown>[] | undefined, error: null as Error | null, refetch: vi.fn() } }));
vi.mock("@/hooks/use-nyxbot-agents", () => ({
  useSetNyxBotAgentGrants: () => ({ mutateAsync: grant }),
  useNyxBotAgents: () => ({
    error: agentRows.error, refetch: agentRows.refetch,
    data: {
      agents: agentRows.current ?? [
        {
          id: "specialist",
          name: "Coder",
          kind: "specialist",
          machines: ["node", "other"],
          services: ["github"],
          account_read: true,
        },
      ],
    },
  }),
}));
afterEach(() => {
  cleanup();
  vi.clearAllMocks();
  agentRows.current = undefined;
  agentRows.error = null;
});
const node = {
  id: "node",
  machine_confirm: "none",
  allow_single_user_saved_logins: false,
  machine: {
    shell: true,
    files: true,
    computer: true,
    roots: ["/workspace"],
    os: "macos",
    arch: "arm64",
    browser_isolated: false,
    commands_isolated: false,
    computer_ready: true,
    cua_version: "0.30.4",
    computer_mode: "standard",
  },
} as NodeInfo;
it("requires the owner to acknowledge the single-user warning before enabling filling", async () => {
  render(<MachineSettings node={node} canManage />);
  expect(screen.getByRole("checkbox", { name: "Coder" })).toBeChecked();
  expect(
    screen.getByText(/prompt-injected agent could read/),
  ).toBeInTheDocument();
  fireEvent.click(
    screen.getByRole("switch", {
      name: "Allow saved-login typing on this machine",
    }),
  );
  expect(
    screen.getByRole("button", { name: "Save changes" }),
  ).toBeDisabled();
  fireEvent.click(
    screen.getByRole("switch", {
      name: "I understand the shared-user risk and allow typing.",
    }),
  );
  fireEvent.click(
    screen.getByRole("button", { name: "Save changes" }),
  );
  await confirmChanges();
  await waitFor(() =>
    expect(save).toHaveBeenCalledWith({
      machine_confirm: "none",
      allow_single_user_saved_logins: true,
      acknowledge_single_user_risk: true,
    }),
  );
});
it("does not expose owner settings to a reader", () => {
  render(<MachineSettings node={node} canManage={false} />);
  expect(screen.queryByRole("checkbox")).not.toBeInTheDocument();
  expect(
    screen.queryByRole("button", { name: "Save changes" }),
  ).not.toBeInTheDocument();
});

it("explains configured shared access on a headless machine without a browser toggle", () => {
  render(<MachineSettings node={{ ...node, machine: { ...node.machine!, computer: false, browser: false,
    separated: { available: false, landlock_abi: 8, reason: "separated_requires_managed_browser" },
  } }} canManage />);
  expect(screen.getByText(/Agents configured for Shared legacy can run granted commands/)).toBeInTheDocument();
  expect(screen.getByText(/Browser permissions are not required/)).toBeInTheDocument();
  expect(
    screen.queryByText("separated_requires_managed_browser"),
  ).not.toBeInTheDocument();
  expect(screen.queryByText("Live desktop")).not.toBeInTheDocument();
});

it("keeps the non-isolated shell warning visible to readers", () => {
  render(<MachineSettings node={node} canManage={false} />);
  expect(screen.getByText("Not isolated")).toBeInTheDocument();
  expect(
    screen.getByText(/stored credentials, signing secret and node token/),
  ).toBeInTheDocument();
});
it("does not label separated machines as non-isolated", () => {
  render(
    <MachineSettings
      node={{
        ...node,
        machine: {
          ...node.machine!,
          browser_isolated: true,
          commands_isolated: true,
        },
      }}
      canManage
    />,
  );
  expect(screen.queryByText("Not isolated")).not.toBeInTheDocument();
});

it("changes one machine grant while preserving the specialist services and other machines", async () => {
  render(<MachineSettings node={node} canManage />);
  fireEvent.click(screen.getByRole("checkbox", { name: "Coder" }));
  expect(grant).not.toHaveBeenCalled();
  fireEvent.click(
    screen.getByRole("button", { name: "Save changes" }),
  );
  await confirmChanges();
  await waitFor(() =>
    expect(grant).toHaveBeenCalledWith({
      id: "specialist",
      services: ["github"],
      account_read: true,
      machines: ["other"],
    }),
  );
  expect(grant.mock.calls[0]?.[0]).not.toHaveProperty("logins");
  expect(grant.mock.calls[0]?.[0]).not.toHaveProperty("guest_access");
});

it("makes missing selection recoverable from the machine settings link", () => {
  render(<MachineSettings node={node} canManage />);
  expect(screen.getByRole("link", { name: "Review Coder separation" })).toHaveAttribute("href", "/assistant?agent=specialist&details=grants&machine=node");
  expect(screen.getByText(/New assignments need a recorded choice and confirmed support/)).toBeInTheDocument();
  expect(screen.getByText(/may read node tokens, signing secrets and stored credentials/)).toBeInTheDocument();
});

it("keeps a failed grant dirty after settings save, and retries only that grant", async () => {
  save.mockResolvedValue(undefined);
  grant.mockRejectedValueOnce(new Error("Grant revision changed"));
  render(<MachineSettings node={node} canManage />);
  fireEvent.click(screen.getByRole("checkbox", { name: "Coder" }));
  fireEvent.click(
    screen.getByRole("switch", {
      name: "Allow saved-login typing on this machine",
    }),
  );
  fireEvent.click(
    screen.getByRole("switch", {
      name: "I understand the shared-user risk and allow typing.",
    }),
  );
  fireEvent.click(
    screen.getByRole("button", { name: "Save changes" }),
  );
  await confirmChanges();
  expect(await screen.findByRole("alert")).toHaveTextContent("Grant revision changed");
  expect(save).toHaveBeenCalledTimes(1);
  expect(grant).toHaveBeenCalledTimes(1);
  expect(save.mock.invocationCallOrder[0]).toBeLessThan(grant.mock.invocationCallOrder[0]!);
  expect(screen.getByRole("checkbox", { name: "Coder" })).not.toBeChecked();
  grant.mockResolvedValueOnce(undefined);
  fireEvent.click(
    screen.getByRole("button", { name: "Save changes" }),
  );
  await confirmChanges();
  await waitFor(() => expect(screen.queryByRole("region", { name: "Unsaved changes" })).not.toBeInTheDocument());
  expect(save).toHaveBeenCalledTimes(1);
  expect(grant).toHaveBeenCalledTimes(2);
});

it("offers only maintainable specialists with a compatible owner for machine assignment", () => {
  agentRows.current = [
    { id: "personal", name: "Personal coder", kind: "specialist", status: "idle", services: [], account_read: false },
    { id: "shared", name: "Shared coder", kind: "specialist", share_role: "manager", services: [], account_read: false },
    { id: "reader", name: "Read only coder", kind: "specialist", can_maintain: false, services: [], account_read: false },
    { id: "org", name: "Organization coder", kind: "specialist", owner_kind: "org", owner_id: "team", services: [], account_read: false },
  ];
  render(<MachineSettings node={node} canManage />);
  expect(screen.getByRole("checkbox", { name: "Personal coder" })).toBeInTheDocument();
  for (const name of ["Shared coder", "Read only coder", "Organization coder"]) expect(screen.queryByRole("checkbox", { name })).toBeNull();
});

it("refreshes pristine settings and retains a dirty confirmation choice", async () => {
  const view = render(<MachineSettings node={node} canManage />);
  const confirmation = screen.getByRole("combobox", { name: "Owner confirmation" });
  view.rerender(<MachineSettings node={{ ...node, machine_confirm: "all" }} canManage />);
  await waitFor(() => expect(confirmation).toHaveTextContent("Confirm every operation"));
  const user = (await import("@testing-library/user-event")).default.setup();
  await user.click(confirmation);
  await user.click(screen.getByRole("option", { name: "Confirm changes" }));
  view.rerender(<MachineSettings node={{ ...node, machine_confirm: "none" }} canManage />);
  expect(confirmation).toHaveTextContent("Confirm changes");
});

it("shows one agent read error with a retry action", () => {
  agentRows.error = new Error("Unavailable");
  render(<MachineSettings node={node} canManage />);
  expect(screen.getAllByText("Agent assignments could not be loaded.")).toHaveLength(1);
  fireEvent.click(screen.getByRole("button", { name: "Retry" }));
  expect(agentRows.refetch).toHaveBeenCalledOnce();
});
it("distinguishes ineligible specialists from an empty agent roster", () => {
  agentRows.current = [{ id: "shared", name: "Shared colleague", kind: "specialist", status: "idle", share_role: "user" }];
  render(<MachineSettings node={node} canManage />);
  expect(screen.getByText("No eligible specialists for this machine")).toBeVisible();
  expect(screen.queryByText("No specialists yet")).toBeNull();
  expect(screen.queryByRole("button", { name: "Create a specialist" })).toBeNull();
});
