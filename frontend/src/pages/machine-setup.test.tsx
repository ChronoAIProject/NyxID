import {
  cleanup,
  fireEvent,
  render,
  screen,
  waitFor,
} from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { afterEach, expect, it, vi } from "vitest";
import { MachinePairPage, MachineSetupPage } from "./machine-setup";
import userEvent from "@testing-library/user-event";
import { useAuthStore } from "@/stores/auth-store";
import {
  remoteMachineFixture,
  remoteMachinePlatformFixture,
} from "@/test/remote-machine-fixture";
import { machineSetupCommand, SHARED_LEGACY_WARNING } from "@/schemas/machines";
const mock = vi.hoisted(() => ({
  issue: vi.fn(),
  create: vi.fn(),
  preview: vi.fn(),
  decide: vi.fn(),
  navigate: vi.fn(),
  quote: vi.fn(),
  createRemote: vi.fn(),
  setup: undefined as unknown,
  pairDecision: undefined as unknown,
  pairPending: false,
  search: {} as Record<string, string>,
}));
vi.mock("@tanstack/react-router", () => ({
  useRouter: () => undefined,
  useSearch: () => mock.search,
  useNavigate: () => mock.navigate,
  Link: ({ children, to, search }: { children: React.ReactNode; to: string; search?: Record<string, string> }) => {
    const query = new URLSearchParams(search).toString();
    return <a href={query ? `${to}?${query}` : to}>{children}</a>;
  },
}));
vi.mock("@/components/shared/org-scope-select", () => ({
  OrgScopeSelect: () => <span>Personal account</span>,
}));
vi.mock("@/hooks/use-public-config", () => ({
  usePublicConfig: () => ({
    data: {
      node_ws_url: "wss://nyxid.example/api/v1/nodes/ws",
      version: "0.39.0",
    },
  }),
}));
vi.mock("@/hooks/use-nyxbot-agents", () => ({
  useNyxBotAgents: () => ({ data: { agents: [] } }),
}));
vi.mock("@/hooks/use-billing", () => ({
  useBillingWallet: () => ({
    data: { owner_id: "owner", available_credits: 12 },
  }),
}));
vi.mock("@/hooks/use-machines", () => ({
  useRemoteMachineEntitlement: () => ({
    data: {
      eligible: true,
      free_slot_available: true,
      platform: remoteMachinePlatformFixture,
    },
    refetch: vi.fn(),
  }),
  useRemoteMachineQuote: () => ({
    mutate: mock.quote,
    data: {
      free_slot_requested: true,
      profile: remoteMachineFixture.profile,
      platform: remoteMachinePlatformFixture,
      valid_until: "2099-01-01T00:00:00Z",
      policy: {
        policy_version: "remote-machine-mvp",
        data_policy_version: "remote-machine-data",
      },
    },
  }),
  useCreateRemoteMachine: () => ({ mutateAsync: mock.createRemote }),
  useVerifiedUpdaterImage: () => ({
    data: {
      version: "0.39.0",
      image:
        "ghcr.io/chronoaiproject/nyxid/nyxid-machine-updater@sha256:" +
        "ab".repeat(32),
    },
  }),
  useMachineSetup: () => ({ data: mock.setup }),
  useCreateMachineSetup: () => ({ mutateAsync: mock.create }),
  issueMachineSetup: mock.issue,
  useMachinePairPreview: () => ({ mutateAsync: mock.preview }),
  useMachinePairDecision: () => ({ mutateAsync: mock.decide, data: mock.pairDecision, isPending: mock.pairPending }),
}));
afterEach(() => {
  cleanup();
  vi.clearAllMocks();
  mock.setup = undefined;
  mock.pairDecision = undefined;
  mock.pairPending = false;
  mock.search = {};
  sessionStorage.clear();
});
const choices = {
  separation: "automatic" as const,
  legacy_warning_acknowledged: false,
  name: "coding",
  where: "docker" as const,
  capabilities: ["shell" as const, "files" as const],
  grant_to: null,
};
it("shows one reviewed command only on the private setup page and removes it when connected", async () => {
  const client = new QueryClient();
  mock.search = { setup: "intent" };
  mock.setup = { id: "intent", choices, status: "review" };
  const token = `nyx_nreg_${"a".repeat(64)}`;
  mock.issue.mockResolvedValue({ token });
  const view = render(
    <QueryClientProvider client={client}>
      <MachineSetupPage />
    </QueryClientProvider>,
  );
  expect(screen.getByText(/prompt injection is possible/)).toBeInTheDocument();
  await waitFor(() =>
    expect(screen.getByLabelText("Machine name")).toHaveValue("coding"),
  );
  fireEvent.click(
    screen.getByRole("button", { name: "Create my setup command" }),
  );
  await waitFor(() =>
    expect(mock.issue).toHaveBeenCalledWith("intent", {
      ...choices,
      owner_id: null,
      automatic_updates: true,
    }),
  );
  await waitFor(() =>
    expect(screen.getByText(/docker run -d/)).toHaveTextContent(token),
  );
  expect(JSON.stringify(client.getQueryCache().getAll())).not.toContain(token);
  expect(screen.getByText(/docker run -d/)).toHaveTextContent(
    "nyxid-node-machine:0.39.0",
  );
  expect(screen.getByText(/docker run -d/)).not.toHaveTextContent(":latest");
  expect(screen.getByText(/Do not paste it into chat/)).toBeInTheDocument();
  mock.setup = {
    id: "intent",
    choices,
    status: "connected",
    machine: { shell: true, files: true },
  };
  view.rerender(
    <QueryClientProvider client={client}>
      <MachineSetupPage />
    </QueryClientProvider>,
  );
  await waitFor(() =>
    expect(screen.queryByText(/docker run -d/)).not.toBeInTheDocument(),
  );
  expect(screen.getByRole("status")).toHaveTextContent("Connected");
});
it("pairing shows machine details and requires explicit recognition before approval", async () => {
  mock.search = { code: "ABCD-2345" };
  mock.preview.mockResolvedValue({
    hostname: "work-vm",
    os: "linux",
    ip: "203.0.113.7",
    choices,
  });
  render(<MachinePairPage />);
  fireEvent.click(screen.getByRole("button", { name: "Review" }));
  await screen.findByText("work-vm");
  expect(screen.getByText("203.0.113.7")).toBeInTheDocument();
  expect(
    screen.getByRole("button", { name: "Approve pairing" }),
  ).toBeDisabled();
  fireEvent.click(
    screen.getByRole("switch", { name: /I started this setup/ }),
  );
  fireEvent.click(screen.getByRole("button", { name: "Approve pairing" }));
  await waitFor(() =>
    expect(mock.decide).toHaveBeenCalledWith({
      code: "ABCD-2345",
      approve: true,
      automatic_updates: true,
    }),
  );
});
it("locks pairing decisions and review controls while approval is pending", async () => {
  mock.search = { code: "ABCD-2345" };
  mock.preview.mockResolvedValue({ hostname: "work-vm", os: "linux", choices });
  const view = render(<MachinePairPage />);
  fireEvent.click(screen.getByRole("button", { name: "Review" }));
  await screen.findByText("work-vm");
  fireEvent.click(screen.getByRole("switch", { name: /I started this setup/ }));
  expect(screen.getByRole("button", { name: "Approve pairing" })).toBeEnabled();
  mock.pairPending = true;
  view.rerender(<MachinePairPage />);
  for (const name of ["Review", "Approve pairing", "Decline", "Cancel"]) {
    expect(screen.getByRole("button", { name })).toBeDisabled();
  }
  expect(screen.getByRole("textbox", { name: "Pairing code" })).toBeDisabled();
  for (const toggle of screen.getAllByRole("switch")) expect(toggle).toBeDisabled();
  fireEvent.click(screen.getByRole("button", { name: "Approve pairing" }));
  expect(mock.decide).not.toHaveBeenCalled();
});

