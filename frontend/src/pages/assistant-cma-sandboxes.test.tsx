import {
  act,
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import { beforeEach, expect, it, vi } from "vitest";
import { appI18n } from "@/i18n";
import * as assistantClient from "@/lib/assistant/assistant-http";
import { useAuthStore } from "@/stores/auth-store";
import {
  cmaSandboxSchema,
  type CmaSandbox,
} from "@/schemas/assistant-cma-sandbox";
import {
  AssistantCmaSandboxesPage,
  CmaSandboxCard,
} from "./assistant-cma-sandboxes";

const mocks = vi.hoisted(() => ({
  enabled: true,
  list: vi.fn(),
  rename: vi.fn(),
  command: vi.fn(),
  retire: vi.fn(),
}));
vi.mock("@/hooks/use-feature-flag", () => ({
  useFeature: () => mocks.enabled,
}));
vi.mock("@tanstack/react-router", () => ({
  Link: ({
    to,
    params,
    children,
    ...props
  }: {
    to: string;
    params?: Record<string, string>;
    children: React.ReactNode;
  }) => (
    <a
      href={params ? to.replace("$sandboxId", params.sandboxId ?? "") : to}
      {...props}
    >
      {children}
    </a>
  ),
}));
vi.mock("@/hooks/use-assistant-cma-sandboxes", () => ({
  useCmaSandboxes: mocks.list,
  useRenameCmaSandbox: () => ({ mutateAsync: mocks.rename }),
  useCmaSandboxCommand: () => ({ mutateAsync: mocks.command }),
  useRetireCmaSandbox: () => ({ mutateAsync: mocks.retire }),
}));
const row: CmaSandbox = {
  id: "local",
  label: "Personal workspace",
  cma_sandbox_id: "sbx-one",
  generation: 2,
  occupies_account_slot: true,
  created_via: "nyxid",
  cancel_creation_available: false,
  admission_state: "associated",
  observation_state: "ready",
  resource_state: "ready",
  machine_included: true,
  cpu_millis: 4000,
  memory_mib: 8192,
  capacity: {
    cpu_millis: 4000,
    memory_mib: 8192,
    source: "profile_revision",
  },
  last_activity_at: null,
  last_observed: "2026-11-04T00:00:00Z",
  retire_requested_at: null,
  retired_at: null,
  billing: { provider: "cma", cost_status: "unknown" },
};
beforeEach(() => {
  vi.clearAllMocks();
  mocks.enabled = true;
  mocks.list.mockReturnValue({
    data: {
      sandboxes: [row],
      occupied: 1,
      limit: 1,
      conflict: false,
      inventory_complete: true,
    },
    refetch: vi.fn(),
  });
  mocks.retire.mockResolvedValue({
    sandbox: { ...row, admission_state: "retiring" },
    pending: true,
  });
  mocks.command.mockResolvedValue({ sandbox: row, pending: true });
});

it("shows one-time CMA sign-in and recovery only for the waiting creation", () => {
  const login = "https://cma.example/base/auth/login";
  const waiting = cmaSandboxSchema.parse({
    ...row,
    cma_sandbox_id: null,
    admission_state: "creating",
    observation_state: "unknown",
    setup_requirement: { kind: "cma_credentials", login_url: login },
  });
  const { rerender } = render(<CmaSandboxCard sandbox={waiting} />);
  const link = screen.getByRole("link", { name: "Sign in to CMA once" });
  expect(link).toHaveAttribute("href", login);
  expect(link).toHaveAttribute("target", "_blank");
  expect(link).toHaveAttribute("rel", "noopener noreferrer");
  expect(screen.getByRole("status")).toHaveTextContent("Your Sandbox will continue automatically.");
  expect(screen.getByRole("button", { name: "Recover creation" })).toBeEnabled();
  expect(screen.queryByText("Cancel creation")).not.toBeInTheDocument();
  expect(screen.queryByText(/Preparing your environment/)).not.toBeInTheDocument();
  expect(mocks.command).not.toHaveBeenCalled();

  rerender(<CmaSandboxCard sandbox={row} />);
  expect(screen.queryByText(/Sign in to CMA/)).not.toBeInTheDocument();
});

it.each([
  { kind: "cma_credentials", login_url: "javascript:alert(1)" },
  { kind: "cma_credentials", login_url: "https://cma.example/auth/login?x=1" },
  { kind: "cma_credentials", login_url: "https://cma.example/other" },
  { kind: "other", login_url: "https://cma.example/auth/login" },
])("keeps ordinary recovery for unsupported setup guidance %j", (requirement) => {
  const sandbox = cmaSandboxSchema.parse({
    ...row,
    cma_sandbox_id: null,
    admission_state: "creating",
    observation_state: "unknown",
    setup_requirement: requirement,
  });
  render(<CmaSandboxCard sandbox={sandbox} detail />);
  expect(screen.queryByText(/Sign in to CMA/)).not.toBeInTheDocument();
  expect(screen.getByText(/Preparing your environment/)).toBeVisible();
  expect(screen.getByRole("button", { name: "Recover creation" })).toBeEnabled();
});

it("explicitly recovers an unknown creation using only its local identity and generation", async () => {
  render(
    <CmaSandboxCard
      sandbox={{
        ...row,
        cma_sandbox_id: null,
        admission_state: "unknown",
        observation_state: "unknown",
      }}
    />,
  );
  expect(mocks.command).not.toHaveBeenCalled();
  fireEvent.click(screen.getByRole("button", { name: "Recover creation" }));
  const dialog = screen.getByRole("dialog");
  expect(mocks.command).not.toHaveBeenCalled();
  fireEvent.click(
    within(dialog).getByRole("button", { name: "Recover creation" }),
  );
  await waitFor(() =>
    expect(mocks.command).toHaveBeenCalledWith({
      id: row.id,
      generation: row.generation,
      command: "recover_creation",
    }),
  );
});

it("requires explicit confirmation before cancelling an unknown creation and retains its reserved allocation", async () => {
  render(
    <CmaSandboxCard
      sandbox={{
        ...row,
        cancel_creation_available: true,
        cma_sandbox_id: null,
        admission_state: "unknown",
        observation_state: "unknown",
      }}
    />,
  );
  fireEvent.click(screen.getByRole("button", { name: "Cancel creation" }));
  const dialog = screen.getByRole("dialog");
  expect(
    within(dialog).getByText(/CMA must confirm its terminal outcome/),
  ).toBeVisible();
  expect(mocks.command).not.toHaveBeenCalled();
  fireEvent.click(
    within(dialog).getByRole("button", { name: "Cancel creation" }),
  );
  await waitFor(() =>
    expect(mocks.command).toHaveBeenCalledWith({
      id: row.id,
      generation: row.generation,
      command: "cancel_creation",
    }),
  );
  expect(screen.getByText(/allocation remains reserved/i)).toBeVisible();
  expect(mocks.retire).not.toHaveBeenCalled();
});

it.each([
  ["an uncovered Agent creation", false],
  ["a covered direct Sandbox creation", false],
  ["an older server response without eligibility", undefined],
] as const)(
  "keeps recovery available without cancellation for %s",
  (_, available) => {
    const sandbox = cmaSandboxSchema.parse({
      ...row,
      cma_sandbox_id: null,
      admission_state: "unknown",
      observation_state: "unknown",
      cancel_creation_available: available,
    });
    expect(sandbox.cancel_creation_available).toBe(false);
    render(<CmaSandboxCard sandbox={sandbox} />);
    expect(
      screen.getByRole("button", { name: "Recover creation" }),
    ).toBeVisible();
    expect(
      screen.queryByRole("button", { name: "Cancel creation" }),
    ).not.toBeInTheDocument();
    expect(mocks.command).not.toHaveBeenCalled();
  },
);

it("requires an unassociated recoverable slot even when cancellation is advertised", () => {
  render(
    <CmaSandboxCard sandbox={{ ...row, cancel_creation_available: true }} />,
  );
  expect(
    screen.queryByRole("button", { name: "Recover creation" }),
  ).not.toBeInTheDocument();
  expect(
    screen.queryByRole("button", { name: "Cancel creation" }),
  ).not.toBeInTheDocument();
});

it("offers retirement retry after a failed dialog is closed and the page reopens", async () => {
  mocks.retire.mockRejectedValueOnce(new Error("Connection lost"));
  const page = render(<CmaSandboxCard sandbox={row} />);
  fireEvent.click(screen.getByRole("button", { name: "Retire environment" }));
  let dialog = screen.getByRole("dialog");
  fireEvent.change(
    within(dialog).getByLabelText(`Type ${row.label} to confirm`),
    { target: { value: row.label } },
  );
  fireEvent.click(
    within(dialog).getByRole("button", { name: "Retire environment" }),
  );
  await waitFor(() =>
    expect(within(dialog).getByRole("alert")).toHaveTextContent(
      "Connection lost",
    ),
  );
  fireEvent.click(within(dialog).getByRole("button", { name: "Cancel" }));
  page.unmount();

  render(
    <CmaSandboxCard
      sandbox={{
        ...row,
        admission_state: "retiring",
        observation_state: "ready",
        retire_requested_at: "2026-11-08T00:00:00Z",
      }}
    />,
  );
  const retry = screen.getByRole("button", { name: "Retry retirement" });
  expect(retry).toBeEnabled();
  expect(screen.getByRole("button", { name: "Pause" })).toBeDisabled();
  fireEvent.click(retry);
  dialog = screen.getByRole("dialog");
  expect(
    within(dialog).getByRole("button", { name: "Retire environment" }),
  ).toBeDisabled();
  fireEvent.change(
    within(dialog).getByLabelText(`Type ${row.label} to confirm`),
    { target: { value: row.label } },
  );
  fireEvent.click(
    within(dialog).getByRole("button", { name: "Retire environment" }),
  );
  await waitFor(() => expect(mocks.retire).toHaveBeenCalledTimes(2));
  expect(mocks.retire.mock.calls[1]?.[0]).toMatchObject({
    id: row.id,
    generation: row.generation,
  });
});

it("renders the environment with real capacity and no Agent or Desktop management", () => {
  render(<AssistantCmaSandboxesPage />);
  expect(
    screen.getByRole("heading", { name: "Resources" }),
  ).toBeInTheDocument();
  expect(screen.getByText("4 vCPU")).toBeInTheDocument();
  expect(screen.getByText("8 GiB")).toBeInTheDocument();
  expect(screen.getByRole("link", { name: /view details/i })).toHaveAttribute(
    "href",
    "/assistant/sandboxes/local",
  );
  expect(
    screen.queryByRole("button", { name: /desktop|create agent/i }),
  ).not.toBeInTheDocument();
  expect(
    screen.queryByText(/price and accrued charges are unknown/i),
  ).not.toBeInTheDocument();
});

it("displays the stored capacity from its verified source", () => {
  render(
    <CmaSandboxCard
      sandbox={{
        ...row,
        capacity: {
          cpu_millis: 2000,
          memory_mib: 8192,
          source: "runtime_allocation",
        },
      }}
    />,
  );
  expect(
    screen.getByRole("heading", { name: "Resources" }),
  ).toBeInTheDocument();
  expect(screen.getByText("2 vCPU")).toBeInTheDocument();
  expect(screen.getByText("8 GiB")).toBeInTheDocument();
  expect(screen.queryByText("4 vCPU")).not.toBeInTheDocument();
  expect(screen.queryByText("Configured resources")).not.toBeInTheDocument();
});

it.each([
  "paused",
  "provisioning",
  "retiring",
  "retired",
  "unknown",
  "failed",
] as const)(
  "keeps stored capacity visible while the environment is %s",
  (state) => {
    render(
      <CmaSandboxCard
        sandbox={{
          ...row,
          observation_state: state,
          resource_state: state === "provisioning" ? "reviving" : state,
          retired_at: state === "retired" ? "2026-11-04T01:00:00Z" : null,
          capacity: {
            cpu_millis: 4000,
            memory_mib: 8192,
            source: "runtime_allocation",
          },
        }}
        detail
      />,
    );
    expect(screen.getByText("4 vCPU")).toBeInTheDocument();
    expect(screen.getByText("8 GiB")).toBeInTheDocument();
    expect(
      screen.getByRole("heading", { name: "Resources" }),
    ).toBeInTheDocument();
    expect(
      screen.queryByText(/last confirmed|previous allocation/i),
    ).not.toBeInTheDocument();
    expect(screen.queryByText("Configured resources")).not.toBeInTheDocument();
  },
);

it("keeps verified configuration visible while paused", () => {
  render(
    <CmaSandboxCard
      sandbox={{
        ...row,
        observation_state: "paused",
        resource_state: "paused",
      }}
    />,
  );
  expect(
    screen.getByRole("heading", { name: "Resources" }),
  ).toBeInTheDocument();
  expect(screen.getByText("4 vCPU")).toBeInTheDocument();
  expect(screen.getByText("8 GiB")).toBeInTheDocument();
});

it.each([undefined, null])(
  "does not present legacy numbers without a verified source (%s) as configuration",
  (source) => {
    render(
      <CmaSandboxCard
        sandbox={{
          ...row,
          capacity:
            source === undefined
              ? undefined
              : { cpu_millis: 4000, memory_mib: 8192, source },
        }}
      />,
    );
    expect(
      screen.getByRole("heading", { name: "Resources" }),
    ).toBeInTheDocument();
    expect(screen.queryByText("4 vCPU")).not.toBeInTheDocument();
    expect(screen.queryByText("8 GiB")).not.toBeInTheDocument();
    expect(screen.getAllByText("Not confirmed")).toHaveLength(2);
  },
);

it("offers Ask NyxBot without importing external Sandboxes in the empty state", () => {
  mocks.list.mockReturnValue({
    data: {
      sandboxes: [],
      occupied: 0,
      limit: 1,
      conflict: false,
      inventory_complete: true,
    },
    refetch: vi.fn(),
  });
  render(<AssistantCmaSandboxesPage />);
  expect(screen.getByText("Room for your next task")).toBeInTheDocument();
  expect(screen.getByRole("link", { name: /ask nyxbot/i })).toBeInTheDocument();
  expect(
    screen.queryByRole("button", { name: /link existing/i }),
  ).not.toBeInTheDocument();
  expect(screen.queryByText(/already have a cma/i)).not.toBeInTheDocument();
  expect(screen.getByText(/created through NyxID/i)).toBeInTheDocument();
  expect(screen.getByText(/NyxID Sandbox allocation/i)).toBeInTheDocument();
  expect(mocks.command).not.toHaveBeenCalled();
});

it("uses the server allocation when an occupied creation has no row in the current page", () => {
  mocks.list.mockReturnValue({
    data: {
      sandboxes: [],
      occupied: 1,
      limit: 1,
      conflict: false,
      inventory_complete: true,
    },
    refetch: vi.fn(),
  });
  render(<AssistantCmaSandboxesPage />);
  expect(screen.getByText("1", { exact: true })).toBeInTheDocument();
  expect(screen.getByText("/ 1 used")).toBeInTheDocument();
  expect(screen.queryByText("Room for your next task")).not.toBeInTheDocument();
});

it("keeps an unknown creation occupied and does not offer retirement of an unverified target", () => {
  mocks.list.mockReturnValue({
    data: {
      sandboxes: [
        {
          ...row,
          cma_sandbox_id: null,
          admission_state: "unknown",
          observation_state: "unknown",
          cpu_millis: null,
          memory_mib: null,
        },
      ],
      occupied: 1,
      limit: 1,
      conflict: false,
      inventory_complete: false,
    },
    refetch: vi.fn(),
  });
  render(<AssistantCmaSandboxesPage />);
  expect(screen.getByText(/allocation remains reserved/i)).toBeInTheDocument();
  expect(
    screen.getByRole("button", { name: "Retire environment" }),
  ).toBeDisabled();
  expect(screen.queryByText("4 vCPU")).not.toBeInTheDocument();
});

it("shows conflicting NyxID creations without counting external environments", () => {
  mocks.list.mockReturnValue({
    data: {
      sandboxes: [
        row,
        {
          ...row,
          id: "second",
          label: "Second NyxID workspace",
          cma_sandbox_id: "sbx-two",
          occupies_account_slot: false,
        },
      ],
      occupied: 2,
      limit: 1,
      conflict: true,
      inventory_complete: true,
    },
    refetch: vi.fn(),
  });
  render(<AssistantCmaSandboxesPage />);
  expect(screen.getByText("Second NyxID workspace")).toBeInTheDocument();
  expect(screen.getByText("2", { exact: true })).toBeInTheDocument();
  expect(
    screen.getByText(/multiple Sandboxes created through NyxID/i),
  ).toBeInTheDocument();
  expect(
    screen.getByText(/new Sandboxes through NyxID are blocked/i),
  ).toBeInTheDocument();
  expect(
    screen.getAllByRole("button", { name: "Retire environment" }),
  ).toHaveLength(2);
});

it("requires the exact name for retirement and treats 202 as pending", async () => {
  render(<AssistantCmaSandboxesPage />);
  fireEvent.click(screen.getByRole("button", { name: "Retire environment" }));
  const dialog = screen.getByRole("dialog");
  const confirm = within(dialog).getByRole("button", {
    name: "Retire environment",
  });
  expect(confirm).toBeDisabled();
  fireEvent.change(within(dialog).getByLabelText(/type.*confirm/i), {
    target: { value: "Personal workspace" },
  });
  fireEvent.click(confirm);
  await waitFor(() =>
    expect(mocks.retire).toHaveBeenCalledWith(
      expect.objectContaining({
        id: "local",
        generation: 2,
        idempotencyKey: expect.any(String),
      }),
    ),
  );
  expect(screen.queryByText("Environment retired")).not.toBeInTheDocument();
});

it("gates direct page access when the feature is off", () => {
  mocks.enabled = false;
  render(<AssistantCmaSandboxesPage />);
  expect(screen.getByText(/not enabled for this account/i)).toBeInTheDocument();
  expect(screen.queryByText("Personal workspace")).not.toBeInTheDocument();
});

it("releases a confirmed no-resource creation without claiming a remote retirement", () => {
  mocks.list.mockReturnValue({
    data: {
      sandboxes: [
        {
          ...row,
          cma_sandbox_id: null,
          admission_state: "retired",
          observation_state: "unknown",
          occupies_account_slot: false,
        },
      ],
      occupied: 0,
      limit: 1,
      conflict: false,
      inventory_complete: true,
    },
    refetch: vi.fn(),
  });
  render(<AssistantCmaSandboxesPage />);
  expect(screen.getByText("Room for your next task")).toBeInTheDocument();
  expect(
    screen.queryByRole("button", { name: /link existing/i }),
  ).not.toBeInTheDocument();
  expect(
    screen.queryByText(/allocation remains reserved/i),
  ).not.toBeInTheDocument();
});

it("lists linked CMA Sandboxes alongside NyxID Sandboxes without consuming the NyxID allocation or showing tracked-only actions", () => {
  const linked: CmaSandbox = {
    ...row,
    id: "sbx_direct",
    label: "Direct CMA Sandbox",
    cma_sandbox_id: "sbx_direct",
    generation: 1,
    occupies_account_slot: false,
    created_via: "cma",
  };
  mocks.list.mockReturnValue({
    data: {
      sandboxes: [row, linked],
      occupied: 1,
      limit: 1,
      conflict: false,
      inventory_complete: true,
    },
    refetch: vi.fn(),
  });
  render(<AssistantCmaSandboxesPage />);
  expect(screen.getByText("Personal workspace")).toBeInTheDocument();
  expect(screen.getByText("Direct CMA Sandbox")).toBeInTheDocument();
  expect(screen.getByText("Created in NyxID")).toBeInTheDocument();
  expect(screen.getByText("Created at CMA")).toBeInTheDocument();
  expect(screen.getByText("1", { exact: true })).toBeInTheDocument();
  expect(screen.getByText("/ 1 used")).toBeInTheDocument();
  expect(
    screen.getByText(/was created at CMA and does not use your NyxID Sandbox allocation/i),
  ).toBeInTheDocument();
  // Only the NyxID-created Sandbox exposes tracked-only controls.
  expect(screen.getAllByRole("button", { name: "Pause" })).toHaveLength(1);
  expect(
    screen.getAllByRole("button", { name: "Retire environment" }),
  ).toHaveLength(1);
  expect(
    screen.getAllByRole("button", { name: "Rename environment" }),
  ).toHaveLength(1);
  const detailLinks = screen.getAllByRole("link", { name: /view details/i });
  expect(detailLinks).toHaveLength(2);
  expect(detailLinks[1]).toHaveAttribute("href", "/assistant/sandboxes/sbx_direct");
});

it("renders linked CMA Sandboxes with 0 of 1 NyxID allocation used when no NyxID Sandbox exists", () => {
  const linked: CmaSandbox = {
    ...row,
    id: "sbx_direct",
    label: "Direct CMA Sandbox",
    cma_sandbox_id: "sbx_direct",
    generation: 1,
    occupies_account_slot: false,
    created_via: "cma",
  };
  mocks.list.mockReturnValue({
    data: {
      sandboxes: [linked],
      occupied: 0,
      limit: 1,
      conflict: false,
      inventory_complete: true,
    },
    refetch: vi.fn(),
  });
  render(<AssistantCmaSandboxesPage />);
  expect(screen.getByText("Direct CMA Sandbox")).toBeInTheDocument();
  expect(screen.getByText("0", { exact: true })).toBeInTheDocument();
  expect(screen.getByText("/ 1 used")).toBeInTheDocument();
  expect(screen.queryByText("Room for your next task")).not.toBeInTheDocument();
});

function waitingConsent(login?: string) {
  return cmaSandboxSchema.parse({ ...row, cma_sandbox_id: null, admission_state: "creating",
    observation_state: "unknown", setup_requirement: {
      kind: "cma_consent", sandbox_id: row.id, generation: row.generation, ...(login && { login_url: login }),
    },
  });
}

it.each([false, true])("handles a withdrawn review offer while waiting (approved = %s)", async approved => {
  const original = useAuthStore.getState().user;
  useAuthStore.setState({ user: { id: "owner" } as never });
  const login = "https://cma.example/auth/login";
  const send = vi.spyOn(globalThis, "fetch").mockResolvedValue(Response.json({ error: "changed" }, { status: 409 }));
  try {
    const view = render(<CmaSandboxCard sandbox={waitingConsent(approved ? undefined : login)} />);
    await waitFor(() => expect(screen.queryByText("Loading…")).toBeNull());
    expect(send).toHaveBeenCalledTimes(1);
    if (approved) {
      expect(screen.queryByText(/couldn’t verify the services/)).toBeNull();
      expect(screen.getByText(/Preparing your environment/)).toBeVisible();
      expect(screen.queryByRole("link", { name: /Sign in/ })).toBeNull();
    } else {
      expect(screen.getByRole("button", { name: "Refresh" })).toBeVisible();
      expect(screen.getByRole("link", { name: "Sign in to CMA" })).toHaveAttribute("href", login);
    }
    view.unmount();
  } finally {
    send.mockRestore();
    useAuthStore.setState({ user: original });
  }
});

it.each([503, 429, "offline"] as const)("lets the owner refresh a failed Sandbox review without a sign-in link (%s)", async failure => {
  const original = useAuthStore.getState().user;
  useAuthStore.setState({ user: { id: "owner" } as never });
  mocks.list.mockReturnValue({ data: { sandboxes: [waitingConsent()], occupied: 1, limit: 1, conflict: false, inventory_complete: true } });
  const send = vi.spyOn(globalThis, "fetch").mockImplementationOnce(async () => {
    if (failure === "offline") throw new TypeError("offline");
    return Response.json({ error: "unavailable" }, { status: failure });
  }).mockResolvedValueOnce(Response.json({
    client_name: "CMA", scopes: "proxy", review: "proof",
    services: [{ id: "one", name: "Model", slug: "model" }],
  }));
  vi.useFakeTimers();
  const view = render(<AssistantCmaSandboxesPage />);
  try {
    await act(() => vi.advanceTimersByTimeAsync(0));
    expect(screen.queryByRole("link", { name: /Sign in/ })).toBeNull();
    const refresh = within(screen.getByRole("alert")).getByRole("button", { name: "Refresh" });
    await act(async () => { fireEvent.click(refresh); });
    expect(screen.getByText("Model")).toBeVisible();
    expect(screen.getByRole("button", { name: "Allow" })).toBeEnabled();
    expect(send.mock.calls.map(([, init]) => JSON.parse(String(init?.body)))).toEqual([
      { generation: 2 }, { generation: 2 },
    ]);
  } finally {
    view.unmount();
    vi.useRealTimers();
    send.mockRestore();
    useAuthStore.setState({ user: original });
  }
});

const pickupCopy = {
  en: ["Allow", "Access granted. You can go back to what you were doing.",
    "CMA will pick up your access on your next call with your own NyxID sign-in."],
  "zh-CN": ["允许", "授权完成，你可以返回继续刚才的操作。", "你下次用自己的 NyxID 登录身份发起调用时，CMA 会获取这项授权。"],
  "zh-TW": ["允許", "授權完成，你可以返回繼續剛才的操作。", "你下次用自己的 NyxID 登入身分發出呼叫時，CMA 會取得這項授權。"],
} as const;

it.each([
  ["en", "pending", 0], ["zh-CN", "pending", 0], ["zh-TW", "pending", 0],
  ["en", "exhausted", 5], ["en", "ready", 0], ["en", "delivered", 1],
] as const)("explains pickup in %s only after an unconfirmed delivery (%s)", async (language, outcome, retries) => {
  const [label, granted, fallback] = pickupCopy[language];
  const original = useAuthStore.getState().user;
  useAuthStore.setState({ user: { id: "owner" } as never });
  await appI18n.changeLanguage(language);
  const waiting = waitingConsent();
  const id = "1de80dbc-c973-46e9-bad4-fe607fa0ad48";
  const send = vi.spyOn(globalThis, "fetch").mockResolvedValueOnce(Response.json({
    client_name: "CMA", scopes: "proxy", review: "proof",
    services: [{ id: "one", name: "Model", slug: "model" }],
  }, { headers: { "X-NyxID-App-Access": id } })).mockResolvedValueOnce(new Response(null, {
    status: 204, headers: { "X-NyxID-App-Access": retries ? id : outcome },
  })).mockImplementation(async () => new Response(null, {
    status: outcome === "delivered" ? 204 : 202, headers: { "X-NyxID-App-Access": id },
  }));
  try {
    const view = render(<CmaSandboxCard sandbox={waiting} />);
    const press = await screen.findByRole("button", { name: label });
    expect(screen.queryByRole("link", { name: /Sign in/ })).toBeNull();
    vi.useFakeTimers();
    await act(async () => { fireEvent.click(press); });
    expect(screen.getByText(granted)).toBeVisible();
    expect(send).toHaveBeenCalledTimes(2);
    expect(JSON.parse(String(send.mock.calls[1]?.[1]?.body))).toEqual({ generation: 2, review: "proof" });
    if (retries) {
      expect(screen.queryByText(fallback)).toBeNull();
      await act(async () => { await vi.advanceTimersByTimeAsync(76_999); });
      expect(screen.queryByText(fallback)).toBeNull();
      await act(async () => { await vi.advanceTimersByTimeAsync(1); });
    }
    expect(send.mock.calls.slice(2).map(([url]) => url)).toEqual(
      Array(retries).fill("/api/v1/users/me/app-consent/retry"));
    expect(screen.getByText(granted)).toBeVisible();
    if (outcome === "ready" || outcome === "delivered") expect(screen.queryByText(fallback)).toBeNull();
    else expect(screen.getByText(fallback)).toBeVisible();
    view.unmount();
  } finally {
    vi.useRealTimers();
    send.mockRestore();
    useAuthStore.setState({ user: original });
    await appI18n.changeLanguage("en");
  }
});

it.each([true, false])("approves the exact waiting creation from Sandboxes (replacement = %s)", async replaces_all => {
  const original = useAuthStore.getState().user;
  useAuthStore.setState({ user: { id: "owner" } as never });
  const login = "https://cma.example/auth/login";
  const waiting = waitingConsent(login);
  const send = vi.spyOn(assistantClient, "assistantJson").mockResolvedValueOnce({
    client_name: "CMA", scopes: "email openid profile proxy roles", review: "proof", replaces_all,
    services: [{ id: "one", name: "Model", slug: "model", preselected: true, org_name: "Shared team" }],
  }).mockResolvedValueOnce(undefined);
  try {
    const view = render(<CmaSandboxCard sandbox={row} />);
    expect(screen.queryByRole("link", { name: "Sign in to CMA" })).toBeNull();
    expect(send).not.toHaveBeenCalled();
    view.rerender(<CmaSandboxCard sandbox={waiting} />);
    const allow = await screen.findByRole("button", { name: replaces_all ? "Allow only these" : "Allow" });
    expect(screen.getByText("Shared team")).toBeVisible();
    const link = screen.getByRole("link", { name: "Sign in to CMA" });
    expect(link).toHaveAttribute("href", login);
    expect(Boolean(screen.queryByText("Or sign in to CMA again and keep access to all services."))).toBe(replaces_all);
    expect(allow.compareDocumentPosition(link) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    fireEvent.click(allow);
    await screen.findByText(/Access granted/);
    expect(send).toHaveBeenCalledTimes(2);
    expect(send).toHaveBeenLastCalledWith("/assistant/nyxagent/sandboxes/local/consent",
      expect.objectContaining({ method: "POST", body: { generation: 2, review: "proof" } }));
  } finally {
    send.mockRestore();
    useAuthStore.setState({ user: original });
  }
});
