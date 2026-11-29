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
  Link: ({ children, to, search }: { children: React.ReactNode; to: string; search?: { agent?: string; details?: string } }) => <a href={`${to}${search?.agent ? `?agent=${search.agent}${search.details ? `&details=${search.details}` : ""}` : ""}`}>{children}</a>,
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
vi.mock("@/hooks/use-nyxbot-agents", () => ({
  useSetNyxBotAgentGrants: () => ({ mutateAsync: grant }),
  useNyxBotAgents: () => ({
    data: {
      agents: [
        {
          id: "specialist",
          name: "Coder",
          kind: "specialist",
          machines: ["node", "other"],
          services: ["github"],
          account_read: true,
        },
        {
          id: "read-only",
          name: "Shared specialist",
          kind: "specialist",
          can_maintain: false,
          machines: [],
        },
      ],
    },
  }),
}));
vi.mock("@/hooks/use-feature-flag", () => ({ useFeature: () => false }));
vi.mock("@/hooks/use-machine-access", () => ({
  useMachineAccess: () => ({ data: [{ node_id: "node", name: "Personal VM", revision: 7, can_edit: true, protocol_v2: true, mode: "selection_required", capabilities: {}, ceiling: {} }] }),
  useSetMachineAccess: () => ({}),
  useRequestMachineContext: () => ({}),
}));
afterEach(() => {
  cleanup();
  vi.clearAllMocks();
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
  expect(screen.getByRole("checkbox", { name: "Shared specialist" })).toBeDisabled();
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

it("opens the selected agent’s workspace controls inside machine settings", () => {
  render(<MachineSettings node={node} canManage />);
  fireEvent.click(screen.getByRole("button", { name: "Review Coder separation" }));
  expect(screen.getByRole("button", { name: "Back to machine settings" })).toBeVisible();
  expect(screen.getByRole("switch", { name: /I explicitly choose shared legacy/ })).toBeEnabled();
  expect(screen.getByRole("button", { name: "Request shared legacy owner approval" })).toBeDisabled();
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