it.each([
  ["connected", "Review which agents can use this machine and approve any permissions they still need."],
  ["selection_required", "Choose a workspace mode to finish setting up agent access."],
])("opens the paired machine's Access section from the %s status", async (status, nextStep) => {
  mock.search = { code: "ABCD-2345" };
  mock.preview.mockResolvedValue({ hostname: "work-vm", os: "linux", choices });
  const view = render(<MachinePairPage />);
  fireEvent.click(screen.getByRole("button", { name: "Review" }));
  await screen.findByText("work-vm");
  mock.pairDecision = { id: "machine-123", status: "approved" };
  view.rerender(<MachinePairPage />);
  expect(screen.getByRole("status")).toHaveTextContent("Approved. Waiting for the machine");
  expect(screen.queryByRole("link", { name: "Review machine access" })).not.toBeInTheDocument();

  mock.setup = { id: "machine-123", status };
  view.rerender(<MachinePairPage />);
  const progress = screen.getByRole("status");
  expect(progress).toHaveTextContent("Machine connected");
  expect(progress).toHaveTextContent(nextStep);
  expect(screen.getByRole("link", { name: "Review machine access" })).toHaveAttribute(
    "href",
    "/assistant/machines?machine=machine-123&section=access",
  );
});

it("quotes setup credentials and URLs, installs the CLI if missing and preserves chosen capabilities", () => {
  const token = `nyx_nreg_${"b".repeat(64)}`;
  const host = machineSetupCommand(
    { ...choices, where: "vm" },
    token,
    "wss://example.test/'literal",
  );
  expect(host).toContain("command -v nyxid");
  expect(host).toContain('PATH="$HOME/.local/bin:$PATH"');
  expect(host).toContain("--shell --files");
  expect(host).not.toContain("--computer");
  expect(host).toContain("'\\''literal'");
  expect(() =>
    machineSetupCommand(choices, "not-a-token", "wss://example.test"),
  ).toThrow();
  for (const version of [undefined, "latest", "1.2.3; malicious"]) {
    expect(() =>
      machineSetupCommand(choices, token, "wss://example.test", version),
    ).toThrow();
  }
});

