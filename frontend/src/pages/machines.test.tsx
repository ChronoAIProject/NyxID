import { createMemoryHistory, createRootRoute, createRoute, createRouter, RouterProvider } from "@tanstack/react-router";
import { parseMachinesSearch } from "@/lib/machine-search";
import { act, cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, expect, it, vi } from "vitest";
import { MachinesPage } from "./machines";
import { MachineSummary } from "@/components/shared/machine-summary";
import { useAuthStore } from "@/stores/auth-store";
import type { NodeInfo } from "@/types/nodes";
import { TooltipProvider } from "@/components/ui/tooltip";

import en from "@/i18n/locales/app/machines/en.json";
import zhCN from "@/i18n/locales/app/machines/zh-CN.json";
import zhTW from "@/i18n/locales/app/machines/zh-TW.json";

vi.mock("@/hooks/use-machines", () => ({
  useVerifiedUpdaterImage: () => ({
    data: {
      version: "0.41.0",
      image:
        "ghcr.io/chronoaiproject/nyxid/nyxid-machine-updater@sha256:" +
        "ab".repeat(32),
    },
  }),
  useMachineUpdates: () => ({ data: [] }),
}));
vi.mock("@/hooks/use-nodes", () => ({ useNodes: () => ({ data: nodes }) }));
vi.mock("@/hooks/use-orgs", () => ({
  useOrg: () => ({ data: undefined }),
  useOrgs: () => ({
    data: [
      { id: "org-admin", your_role: "admin" },
      { id: "org-member", your_role: "member" },
    ],
  }),
}));
vi.mock("@/components/shared/machine-settings", () => ({
  MachineNodeOverview: ({ node }: { node: NodeInfo }) => <p>Overview for {node.name}</p>,
  MachineSettings: ({ node }: { node: NodeInfo }) => (
    <p>Settings form for {node.name}</p>
  ),
}));
vi.mock("@/pages/saved-logins", () => ({
  SavedLoginsPage: () => <h2>Write-only saved logins</h2>,
}));
vi.mock("@/components/shared/machine-activity", () => ({ MachineActivity: () => <p>Machine activity</p> }));
vi.mock("@/components/machines/machine-agent-access", () => ({ MachineAgentAccess: () => <p>Machine access</p> }));
const base = {
  id: "machine",
  name: "My VM",
  owner: { id: "me", kind: "user", display_name: "Me" },
  status: "online",
  is_connected: true,
  machine: {
    shell: true,
    files: true,
    computer: true,
    computer_ready: true,
    browser_isolated: false,
    commands_isolated: false,
    roots: ["/workspace"],
    os: "linux",
    arch: "arm64",
  },
} as NodeInfo;
const nodes = [
  base,
  { ...base, id: "files-browser", name: "Browser VM", machine: { ...base.machine!, computer: false, shell: false, browser: true, computer_ready: false, commands_isolated: true } },
  {
    ...base,
    id: "org",
    name: "Team VM",
    owner: { id: "org-admin", kind: "org", display_name: "Team" },
    is_connected: false,
  },
  {
    ...base,
    id: "member",
    name: "Not administered",
    owner: { id: "org-member", kind: "org", display_name: "Team" },
  },
  {
    ...base,
    id: "other",
    name: "Someone else's",
    owner: { id: "another", kind: "user", display_name: "Another" },
  },
  { ...base, id: "credential", name: "Credential-only", machine: null },
  {
    ...base,
    id: "hosted-not-listed",
    name: "Hosted node awaiting list",
    metadata: {
      provisioning_source: "remote_machine",
      agent_version: null,
      os: "linux",
      arch: null,
      ip_address: null,
    },
  },
];
const auth = useAuthStore.getState();
afterEach(() => {
  cleanup();
  useAuthStore.setState(auth);
  vi.clearAllMocks();
});
async function show(path = "/assistant/machines") {
  useAuthStore.setState({
    user: {
      ...auth.user!,
      id: "me",
      capabilities: {
        enabled_features: [],
      },
    },
    isAuthenticated: true,
    isLoading: false,
  });
  const root = createRootRoute();
  const machines = createRoute({ getParentRoute: () => root, path: "/assistant/machines", validateSearch: parseMachinesSearch, component: MachinesPage });
  const setup = createRoute({ getParentRoute: () => root, path: "/assistant/machines/new", component: () => null });
  const summary = createRoute({ getParentRoute: () => root, path: "/summary", component: () => <MachineSummary node={base} /> });
  const history = createMemoryHistory({ initialEntries: [path] });
  const router = createRouter({ routeTree: root.addChildren([machines, setup, summary]), history });
  await router.load();
  const view = render(<TooltipProvider><RouterProvider router={router} /></TooltipProvider>);
  return { router, history, view };
}

