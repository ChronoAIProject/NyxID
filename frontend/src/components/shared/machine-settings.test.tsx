import { confirmChanges } from "@/test-helpers/confirm-changes";
import {
  cleanup,
  fireEvent,
  render,
  screen,
  waitFor,
} from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { MachineSettings, MachineNodeOverview } from "./machine-settings";
import type { NodeInfo } from "@/types/nodes";
const save = vi.hoisted(() => vi.fn());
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
  render(<MachineNodeOverview node={{ ...node, machine: { ...node.machine!, computer: false, browser: false,
    separated: { available: false, landlock_abi: 8, reason: "separated_requires_managed_browser" },
  } }} />);
  expect(screen.getByText(/Agents configured for Shared legacy can run granted commands/)).toBeInTheDocument();
  expect(screen.getByText(/Browser permissions are not required/)).toBeInTheDocument();
  expect(
    screen.queryByText("separated_requires_managed_browser"),
  ).not.toBeInTheDocument();
  const setup = screen.getByRole("region", { name: "Set up remote desktop" });
  expect(setup).toHaveTextContent("nyxid node machine enable --browser");
  expect(setup).toHaveTextContent("nyxid node daemon restart");
  expect(setup).toHaveTextContent("Screen Recording and Accessibility");
  expect(screen.queryByRole("link", { name: "Open live desktop" })).not.toBeInTheDocument();
});

it("keeps a browser-only desktop openable and explains missing macOS permissions", () => {
  render(<MachineNodeOverview node={{
    ...node,
    machine: {
      ...node.machine!,
      browser: true,
      computer: false,
      computer_ready: false,
      computer_permissions: { screen_recording: false, accessibility: true },
    },
  }} />);
  expect(screen.getByRole("link", { name: "Open live desktop" })).toBeInTheDocument();
  expect(screen.queryByRole("region", { name: "Set up remote desktop" })).not.toBeInTheDocument();
  expect(screen.getByText(/Screen Recording: not granted/)).toBeInTheDocument();
  expect(screen.getByText(/System Settings → Privacy & Security/)).toBeInTheDocument();
});

it("uses container setup instructions for a Docker node", () => {
  render(<MachineNodeOverview node={{
    ...node,
    machine: {
      ...node.machine!,
      browser: false,
      computer: false,
      os: "linux",
      installation: "container",
    },
  }} />);
  const setup = screen.getByRole("region", { name: "Set up remote desktop" });
  expect(setup).toHaveTextContent(/mounted configuration, then restart the container/);
  expect(setup).not.toHaveTextContent("nyxid node daemon restart");
});

it("keeps the non-isolated shell warning visible to readers", () => {
  render(<MachineNodeOverview node={node} />);
  expect(screen.getByText("Not isolated")).toBeInTheDocument();
  expect(
    screen.getByText(/stored credentials, signing secret and node token/),
  ).toBeInTheDocument();
});
it("does not label separated machines as non-isolated", () => {
  render(
    <MachineNodeOverview
      node={{
        ...node,
        machine: {
          ...node.machine!,
          browser_isolated: true,
          commands_isolated: true,
        },
      }}
    />,
  );
  expect(screen.queryByText("Not isolated")).not.toBeInTheDocument();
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