it("renders a browser-only setup without broad computer access", () => {
  const token = `nyx_nreg_${"b".repeat(64)}`;
  const command = machineSetupCommand(
    { ...choices, where: "vm", capabilities: ["browser"] },
    token,
    "wss://example.test",
  );
  expect(command).toContain("--browser");
  expect(command).not.toContain("--computer");
  expect(command).not.toContain("--shell");
});

it("renders Managed by NyxID first and selected by default with its creation form and inline actions", async () => {
  useAuthStore.setState({
    user: {
      ...useAuthStore.getState().user!,
      id: "owner",
      capabilities: { enabled_features: ["experimental:remote-machines"] },
    },
    isAuthenticated: true,
    isLoading: false,
  });
  mock.createRemote.mockResolvedValue({
    machine: { ...remoteMachineFixture, name: "my-remote-machine" },
    operation: { id: "operation-1" },
  });
  render(<MachineSetupPage />);
  const tabs = screen.getAllByRole("tab");
  expect(tabs).toHaveLength(4);
  expect(tabs[0]).toHaveAccessibleName("Managed by NyxID");
  expect(tabs[0]).toHaveAttribute(
    "aria-selected",
    "true",
  );
  expect(
    screen.getByRole("region", { name: "Form actions" }),
  ).toHaveClass("static");
  expect(
    screen.getByRole("form", { name: "NyxID hosted machine configuration" }),
  ).toBeInTheDocument();
  expect(
    screen.queryByRole("button", { name: "Create my setup command" }),
  ).not.toBeInTheDocument();
  expect(screen.queryByText(/Run on your machine/)).not.toBeInTheDocument();
  expect(
    screen.queryByText(/Docker command downloads/),
  ).not.toBeInTheDocument();
  await userEvent.click(
    screen.getByRole("switch", { name: /I accept the shared environment/ }),
  );
  await userEvent.click(
    screen.getByRole("button", { name: "Create free remote machine" }),
  );
  await waitFor(() => expect(mock.createRemote).toHaveBeenCalledTimes(1));
  expect(mock.createRemote.mock.calls[0]![0].body).toMatchObject({
    name: "my-remote-machine",
    capabilities: ["browser"],
    specialist_id: null,
  });
  expect(mock.navigate).toHaveBeenCalledWith({
    to: "/assistant/machines",
    search: { machine: "machine-1", operation: "operation-1" },
  });
  expect(mock.issue).not.toHaveBeenCalled();
});
it.each(["This computer", "Remote VM", "Docker"])(
  "preserves the %s command setup on the actual four-option page",
  async (mode) => {
    mock.create.mockResolvedValue({ id: "setup-1" });
    mock.issue.mockResolvedValue({ token: `nyx_nreg_${"a".repeat(64)}` });
    render(<MachineSetupPage />);
    await userEvent.click(screen.getByRole("tab", { name: mode }));
    expect(screen.getByRole("region", { name: "Form actions" })).toHaveClass("static");
    expect(screen.getByRole("button", { name: "Create my setup command" })).toBeDisabled();
    for (const name of [/^Commands/, /^Files/, /^Browser/, /^Computer/]) {
      expect(screen.getByRole("checkbox", { name })).not.toBeChecked();
    }
    await userEvent.click(screen.getByRole("checkbox", { name: /^Browser/ }));
    if (mode === "Docker") {
      expect(screen.getByText(/The Docker command downloads/)).toBeVisible();
    } else {
      expect(screen.queryByText(/The Docker command downloads/)).not.toBeInTheDocument();
    }
    await userEvent.click(
      screen.getByRole("button", { name: "Create my setup command" }),
    );
    await waitFor(() => expect(mock.issue).toHaveBeenCalledTimes(1));
    expect(mock.issue.mock.calls[0]![1].capabilities).toEqual(["browser"]);
    expect(mock.issue.mock.calls[0]![1].where).toBe(
      mode === "This computer"
        ? "this_computer"
        : mode === "Docker"
          ? "docker"
          : "vm",
    );
    expect(
      screen.getByText(
        mode === "Docker" ? /docker run -d/ : /command -v nyxid/,
      ),
    ).toBeInTheDocument();
    expect(mock.createRemote).not.toHaveBeenCalled();
  },
);