it("lists usable machines with connection and isolation state and opens their settings sheet", async () => {
  const { history } = await show();
  expect(screen.getByText("My VM")).toBeInTheDocument();
  expect(screen.getByText("Team VM")).toBeInTheDocument();
  expect(screen.queryByText("Not administered")).not.toBeInTheDocument();
  expect(screen.queryByText("Someone else's")).not.toBeInTheDocument();
  expect(screen.queryByText("Credential-only")).not.toBeInTheDocument();
  expect(
    screen.queryByText("Hosted node awaiting list"),
  ).not.toBeInTheDocument();
  expect(screen.getAllByText("Not isolated")).toHaveLength(2);
  expect(screen.getByText(/Team · Disconnected/)).toBeInTheDocument();
  expect(
    screen.getAllByRole("link", { name: "Watch / Take over desktop" })[0],
  ).toHaveAttribute("href", "/assistant/machines/machine/desktop");
  await userEvent.click(
    screen.getByRole("button", { name: "Details for My VM" }),
  );
  const detail = screen.getByRole("dialog", { name: "Machine details" });
  expect(detail).toHaveAccessibleDescription("Overview, access, activity and settings for this machine.");
  expect(within(detail).getByText("Overview for My VM")).toBeVisible();
  expect(within(detail).getAllByRole("tab").map((tab) => tab.textContent)).toEqual([
    "Overview", "Access", "Activity", "Settings and rules",
  ]);
  await userEvent.click(within(detail).getByRole("tab", { name: "Settings and rules" }));
  expect(
    within(screen.getByRole("dialog")).getByText("Settings form for My VM"),
  ).toBeInTheDocument();
  await userEvent.click(screen.getByRole("button", { name: "Close" }));
  await userEvent.click(screen.getByRole("button", { name: "Add a machine" }));
  expect(history.location.pathname).toBe("/assistant/machines/new");
});

it("opens the saved-login manager from the tab query and keeps tab navigation shareable", async () => {
  const { history } = await show("/assistant/machines?tab=logins");
  expect(
    screen.getByRole("heading", { name: "Write-only saved logins" }),
  ).toBeInTheDocument();
  await userEvent.click(screen.getByRole("tab", { name: "Machines" }));
  expect(history.location.href).toBe("/assistant/machines");
});

it("Studio machine details are read-only and link to the assistant", async () => {
  await show("/summary");
  expect(
    screen.getByRole("link", { name: "Manage in Assistant → Machines" }),
  ).toHaveAttribute("href", "/assistant/machines?machine=machine");
  expect(
    screen.getByText(/stored credentials, signing secret and node token/),
  ).toBeInTheDocument();
  expect(screen.queryByRole("checkbox")).not.toBeInTheDocument();
  expect(screen.queryByRole("combobox")).not.toBeInTheDocument();
});

it("opens a guided-update machine link even when the machines page is already mounted", async () => {
  const { router } = await show();
  await act(() => router.navigate({ to: "/assistant/machines", search: { machine: "machine", section: "settings" } }));
  expect(
    within(screen.getByRole("dialog")).getByText("Settings form for My VM"),
  ).toBeInTheDocument();
  await act(() => router.navigate({ to: "/assistant/machines", search: { machine: "org", section: "settings" } }));
  expect(
    within(screen.getByRole("dialog")).getByText("Settings form for Team VM"),
  ).toBeInTheDocument();
});