// useFeature still reads the actual auth store; its inactive org query is a double.
vi.mock("@/hooks/use-orgs", () => ({ useOrg: () => ({ data: undefined }) }));

it.each(["absent", "off", "loading"])(
  "direct hosted URL cannot mount or quote when %s; self-host choices remain",
  (mode) => {
    useAuthStore.setState({
      user: {
        id: "owner",
        ...(mode === "absent"
          ? {}
          : {
              capabilities: {
                enabled_features:
                  mode === "loading" ? ["experimental:remote-machines"] : [],
              },
            }),
      } as never,
      isAuthenticated: true,
      isLoading: mode === "loading",
    });
    mock.search = { where: "hosted" };
    render(<MachineSetupPage />);
    expect(screen.getAllByRole("tab")).toHaveLength(3);
    for (const name of ["This computer", "Remote VM", "Docker"])
      expect(screen.getByRole("tab", { name })).toBeInTheDocument();
    expect(
      screen.queryByRole("tab", { name: "Managed by NyxID" }),
    ).not.toBeInTheDocument();
    expect(
      screen.queryByRole("form", {
        name: "NyxID hosted machine configuration",
      }),
    ).not.toBeInTheDocument();
    expect(
      screen.getByRole("button", { name: "Create my setup command" }),
    ).toBeInTheDocument();
    expect(mock.quote).not.toHaveBeenCalled();
    expect(mock.createRemote).not.toHaveBeenCalled();
  },
);

it("shows actionable separation selection when the node reports no owner choice", () => {
  const client = new QueryClient();
  mock.search = { setup: "intent" };
  mock.setup = { id: "intent", choices, status: "selection_required", selection_reason: "Upgrade the old node or explicitly choose legacy.", machine: null };
  render(<QueryClientProvider client={client}><MachineSetupPage /></QueryClientProvider>);
  expect(screen.getByText(/machine access requires an owner separation choice/)).toBeInTheDocument();
  expect(screen.getByText("Upgrade the old node or explicitly choose legacy.")).toBeInTheDocument();
  expect(screen.getByRole("link", { name: "Review machine separation" })).toBeInTheDocument();
});