it("lists connected machines with personal and organization labels and a shared setup entry", async () => {
  const { history } = await show();
  const personal = screen.getByRole("article", { name: "My VM" });
  expect(within(personal).getByText("Personal connection")).toBeVisible();
  expect(within(screen.getByRole("article", { name: "Team VM" })).getByText("Organization connection")).toBeVisible();
  expect(within(personal).getByRole("button", { name: "Details for My VM" })).toBeVisible();
  expect(screen.queryByRole("button", { name: "Create remote machine" })).not.toBeInTheDocument();
  await userEvent.click(screen.getByRole("button", { name: "Add a machine" }));
  expect(history.location.pathname).toBe("/assistant/machines/new");
});

it("uses a disabled desktop button for a disconnected machine and keeps its name in the identity row", async () => {
  await show();
  const card = screen.getByText("Team VM").closest("article")!;
  expect(within(card).getByRole("button", { name: "Watch / Take over desktop" })).toBeDisabled();
  expect(within(card).queryByRole("link", { name: "Watch / Take over desktop" })).toBeNull();
  expect(within(card).getByRole("heading", { name: "Team VM" }).parentElement).toHaveTextContent("Offline");
  expect(within(card).getByRole("heading", { name: "Team VM" }).parentElement).not.toHaveTextContent("Sharing set per agent");
});

it("shows a permission status message for an organization member node without opening a settings dialog", async () => {
  await show("/assistant/machines?machine=member");
  expect(screen.getByText("This machine is available to you, but its settings require the owner or an organization admin.")).toHaveAttribute("role", "status");
  expect(screen.queryByRole("dialog")).toBeNull();
});

it("describes owner-managed computers, VMs and containers in each Machines catalog", async () => {
  await show();
  const subtitle = "Connect your own computers, VMs or Docker containers for your agents to work on.";
  expect(screen.getByText(subtitle)).toBeVisible();
  for (const [catalog, owner] of [[en, "your own"], [zhCN, "自己的电脑"], [zhTW, "自己的電腦"]] as const) {
    expect(catalog[subtitle]).toContain(owner);
    expect(catalog).not.toHaveProperty(["Manage connected computers and machines hosted by NyxID."]);
  }
});

it.each(["Overview", "Activity"])("returns keyboard focus to the invoking machine after Escape from %s", async (section) => {
  await show();
  const user = userEvent.setup();
  const opener = screen.getByRole("button", { name: "Details for Team VM" });
  opener.focus();
  await user.keyboard("{Enter}");
  const overview = screen.getByRole("tab", { name: "Overview" });
  overview.focus();
  if (section === "Activity") {
    await user.keyboard("{ArrowRight}{ArrowRight}");
    await waitFor(() => expect(screen.getByRole("tab", { name: section })).toHaveAttribute("aria-selected", "true"));
  }
  await user.keyboard("{Escape}");
  await waitFor(() => expect(opener).toHaveFocus());
});

it.each([["Access", "access"], ["Settings and rules", "settings"]])("shares the selected %s section without adding a history entry", async (label, section) => {
  const { history, view } = await show();
  await userEvent.click(within(screen.getByRole("article", { name: "My VM" })).getByRole("button", { name: "Activity" }));
  expect(screen.getByRole("tab", { name: "Activity" })).toHaveAttribute("aria-selected", "true");
  const entries = history.length;
  await userEvent.click(screen.getByRole("tab", { name: label }));
  const url = new URL(history.location.href, "http://localhost");
  expect(url.searchParams.get("section")).toBe(section);
  expect(url.searchParams.get("machine")).toBe("machine");
  expect(history.length).toBe(entries);
  view.unmount();
  await show(history.location.href);
  expect(screen.getByRole("tab", { name: label })).toHaveAttribute("aria-selected", "true");
});

it("explains the Computer requirement on a browser-only machine card", async () => {
  await show();
  const card = within(screen.getByRole("article", { name: "Browser VM" }));
  expect(card.queryByRole("link", { name: "Watch / Take over desktop" })).toBeNull();
  expect(card.getByText("Enable Computer on this machine to use the live desktop.")).toBeVisible();
});