it("guards switching to hosted setup and retains the self-hosted draft after Keep editing", async () => {
  useAuthStore.setState({
    user: {
      ...useAuthStore.getState().user!,
      id: "owner",
      capabilities: { enabled_features: ["experimental:remote-machines"] },
    },
    isAuthenticated: true,
    isLoading: false,
  });
  const user = userEvent.setup();
  render(<QueryClientProvider client={new QueryClient()}><MachineSetupPage /></QueryClientProvider>);
  expect(screen.getByRole("tab", { name: "Managed by NyxID" })).toHaveAttribute("data-state", "active");
  await user.click(screen.getByRole("tab", { name: "This computer" }));
  expect(screen.getByRole("tab", { name: "This computer" })).toHaveAttribute("data-state", "active");
  const name = screen.getByRole("textbox", { name: "Machine name" });
  await user.clear(name);
  await user.type(name, "draft-machine");
  await user.click(screen.getByRole("tab", { name: "Managed by NyxID" }));
  expect(await screen.findByRole("dialog", { name: "Discard unsaved changes?" })).toBeInTheDocument();
  await user.click(screen.getByRole("button", { name: "Keep editing" }));
  expect(name).toHaveValue("draft-machine");
  expect(screen.getByRole("tab", { name: "This computer" })).toHaveAttribute("data-state", "active");
  await user.click(screen.getByRole("tab", { name: "Managed by NyxID" }));
  await user.click(screen.getByRole("button", { name: "Discard" }));
  await waitFor(() => expect(screen.getByRole("tab", { name: "Managed by NyxID" })).toHaveAttribute("data-state", "active"));
  expect(mock.issue).not.toHaveBeenCalled();
  expect(mock.createRemote).not.toHaveBeenCalled();
});

it.each((["vm", "docker"] as const).flatMap(where => [
  { where, selection: "automatic", label: "Automatic — require confirmed supported separation", flag: "automatic" },
  { where, selection: "require_separated", label: "Require separated workspaces and browsers", flag: "require-separated" },
  { where, selection: "shared_legacy", label: "Explicit shared legacy access", flag: "shared-legacy" },
]))("carries $selection through review into the issued $where command", async ({ where, selection, label, flag }) => {
  mock.search = { setup: "intent" };
  mock.setup = { id: "intent", choices: { ...choices, where }, status: "review" };
  mock.issue.mockResolvedValue({ token: `nyx_nreg_${"b".repeat(64)}` });
  render(<MachineSetupPage />);
  const user = userEvent.setup();
  await user.click(screen.getByRole("combobox", { name: "Agent separation" }));
  await user.click(screen.getByRole("option", { name: label }));
  if (selection === "shared_legacy") {
    expect(screen.getByText(SHARED_LEGACY_WARNING)).toBeVisible();
    await user.click(screen.getByRole("switch", { name: /I explicitly accept shared legacy/ }));
  }
  await user.click(screen.getByRole("button", { name: "Create my setup command" }));
  await waitFor(() => expect(mock.issue).toHaveBeenCalledWith("intent", expect.objectContaining({ separation: selection, where })));
  const command = await screen.findByText(where === "docker" ? /docker run -d/ : /node setup --separation/);
  expect(command).toHaveTextContent(where === "docker" ? `NYXID_MACHINE_SEPARATION=${flag}` : `--separation '${flag}'`);
  if (selection !== "shared_legacy") expect(command).not.toHaveTextContent("shared-legacy");
});

it("requires fresh legacy acknowledgement when reviewing a previously selected setup", async () => {
  mock.search = { setup: "intent" };
  mock.setup = { id: "intent", choices: { ...choices, separation: "shared_legacy", legacy_warning_acknowledged: true }, status: "review" };
  mock.issue.mockResolvedValue({ token: `nyx_nreg_${"b".repeat(64)}` });
  render(<MachineSetupPage />);
  await waitFor(() => expect(screen.getByRole("combobox", { name: "Agent separation" })).toHaveTextContent("Explicit shared legacy access"));
  expect(await screen.findByText(SHARED_LEGACY_WARNING)).toBeVisible();
  const consent = screen.getByRole("switch", { name: /I explicitly accept shared legacy/ });
  expect(consent).not.toBeChecked();
  fireEvent.click(screen.getByRole("button", { name: "Create my setup command" }));
  expect(await screen.findByText("Acknowledge the shared legacy warning before continuing")).toBeVisible();
  expect(mock.issue).not.toHaveBeenCalled();
  fireEvent.click(consent);
  fireEvent.click(screen.getByRole("button", { name: "Create my setup command" }));
  await waitFor(() => expect(mock.issue).toHaveBeenCalledWith("intent", expect.objectContaining({ separation: "shared_legacy", legacy_warning_acknowledged: true })));
  expect(await screen.findByText(/docker run -d/)).toHaveTextContent("NYXID_MACHINE_SEPARATION=shared-legacy");
});

it("reviews an old omitted choice as automatic and clears legacy consent when the mode changes", async () => {
  mock.search = { setup: "intent" };
  mock.setup = { id: "intent", choices: { ...choices, separation: null }, status: "review" };
  mock.issue.mockResolvedValue({ token: `nyx_nreg_${"b".repeat(64)}` });
  render(<MachineSetupPage />);
  const user = userEvent.setup();
  const mode = screen.getByRole("combobox", { name: "Agent separation" });
  expect(mode).toHaveTextContent("Automatic");
  await user.click(mode);
  await user.click(screen.getByRole("option", { name: "Explicit shared legacy access" }));
  await user.click(screen.getByRole("switch", { name: /I explicitly accept shared legacy/ }));
  await user.click(mode);
  await user.click(screen.getByRole("option", { name: /Automatic —/ }));
  await user.click(mode);
  await user.click(screen.getByRole("option", { name: "Explicit shared legacy access" }));
  expect(screen.getByRole("switch", { name: /I explicitly accept shared legacy/ })).not.toBeChecked();
  await user.click(mode);
  await user.click(screen.getByRole("option", { name: /Automatic —/ }));
  await user.click(screen.getByRole("button", { name: "Create my setup command" }));
  await waitFor(() => expect(mock.issue).toHaveBeenCalledWith("intent", expect.objectContaining({ separation: "automatic", legacy_warning_acknowledged: false })));
  expect(await screen.findByText(/docker run -d/)).toHaveTextContent("NYXID_MACHINE_SEPARATION=automatic");
});

it.each([
  [undefined, "Separation support unknown"],
  [{ version: 4, os: "macos" }, "Separation prerequisites not met"],
  [{ version: 3, os: "linux", landlock_abi: 8, separate_users: true, managed_browser_configured: true, command_seccomp: true, landlock_enforced: true, managed_browser_sandbox: true, managed_browser_policy: true }, "Separation support unknown"],
  [{ version: 4, os: "linux", landlock_abi: 8, separate_users: true, managed_browser_configured: true, command_seccomp: true, landlock_enforced: true, managed_browser_sandbox: true, managed_browser_policy: true }, "Separation prerequisites not met"],
  [{ version: 4, os: "linux", landlock_abi: 8, separate_users: true, managed_browser_configured: true, command_seccomp: true, landlock_enforced: true, managed_browser_sandbox: true, managed_browser_policy: true, credential_custody: true }, "Separation support confirmed"],
] as const)("shows the observed support after connection (%j)", (separation_evidence, label) => {
  mock.setup = { id: "intent", choices, status: "connected", machine: {
    shell: true, files: true, authority_versions: [2], separation_evidence,
    separated: { available: true, landlock_abi: 8, reason: null },
  } };
  render(<MachineSetupPage />);
  expect(screen.getByText(label)).toBeVisible();
});

it("requires Browser for Computer and clears Computer when Browser is removed", () => {
  mock.search = { where: "this_computer" };
  render(<MachineSetupPage />);
  const computer = screen.getByRole("checkbox", { name: /Computer —/ });
  const browser = screen.getByRole("checkbox", { name: /Browser —/ });
  expect(computer).toBeDisabled();
  expect(screen.getByText("Enable Browser first")).toBeVisible();
  fireEvent.click(browser);
  fireEvent.click(computer);
  expect(computer).toBeChecked();
  fireEvent.click(browser);
  expect(computer).not.toBeChecked();
  expect(computer).toBeDisabled();
});

it("retains the unsaved-draft guard across self-hosted tab switches before switching to hosted", async () => {
  useAuthStore.setState({
    user: { ...useAuthStore.getState().user!, id: "owner", capabilities: { enabled_features: ["experimental:remote-machines"] } },
    isAuthenticated: true,
    isLoading: false,
  });
  const user = userEvent.setup();
  render(<QueryClientProvider client={new QueryClient()}><MachineSetupPage /></QueryClientProvider>);
  await user.click(screen.getByRole("tab", { name: "This computer" }));
  const name = screen.getByRole("textbox", { name: "Machine name" });
  await user.clear(name);
  await user.type(name, "draft-machine");
  await user.click(screen.getByRole("tab", { name: "Remote VM" }));
  expect(screen.getByRole("tab", { name: "Remote VM" })).toHaveAttribute("data-state", "active");
  expect(screen.getByRole("textbox", { name: "Machine name" })).toHaveValue("draft-machine");
  await user.click(screen.getByRole("tab", { name: "Managed by NyxID" }));
  expect(await screen.findByRole("dialog", { name: "Discard unsaved changes?" })).toBeInTheDocument();
});

it("retains the unsaved-draft guard across self-hosted tab switches before Cancel", async () => {
  mock.search = { where: "this_computer" };
  const user = userEvent.setup();
  render(<QueryClientProvider client={new QueryClient()}><MachineSetupPage /></QueryClientProvider>);
  const name = screen.getByRole("textbox", { name: "Machine name" });
  await user.clear(name);
  await user.type(name, "draft-machine");
  await user.click(screen.getByRole("tab", { name: "Docker" }));
  await user.click(screen.getByRole("button", { name: "Cancel" }));
  expect(await screen.findByRole("dialog", { name: "Discard unsaved changes?" })).toBeInTheDocument();
  expect(mock.navigate).not.toHaveBeenCalled();
});

it("resets a discarded self-hosted draft to the pristine baseline after a hosted round trip", async () => {
  useAuthStore.setState({
    user: { ...useAuthStore.getState().user!, id: "owner", capabilities: { enabled_features: ["experimental:remote-machines"] } },
    isAuthenticated: true,
    isLoading: false,
  });
  const user = userEvent.setup();
  render(<QueryClientProvider client={new QueryClient()}><MachineSetupPage /></QueryClientProvider>);
  await user.click(screen.getByRole("tab", { name: "This computer" }));
  const name = screen.getByRole("textbox", { name: "Machine name" });
  await user.clear(name);
  await user.type(name, "draft-machine");
  await user.click(screen.getByRole("tab", { name: "Remote VM" }));
  await user.click(screen.getByRole("tab", { name: "Managed by NyxID" }));
  await user.click(await screen.findByRole("button", { name: "Discard" }));
  await waitFor(() => expect(screen.getByRole("tab", { name: "Managed by NyxID" })).toHaveAttribute("data-state", "active"));
  await user.click(screen.getByRole("tab", { name: "This computer" }));
  expect(screen.getByRole("textbox", { name: "Machine name" })).toHaveValue("my-machine");
});

it("switches across self-hosted and hosted tabs without prompting when untouched", async () => {
  useAuthStore.setState({
    user: { ...useAuthStore.getState().user!, id: "owner", capabilities: { enabled_features: ["experimental:remote-machines"] } },
    isAuthenticated: true,
    isLoading: false,
  });
  const user = userEvent.setup();
  render(<QueryClientProvider client={new QueryClient()}><MachineSetupPage /></QueryClientProvider>);
  await user.click(screen.getByRole("tab", { name: "This computer" }));
  await user.click(screen.getByRole("tab", { name: "Remote VM" }));
  await user.click(screen.getByRole("tab", { name: "Docker" }));
  await user.click(screen.getByRole("tab", { name: "Managed by NyxID" }));
  expect(screen.queryByRole("dialog", { name: "Discard unsaved changes?" })).not.toBeInTheDocument();
  await waitFor(() => expect(screen.getByRole("tab", { name: "Managed by NyxID" })).toHaveAttribute("data-state", "active"));
});
