import type { ReactNode } from "react";
import { useSyncExternalStore } from "react";
import { act, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { ApiError } from "@/lib/api-client";
import type { KeyInfo } from "@/types/keys";
import { useAuthStore } from "@/stores/auth-store";
import type { User } from "@/types/api";
import type { OwnershipResource } from "@/types/ownership-transfers";
import { appI18n } from "@/i18n";
import { TooltipProvider } from "@/components/ui/tooltip";
import type { SshTerminalService } from "@/lib/ssh-terminal-availability";

const {
  hooks,
  mockCopyToClipboard,
  mockNavigate,
  mockToastError,
  mockToastSuccess,
  routerState,
} = vi.hoisted(() => {
  const listeners = new Set<() => void>();
  let search: Record<string, unknown> = {};
  // The page-level fixtures/mocks are reassigned per-test in beforeEach.
  const hooks = {
    key: {
      data: undefined as KeyInfo | undefined,
      isLoading: false,
      error: null as unknown,
      refetch: vi.fn(),
    },
    sshService: {
      data: undefined as SshTerminalService | undefined,
      isPending: false,
      error: null as Error | null,
    },
    canTransfer: false,
    transferResource: null as OwnershipResource | null,
    updateKey: vi.fn(),
    deleteKey: vi.fn(),
    updateEndpoint: vi.fn(),
    updateExternalApiKey: vi.fn(),
    updateUserService: vi.fn(),
    catalogEntry: undefined as unknown,
    nodes: [] as { id: string; name: string }[],
  };
  return {
    hooks,
    mockCopyToClipboard: vi.fn(),
    mockNavigate: vi.fn(),
    mockToastError: vi.fn(),
    mockToastSuccess: vi.fn(),
    routerState: {
      get search() { return search; },
      set search(next: Record<string, unknown>) {
        search = next;
        listeners.forEach((listener) => listener());
      },
      subscribe: (listener: () => void) => {
        listeners.add(listener);
        return () => { listeners.delete(listener); };
      },
      keyId: "key-1",
    },
  };
});

vi.mock("@tanstack/react-router", () => ({
  Link: ({
    children,
    to,
    ...props
  }: {
    readonly children: ReactNode;
    readonly to: string;
  }) => (
    <a href={to} {...props}>
      {children}
    </a>
  ),
  useNavigate: () => mockNavigate,
  useParams: () => ({ keyId: routerState.keyId }),
  useSearch: () => useSyncExternalStore(routerState.subscribe, () => routerState.search),
}));

vi.mock("@/components/dashboard/service-monitoring", () => ({
  ServiceMonitoring: ({ serviceId }: { serviceId: string }) => <div data-testid="service-monitoring">Monitoring {serviceId}</div>,
}));

vi.mock("@/hooks/use-keys", () => ({
  useKey: () => hooks.key,
  useUpdateKey: () => ({ mutate: hooks.updateKey, isPending: false }),
  useDeleteKey: () => ({ mutate: hooks.deleteKey, isPending: false }),
  useUpdateEndpoint: () => ({ mutate: hooks.updateEndpoint, isPending: false }),
  useUpdateExternalApiKey: () => ({
    mutate: hooks.updateExternalApiKey,
    isPending: false,
  }),
  useUpdateUserService: () => ({
    mutate: hooks.updateUserService,
    isPending: false,
  }),
  useCatalogEntry: () => ({ data: hooks.catalogEntry }),
}));

vi.mock("@/hooks/use-services", () => ({
  useService: () => hooks.sshService,
}));

vi.mock("@/hooks/use-ownership-transfers", () => ({
  useOutgoingTransfers: () => ({ data: [] }),
  useOwnershipTransferAuthorization: () => ({
    data: { can_transfer: hooks.canTransfer, resource: hooks.transferResource },
  }),
}));

vi.mock("@/components/shared/ownership-transfer-dialog", () => ({
  OwnershipTransferDialog: ({ resource }: { readonly resource: OwnershipResource }) => (
    <div role="dialog" aria-label="Transfer ownership">
      <span>{resource.id}</span>
      <span>{resource.owner_user_id}</span>
    </div>
  ),
}));

vi.mock("@/hooks/use-nodes", () => ({
  useNodes: () => ({ data: hooks.nodes }),
}));

// `AgentKeyPicker` calls `useApiKeys()` so its curl examples can render
// the picked key's preview. The page tests don't exercise the picker —
// stub the hook to return an empty list so the picker falls through to
// the "Create your first Agent Key →" affordance and tests stay focused
// on the page-level behavior.
vi.mock("@/hooks/use-api-keys", () => ({
  useApiKeys: () => ({ data: [], isLoading: false }),
}));

// `useBreadcrumbLabel` lives in the dashboard layout module, which pulls in
// the whole sidebar/auth/command-palette graph. The page only needs the
// breadcrumb side-effect, so stub it with a no-op.
vi.mock("@/components/layout/dashboard-layout", () => ({
  useBreadcrumbLabel: () => {},
}));

// Heavy editable children that live in their own files — stub them so the
// tests exercise the page's own logic, not these widgets' internals.
vi.mock("@/components/dashboard/routing-section", () => ({
  RoutingSection: ({ readOnly }: { readonly readOnly?: boolean }) => (
    <div
      data-testid="routing-section"
      data-readonly={String(Boolean(readOnly))}
    >
      Routing
    </div>
  ),
}));
vi.mock("@/components/shared/default-headers-editor", () => ({
  DefaultHeadersEditor: () => <div data-testid="default-headers-editor" />,
}));
vi.mock("@/components/shared/ws-frame-injections-editor", () => ({
  WsFrameInjectionsEditor: () => <div data-testid="ws-frame-editor" />,
}));
vi.mock("@/components/dashboard/ssh-service-instructions", () => ({
  SshServiceInstructions: () => <div data-testid="ssh-instructions" />,
}));
vi.mock("@/components/dashboard/add-key-dialog", () => ({
  AddKeyDialog: ({
    open,
    reconnectKey,
  }: {
    readonly open: boolean;
    readonly reconnectKey?: KeyInfo | null;
  }) =>
    open ? (
      <div
        data-testid="add-key-dialog"
        data-reconnect={reconnectKey?.id ?? ""}
      />
    ) : null,
}));

vi.mock("sonner", () => ({
  toast: { success: mockToastSuccess, error: mockToastError },
}));

vi.mock("@/lib/utils", async () => {
  const actual =
    await vi.importActual<typeof import("@/lib/utils")>("@/lib/utils");
  return { ...actual, copyToClipboard: mockCopyToClipboard };
});

vi.mock("@/components/dashboard/service-history", async () => ({ ...(await vi.importActual<typeof import("@/components/dashboard/service-history")>("@/components/dashboard/service-history")), ServiceHistory: ({ serviceId }: { serviceId: string }) => <div data-testid="history">{serviceId}</div> }));

import { KeyDetailPage } from "./key-detail";

/** A fully-populated, user-managed, non-SSH HTTP key. */
function makeKey(overrides: Partial<KeyInfo> = {}): KeyInfo {
  return {
    id: "key-1",
    label: "My OpenAI",
    slug: "openai-x",
    endpoint_url: "https://api.openai.com/v1",
    endpoint_id: "ep-1",
    api_key_id: "ak-1",
    credential_type: "api_key",
    auth_method: "bearer",
    auth_key_name: "Authorization",
    status: "active",
    catalog_service_id: "cat-1",
    catalog_service_slug: "openai",
    catalog_service_name: "OpenAI",
    node_id: null,
    node_priority: 0,
    is_active: true,
    custom_user_agent: null,
    default_request_headers: null,
    ws_frame_injections: [],
    auto_connected: false,
    source_app_id: null,
    source_app_name: null,
    expires_at: null,
    last_used_at: null,
    error_message: null,
    created_at: "2026-01-01T00:00:00Z",
    service_type: "http",
    ssh_host: null,
    ssh_port: null,
    ssh_ca_public_key: null,
    ssh_allowed_principals: null,
    ssh_certificate_ttl_minutes: null,
    openapi_spec_url: null,
    credential_source: { type: "personal" },
    permission_setup_url: null,
    permission_setup_scopes: null,
    ...overrides,
  };
}

beforeEach(() => {
  hooks.canTransfer = false;
  hooks.transferResource = {
    id: "cat-1",
    name: "OpenAI",
    owner_user_id: "catalog-owner",
    slug: "openai",
    platform: null,
  };
  useAuthStore.setState({ user: { id: "owner-1" } as User });
  routerState.keyId = "key-1";
  vi.clearAllMocks();
  mockNavigate.mockImplementation((options: { search?: Record<string, unknown> }) => {
    if (options.search) routerState.search = options.search;
  });
  routerState.search = {};
  hooks.key = {
    data: makeKey(),
    isLoading: false,
    error: null,
    refetch: vi.fn(),
  };
  hooks.catalogEntry = undefined;
  hooks.sshService = { data: undefined, isPending: false, error: null };
  hooks.nodes = [];
  mockCopyToClipboard.mockResolvedValue(undefined);
});

it("opens a linked credential subsection and updates the URL when switching tabs", async () => {
  routerState.search = { tab: "advanced" };
  render(<KeyDetailPage />);
  expect(screen.getByRole("tab", { name: "Advanced" })).toHaveAttribute("aria-selected", "true");
  await userEvent.click(screen.getByRole("tab", { name: "Overview" }));
  expect(mockNavigate).toHaveBeenLastCalledWith({
    to: "/keys/$keyId", params: { keyId: "key-1" }, search: { tab: "overview" }, replace: true,
  });
  expect(screen.getByRole("tab", { name: "Overview" })).toHaveAttribute("aria-selected", "true");
});

describe("KeyDetailPage — Google permissions", () => {
  it("shows the reported partial Workspace grant and refreshes saved evidence", async () => {
    hooks.key.data = makeKey({
      credential_type: "oauth2",
      catalog_service_slug: "api-google-workspace",
      granted_scopes: ["openid", "email", "https://www.googleapis.com/auth/calendar.readonly"],
      last_authorized_at: "2026-09-30T09:00:00Z",
    });
    render(<KeyDetailPage />);

    expect(within(screen.getByText("Drive, Docs, Sheets, Slides").parentElement!).getByText("Not granted")).toBeVisible();
    expect(within(screen.getByText("Calendar").parentElement!).getByText("Read only")).toBeVisible();
    expect(within(screen.getByText("Gmail send").parentElement!).getByText("Not granted")).toBeVisible();
    await userEvent.setup().click(screen.getByText("Reported OAuth scopes"));
    expect(screen.getByText("https://www.googleapis.com/auth/calendar.readonly")).toBeVisible();
    await userEvent.setup().click(screen.getByRole("button", { name: "Refresh saved permissions" }));
    expect(hooks.key.refetch).toHaveBeenCalledTimes(1);
  });

  it("shows unknown permissions when Google did not report scopes", () => {
    hooks.key.data = makeKey({
      credential_type: "oauth2",
      catalog_service_slug: "api-google-gmail",
      granted_scopes: null,
    });
    render(<KeyDetailPage />);

    expect(within(screen.getByText("Gmail read").parentElement!).getByText("Unknown")).toBeVisible();
    expect(within(screen.getByText("Gmail send").parentElement!).getByText("Unknown")).toBeVisible();
    expect(screen.queryByText("Reported OAuth scopes")).not.toBeInTheDocument();
  });

  it.each([
    ["api-google-calendar", "Calendar", "https://www.googleapis.com/auth/calendar.readonly", "Read only"],
    ["api-google-drive", "Drive, Docs, Sheets, Slides", "https://www.googleapis.com/auth/drive.file", "App files"],
    ["api-google-docs", "Docs", "https://www.googleapis.com/auth/drive.file", "App files"],
    ["api-google-sheets", "Sheets", "https://www.googleapis.com/auth/drive.file", "App files"],
    ["api-google-slides", "Slides", "https://www.googleapis.com/auth/drive.file", "App files"],
  ])("shows the relevant grant for %s", (slug, label, scope, access) => {
    hooks.key.data = makeKey({
      credential_type: "oauth2",
      catalog_service_slug: slug,
      granted_scopes: [scope],
    });
    render(<KeyDetailPage />);

    expect(within(screen.getByText(label).parentElement!).getByText(access)).toBeVisible();
    expect(screen.queryByText("Gmail send")).not.toBeInTheDocument();
  });
});

describe("KeyDetailPage — load states", () => {
  it.each([
    new TypeError("Failed to fetch"),
    new ApiError(503, { error: "unavailable", error_code: -1, message: "Temporarily unavailable" }),
  ])("preserves an endpoint draft through a transient refresh failure: %s", async (error) => {
    const user = userEvent.setup();
    const view = render(<KeyDetailPage />);
    const pencil = screen.getByText("https://api.openai.com/v1").parentElement!.querySelector("button")!;
    await user.click(pencil);
    const input = screen.getByDisplayValue("https://api.openai.com/v1");
    await user.clear(input);
    await user.type(input, "https://draft.example.com/v1");

    hooks.key.error = error;
    view.rerender(<KeyDetailPage />);
    expect(screen.getByDisplayValue("https://draft.example.com/v1")).toBeVisible();
    await user.click(screen.getByRole("button", { name: "Retry" }));
    expect(hooks.key.refetch).toHaveBeenCalledTimes(1);
    expect(hooks.updateEndpoint).not.toHaveBeenCalled();

    hooks.key.error = null;
    hooks.key.data = makeKey({ endpoint_url: "https://updated.example.com/v1" });
    view.rerender(<KeyDetailPage />);
    expect(screen.getByDisplayValue("https://draft.example.com/v1")).toBeVisible();
  });

  it.each(["service", "identity"])("discards drafts and destructive confirmation on a %s switch", async (switchKind) => {
    const user = userEvent.setup();
    const view = render(<KeyDetailPage />);
    await user.click(screen.getByText("https://api.openai.com/v1").parentElement!.querySelector("button")!);
    const input = screen.getByDisplayValue("https://api.openai.com/v1");
    await user.clear(input);
    await user.type(input, "https://old-draft.example.com/v1");
    await user.click(screen.getByRole("button", { name: "Delete" }));
    expect(screen.getByRole("dialog")).toBeInTheDocument();

    if (switchKind === "service") {
      routerState.keyId = "key-2";
      hooks.key.data = makeKey({ id: "key-2", label: "Other service", endpoint_id: "ep-2" });
    } else {
      act(() => useAuthStore.setState({ user: { id: "owner-2" } as User }));
    }
    view.rerender(<KeyDetailPage />);
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    expect(screen.queryByDisplayValue("https://old-draft.example.com/v1")).not.toBeInTheDocument();
    expect(hooks.deleteKey).not.toHaveBeenCalled();
    expect(hooks.updateEndpoint).not.toHaveBeenCalled();
  });

  it("renders skeletons while the key query is loading", () => {
    hooks.key = {
      data: undefined,
      isLoading: true,
      error: null,
      refetch: vi.fn(),
    };

    const { container } = render(<KeyDetailPage />);

    // Loading branch renders skeleton placeholders (1 header + 4 grid), no label.
    expect(container.querySelectorAll(".animate-pulse").length).toBe(5);
    expect(screen.queryByText("My OpenAI")).not.toBeInTheDocument();
  });

  it("shows a Not Found header and the API error message with retry on error", async () => {
    const refetch = vi.fn();
    hooks.key = {
      data: undefined,
      isLoading: false,
      error: new ApiError(404, {
        error: "not_found",
        error_code: 1404,
        message: "Key does not exist",
      }),
      refetch,
    };

    render(<KeyDetailPage />);

    expect(
      screen.getByRole("heading", { name: "Service details unavailable" }),
    ).toBeInTheDocument();
    expect(screen.getByText("Key does not exist")).toBeInTheDocument();

    await userEvent
      .setup()
      .click(screen.getByRole("button", { name: "Retry" }));
    expect(refetch).toHaveBeenCalledTimes(1);
  });
});

describe("KeyDetailPage — core rendering", () => {
  it("prioritizes identity, health, endpoint and API usage before advanced controls", async () => {
    const user = userEvent.setup();
    render(<KeyDetailPage />);

    // Label heading + catalog-name/proxy-path subtitle.
    expect(screen.getByText("My OpenAI")).toBeInTheDocument();
    expect(screen.getByText("OpenAI -- /proxy/s/openai-x")).toBeInTheDocument();

    // Endpoint card shows the target URL.
    expect(screen.getByText("https://api.openai.com/v1")).toBeInTheDocument();

    // API Key card: credential type. Both the credential status badge and the
    // service-availability badge read "Active", so just assert the pair exists.
    expect(screen.getByText("Type: api_key")).toBeInTheDocument();
    expect(screen.getAllByText("Saved, not verified")).toHaveLength(2);

    // Service card: auth method + auth key surfaced from the hook, and the
    // slug-derived proxy path.
    expect(screen.getByText("bearer")).toBeInTheDocument();
    expect(screen.getByText("Authorization")).toBeInTheDocument();
    expect(screen.getByText("/proxy/s/openai-x")).toBeInTheDocument();

    // API Usage is on the default Overview tab so verification is immediate.
    expect(screen.getByText("API Usage")).toBeInTheDocument();
    expect(screen.getByRole("tabpanel", { name: "Overview" })).toBeVisible();
    expect(
      screen.queryByRole("tabpanel", { name: "Advanced" }),
    ).not.toBeInTheDocument();

    // Advanced configuration stays reachable without taking over first scan.
    await user.click(screen.getByRole("tab", { name: "Advanced" }));
    expect(screen.getByTestId("routing-section")).toHaveAttribute(
      "data-readonly",
      "false",
    );
  });

  it("renders the credential blocked notice when the service is active but its credential is expired", () => {
    hooks.key.data = makeKey({ status: "expired" });

    render(<KeyDetailPage />);

    // deriveServiceBadge → active service + non-active credential = Unavailable.
    expect(screen.getByText("Unavailable")).toBeInTheDocument();
    expect(
      screen.getByText(
        /Real requests will fail until the credential is restored/,
      ),
    ).toBeInTheDocument();
  });

  it("opens reconnect mode for failed OAuth-backed services", async () => {
    const user = userEvent.setup();
    hooks.key.data = makeKey({
      status: "failed",
      credential_type: "oauth2",
      auth_method: "oauth2",
      error_message: "OAuth denied",
    });
    hooks.catalogEntry = {
      slug: "openai",
      provider_type: "oauth2",
    };

    render(<KeyDetailPage />);

    await user.click(screen.getByRole("button", { name: /reconnect/i }));

    expect(screen.getByTestId("add-key-dialog")).toHaveAttribute(
      "data-reconnect",
      "key-1",
    );
  });

  it.each([true, false])("gates permission editing on supports_oauth_scopes=%s", (supported) => {
    hooks.key.data = makeKey({ status: "active", credential_type: "oauth2" });
    hooks.catalogEntry = { slug: "api-notion", provider_type: "oauth2", supports_oauth_scopes: supported };
    render(<KeyDetailPage />);
    const manage = screen.queryByRole("button", { name: /Manage permissions/i });
    if (supported) expect(manage).toBeInTheDocument();
    else expect(manage).not.toBeInTheDocument();
  });

  it("uses continue authentication copy for pending OAuth-backed services", async () => {
    const user = userEvent.setup();
    hooks.key.data = makeKey({
      status: "pending_auth",
      credential_type: "oauth2",
      auth_method: "oauth2",
    });
    hooks.catalogEntry = {
      slug: "openai",
      provider_type: "oauth2",
    };

    render(<KeyDetailPage />);

    await user.click(
      screen.getByRole("button", { name: /continue authentication/i }),
    );

    expect(screen.getByTestId("add-key-dialog")).toHaveAttribute(
      "data-reconnect",
      "key-1",
    );
  });

  it("hides reconnect for read-only org-inherited OAuth services", () => {
    hooks.key.data = makeKey({
      status: "failed",
      credential_type: "oauth2",
      auth_method: "oauth2",
      credential_source: {
        type: "org",
        org_id: "org-1",
        org_name: "Acme Org",
        avatar_url: null,
        role: "member",
        allowed: true,
      },
    });
    hooks.catalogEntry = {
      slug: "openai",
      provider_type: "oauth2",
    };

    render(<KeyDetailPage />);

    expect(
      screen.queryByRole("button", { name: /reconnect/i }),
    ).not.toBeInTheDocument();
    expect(screen.getByText("Shared from Acme Org")).toBeInTheDocument();
  });
});

describe("KeyDetailPage — edit flows", () => {
  it("renames the label via useUpdateKey with the trimmed value", async () => {
    const user = userEvent.setup();
    render(<KeyDetailPage />);

    // The pencil next to the label opens the inline editor (first edit button).
    const editButtons = screen.getAllByRole("button");
    // Open label editor: the heading's sibling pencil button.
    const labelHeading = screen.getByText("My OpenAI");
    const pencil = labelHeading.parentElement?.querySelector("button");
    expect(pencil).toBeTruthy();
    await user.click(pencil as HTMLElement);

    const input = screen.getByDisplayValue("My OpenAI");
    await user.clear(input);
    await user.type(input, "  Renamed Key  ");
    // Save (the check button) commits.
    await user.keyboard("{Enter}");

    expect(hooks.updateKey).toHaveBeenCalledTimes(1);
    expect(hooks.updateKey.mock.calls[0]![0]).toEqual({
      keyId: "key-1",
      label: "Renamed Key",
    });
    // Drive the success path.
    hooks.updateKey.mock.calls[0]![1].onSuccess();
    expect(mockToastSuccess).toHaveBeenCalledWith("Label updated");
    expect(editButtons.length).toBeGreaterThan(0);
  });

  it("updates the endpoint URL via useUpdateEndpoint", async () => {
    const user = userEvent.setup();
    render(<KeyDetailPage />);

    const endpointCode = screen.getByText("https://api.openai.com/v1");
    const pencil = endpointCode.parentElement?.querySelector("button");
    await user.click(pencil as HTMLElement);

    const input = screen.getByDisplayValue("https://api.openai.com/v1");
    await user.clear(input);
    await user.type(input, "https://proxy.example.com/v1");
    // Two icon buttons: cancel (X) then save (Check). Save is the last.
    const iconButtons = within(
      input.closest("div") as HTMLElement,
    ).getAllByRole("button");
    await user.click(iconButtons[iconButtons.length - 1]!);

    expect(hooks.updateEndpoint).toHaveBeenCalledTimes(1);
    expect(hooks.updateEndpoint.mock.calls[0]![0]).toEqual({
      endpointId: "ep-1",
      url: "https://proxy.example.com/v1",
    });
    hooks.updateEndpoint.mock.calls[0]![1].onSuccess();
    expect(mockToastSuccess).toHaveBeenCalledWith("Endpoint updated");
  });

  it("saves an OpenAPI spec URL via useUpdateEndpoint", async () => {
    const user = userEvent.setup();
    render(<KeyDetailPage />);
    await user.click(screen.getByRole("tab", { name: "Advanced" }));

    // "Not set" badges mark both the empty OpenAPI spec section and the
    // empty Recommended Skills section; the OpenAPI card renders first.
    const notSet = screen.getAllByText("Not set")[0]!;
    const pencil = notSet.parentElement?.querySelector("button");
    await user.click(pencil as HTMLElement);

    const input = document.querySelector<HTMLInputElement>('input[type="url"]');
    expect(input).toBeTruthy();
    await user.type(
      input as HTMLInputElement,
      "https://api.openai.com/openapi.json",
    );
    const iconButtons = within(
      (input as HTMLInputElement).closest("div") as HTMLElement,
    ).getAllByRole("button");
    await user.click(iconButtons[iconButtons.length - 1]!);

    expect(hooks.updateEndpoint).toHaveBeenCalledTimes(1);
    expect(hooks.updateEndpoint.mock.calls[0]![0]).toEqual({
      endpointId: "ep-1",
      openapi_spec_url: "https://api.openai.com/openapi.json",
    });
    hooks.updateEndpoint.mock.calls[0]![1].onSuccess();
    expect(mockToastSuccess).toHaveBeenCalledWith("OpenAPI spec URL saved");
  });

  it("rotates the credential via useUpdateExternalApiKey", async () => {
    const user = userEvent.setup();
    render(<KeyDetailPage />);

    await user.click(
      screen.getByRole("button", { name: /Rotate Credentials/i }),
    );
    const input = screen.getByPlaceholderText("Enter new credential");
    await user.type(input, "sk-new-secret");
    await user.click(screen.getByRole("button", { name: "Save" }));

    expect(hooks.updateExternalApiKey).toHaveBeenCalledTimes(1);
    expect(hooks.updateExternalApiKey.mock.calls[0]![0]).toEqual({
      keyId: "ak-1",
      credential: "sk-new-secret",
    });
    hooks.updateExternalApiKey.mock.calls[0]![1].onSuccess();
    expect(mockToastSuccess).toHaveBeenCalledWith("Credential rotated");
  });

  it("toggles the service disabled via useUpdateUserService and surfaces an error toast on failure", async () => {
    const user = userEvent.setup();
    render(<KeyDetailPage />);

    await user.click(screen.getByRole("button", { name: /Disable/i }));

    expect(hooks.updateUserService).toHaveBeenCalledTimes(1);
    expect(hooks.updateUserService.mock.calls[0]![0]).toEqual({
      serviceId: "key-1",
      is_active: false,
    });
    // Drive the error path → toast.error with the API message.
    hooks.updateUserService.mock.calls[0]![1].onError(
      new ApiError(403, {
        error: "forbidden",
        error_code: 1403,
        message: "Not allowed",
      }),
    );
    expect(mockToastError).toHaveBeenCalledWith("Not allowed");
  });

  it("shows missing-credential recovery and blocks direct enable", async () => {
    const user = userEvent.setup();
    hooks.catalogEntry = { provider_type: "oauth2", name: "OpenAI" };
    hooks.key.data = makeKey({
      api_key_id: null,
      credential_type: "none",
      credential_missing: true,
      is_active: false,
      status: "active",
    });

    render(<KeyDetailPage />);

    expect(screen.getByText("Credential missing")).toBeInTheDocument();
    expect(
      screen.getByText(/The stored credential no longer exists/i),
    ).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Enable" })).toBeDisabled();
    expect(
      screen.queryByRole("button", { name: "Manage permissions" }),
    ).not.toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: /Reconnect/ }));
    expect(screen.getByTestId("add-key-dialog")).toHaveAttribute(
      "data-reconnect",
      "key-1",
    );
    expect(screen.getByRole("button", { name: "Delete" })).toBeInTheDocument();
    expect(hooks.updateUserService).not.toHaveBeenCalled();
  });

  it("saves a custom User-Agent via useUpdateUserService", async () => {
    const user = userEvent.setup();
    render(<KeyDetailPage />);
    await user.click(screen.getByRole("tab", { name: "Advanced" }));

    // The User-Agent row shows a "Passthrough (default)" badge with a pencil.
    const uaLabel = screen.getByText("User-Agent");
    const uaRow = uaLabel.parentElement as HTMLElement;
    const pencil = within(uaRow).getAllByRole("button")[0]!;
    await user.click(pencil);

    const input = screen.getByPlaceholderText("Passthrough (default)");
    await user.type(input, "MyAgent/1.0");
    // Save = first icon button (Check) inside the editing row.
    const saveBtn = within(input.closest("div") as HTMLElement).getAllByRole(
      "button",
    )[0]!;
    await user.click(saveBtn);

    expect(hooks.updateUserService).toHaveBeenCalledTimes(1);
    expect(hooks.updateUserService.mock.calls[0]![0]).toEqual({
      serviceId: "key-1",
      custom_user_agent: "MyAgent/1.0",
    });
    hooks.updateUserService.mock.calls[0]![1].onSuccess();
    expect(mockToastSuccess).toHaveBeenCalledWith("Custom User-Agent saved");
  });

  it("keeps the admin-only explanation stable while toggling the policy", async () => {
    const user = userEvent.setup();
    hooks.key.data = makeKey({
      admin_only: false,
      credential_source: {
        type: "org",
        org_id: "org-1",
        org_name: "Acme Org",
        avatar_url: null,
        role: "admin",
        allowed: true,
      },
    });

    render(<KeyDetailPage />);
    await user.click(screen.getByRole("tab", { name: "Advanced" }));

    const explanation =
      "When enabled, regular organization members cannot proxy this service. Organization admins retain access.";
    expect(screen.getByText(explanation)).toBeInTheDocument();

    await user.click(
      screen.getByRole("switch", { name: "Admin-only execution" }),
    );

    expect(hooks.updateUserService).toHaveBeenCalledWith(
      { serviceId: "key-1", admin_only: true },
      expect.any(Object),
    );
    expect(screen.getByText(explanation)).toBeInTheDocument();
  });

  it("does not offer the organization policy for a personal service", async () => {
    const user = userEvent.setup();

    render(<KeyDetailPage />);
    await user.click(screen.getByRole("tab", { name: "Advanced" }));

    expect(
      screen.queryByRole("switch", { name: "Admin-only execution" }),
    ).not.toBeInTheDocument();
  });
});

describe("KeyDetailPage — delete flow", () => {
  it("uses the current language for the completed removal's history action", async () => {
    const user = userEvent.setup();
    const view = render(<KeyDetailPage />);
    try {
      await user.click(screen.getByRole("button", { name: /^Delete$/i }));
      await user.click(within(await screen.findByRole("dialog")).getByRole("button", { name: "Delete" }));
      await act(async () => { await appI18n.changeLanguage("zh-CN"); });
      act(() => hooks.deleteKey.mock.calls[0]![1].onSuccess({ deleted: true, upstream_revocation_scheduled: true }));
      const action = mockToastSuccess.mock.calls.at(-1)![1].action;
      expect(action.label).toBe("查看历史记录");
      act(() => action.onClick());
      expect(mockNavigate).toHaveBeenLastCalledWith({ to: "/keys/$keyId", params: { keyId: "key-1" } });
    } finally {
      view.unmount();
      await appI18n.changeLanguage("en");
    }
  });

  it("opens the confirm dialog and deletes via useDeleteKey then navigates to /keys", async () => {
    const user = userEvent.setup();
    render(<KeyDetailPage />);

    await user.click(screen.getByRole("button", { name: /^Delete$/i }));

    // Dialog renders in a portal under document.body.
    const dialog = await screen.findByRole("dialog");
    expect(within(dialog).getByText("Delete service")).toBeInTheDocument();

    await user.click(within(dialog).getByRole("button", { name: "Delete" }));

    expect(hooks.deleteKey).toHaveBeenCalledTimes(1);
    expect(hooks.deleteKey.mock.calls[0]![0]).toBe("key-1");
    // Drive success → toast + navigation back to the keys list.
    act(() => {
      hooks.deleteKey.mock.calls[0]![1].onSuccess({
        message: "Deleted",
        deleted: true,
        upstream_revocation_scheduled: true,
      });
    });
    expect(mockToastSuccess).toHaveBeenCalledWith(
      "Removed from NyxID. Upstream revocation scheduled.",
      expect.objectContaining({ action: expect.objectContaining({ label: "View history" }), duration: 15000 }),
    );
    expect(mockNavigate).toHaveBeenCalledWith({ to: "/keys", search: {} });
    act(() => mockToastSuccess.mock.calls.at(-1)![1].action.onClick());
    expect(mockNavigate).toHaveBeenLastCalledWith({ to: "/keys/$keyId", params: { keyId: "key-1" } });
  });

  it("renders the 11500 payload and retries with token scope", async () => {
    hooks.key.data = makeKey({
      revocation: { revokes_grant: true },
      catalog_service_name: "GitHub",
    });
    const user = userEvent.setup();
    render(<KeyDetailPage />);

    await user.click(screen.getByRole("button", { name: /^Delete$/i }));
    expect(
      screen.getByText(
        "This de-authorizes NyxID from your GitHub account; you'll see the consent screen if you reconnect.",
      ),
    ).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Delete" }));

    act(() => {
      hooks.deleteKey.mock.calls[0]![1].onError(
        new ApiError(409, {
          error: "grant_cascade_confirmation_required",
          error_code: 11500,
          message: "Confirmation required",
          details: {
            provider_slug: "github",
            provider_name: "GitHub",
            revokes_grant: true,
            siblings: [
              {
                user_service_id: "service-2",
                name: "GitHub Issues",
                slug: "github-issues",
              },
            ],
            unaffected_other_app: [],
            token_scope_available: true,
          },
        }),
      );
    });

    await user.click(
      await screen.findByRole("button", { name: "Remove only this service" }),
    );
    expect(hooks.deleteKey.mock.calls[1]![0]).toEqual({
      keyId: "key-1",
      grantScope: "token",
    });
  });
});

describe("KeyDetailPage — API usage section", () => {
  it("copies the proxy base URL to the clipboard", async () => {
    const user = userEvent.setup();
    render(<KeyDetailPage />);

    const proxyUrl = `${window.location.origin}/api/v1/proxy/s/openai-x`;
    // The proxy URL is shown inside a <pre> with a copy button beside it.
    const pre = screen.getByText(proxyUrl);
    const copyBtn = pre.parentElement?.querySelector("button");
    await user.click(copyBtn as HTMLElement);

    await waitFor(() =>
      expect(mockCopyToClipboard).toHaveBeenCalledWith(proxyUrl),
    );
    expect(mockToastSuccess).toHaveBeenCalledWith("Proxy URL copied");
  });

  it("shows a vendor-prefixed model example for OpenRouter keys", () => {
    hooks.key.data = makeKey({
      label: "My OpenRouter",
      slug: "llm-openrouter",
      endpoint_url: "https://openrouter.ai/api/v1",
      catalog_service_slug: "llm-openrouter",
      catalog_service_name: "OpenRouter API",
    });

    render(<KeyDetailPage />);

    // OpenRouter rejects bare model IDs — the curl example must use the
    // `vendor/model` form, and the generic "replace gpt-4o with your
    // provider's model" note must NOT render (the example is already
    // provider-correct).
    const body = document.body.textContent ?? "";
    expect(body).toContain('"model":"openai/gpt-4o"');
    expect(body).not.toMatch(/with your provider('|’)s model/);
  });
});

describe("KeyDetailPage — org read-only branch", () => {
  it("shows the shared-from-org banner and hides edit/delete controls for non-admin org members", async () => {
    const user = userEvent.setup();
    hooks.key.data = makeKey({
      credential_source: {
        type: "org",
        org_id: "org-1",
        org_name: "Acme Org",
        role: "member",
        allowed: true,
      },
    });

    render(<KeyDetailPage />);

    expect(screen.getByText("Shared from Acme Org")).toBeInTheDocument();
    // Read-only: no Delete or Deactivate buttons, routing widget read-only.
    expect(
      screen.queryByRole("button", { name: /^Delete$/i }),
    ).not.toBeInTheDocument();
    expect(
      screen.queryByRole("button", { name: /Disable/i }),
    ).not.toBeInTheDocument();
    await user.click(screen.getByRole("tab", { name: "Advanced" }));
    expect(screen.getByTestId("routing-section")).toHaveAttribute(
      "data-readonly",
      "true",
    );
    // Label heading still shown but with no inline edit pencil.
    const heading = screen.getByText("My OpenAI");
    expect(heading.parentElement?.querySelector("button")).toBeNull();
    expect(screen.queryByRole("button", { name: "Change service icon" })).not.toBeInTheDocument();
  });
});

describe("KeyDetailPage — auto-connected branch", () => {
  it("lets the owner set an icon for an auto-connected service", async () => {
    const user = userEvent.setup();
    hooks.key.data = makeKey({ auto_connected: true, icon_url: null });
    render(<KeyDetailPage />);

    await user.click(screen.getByRole("button", { name: "Change service icon" }));
    await user.type(screen.getByLabelText("Image URL"), "https://example.com/service.svg");
    await user.click(screen.getByRole("button", { name: "Save" }));

    expect(hooks.updateKey).toHaveBeenCalledWith(
      { keyId: "key-1", icon_url: "https://example.com/service.svg" },
      expect.any(Object),
    );
  });

  it("renders the platform-managed service details card instead of editors", () => {
    hooks.key.data = makeKey({
      endpoint_url: "https://platform.internal.example/v1",
      auto_connected: true,
      api_key_id: null,
      credential_type: "none",
      auth_method: "none",
      source_app_name: "Wizard",
    });

    render(<KeyDetailPage />);

    expect(screen.getByText("Service Details")).toBeInTheDocument();
    expect(screen.getByText("Connected via Wizard")).toBeInTheDocument();
    expect(
      screen.getByText("None (no credentials required)"),
    ).toBeInTheDocument();
    expect(screen.getByText("Platform managed")).toBeInTheDocument();
    expect(
      screen.queryByText("https://platform.internal.example/v1"),
    ).not.toBeInTheDocument();
    // No node bound → routing shows Direct.
    expect(screen.getByText("Direct")).toBeInTheDocument();
    // Editable sections (e.g. the rotate button) are absent.
    expect(
      screen.queryByRole("button", { name: /Rotate Credentials/i }),
    ).not.toBeInTheDocument();
  });

  it("uses a catalog /v1 base only to shape the proxy example path", () => {
    const catalogBaseUrl = "https://platform.internal.example/v1";
    hooks.key.data = makeKey({
      endpoint_url: undefined,
      auto_connected: true,
      api_key_id: null,
      credential_type: "none",
      auth_method: "none",
    });
    hooks.catalogEntry = {
      slug: "openai",
      name: "OpenAI",
      base_url: catalogBaseUrl,
      service_type: "http",
    };

    render(<KeyDetailPage />);

    const body = document.body.textContent ?? "";
    const proxyUrl = `${window.location.origin}/api/v1/proxy/s/openai-x`;
    expect(body).toContain(`${proxyUrl}/chat/completions`);
    expect(body).not.toContain(`${proxyUrl}/v1/chat/completions`);
    expect(body).not.toContain(catalogBaseUrl);
  });

  it("keeps /v1 in the proxy example when the catalog base has no /v1 suffix", () => {
    const catalogBaseUrl = "https://platform.internal.example/api";
    hooks.key.data = makeKey({
      endpoint_url: undefined,
      auto_connected: true,
      api_key_id: null,
      credential_type: "none",
      auth_method: "none",
    });
    hooks.catalogEntry = {
      slug: "openai",
      name: "OpenAI",
      base_url: catalogBaseUrl,
      service_type: "http",
    };

    render(<KeyDetailPage />);

    const body = document.body.textContent ?? "";
    const proxyUrl = `${window.location.origin}/api/v1/proxy/s/openai-x`;
    expect(body).toContain(`${proxyUrl}/v1/chat/completions`);
    expect(body).not.toContain(`${proxyUrl}/chat/completions`);
    expect(body).not.toContain(catalogBaseUrl);
  });
});

describe("KeyDetailPage — provider connect callback", () => {
  it("toasts success and clears the provider_status search param", async () => {
    routerState.search = { provider_status: "success" };

    render(<KeyDetailPage />);

    await waitFor(() =>
      expect(mockToastSuccess).toHaveBeenCalledWith(
        "Service connected successfully",
      ),
    );
    expect(mockNavigate).toHaveBeenCalledWith({
      to: ".",
      search: {},
      replace: true,
    });
  });

  it("toasts the backend message and clears the search param when provider_status is error", async () => {
    routerState.search = {
      provider_status: "error",
      message: "OAuth was denied by the provider",
    };

    render(<KeyDetailPage />);

    await waitFor(() =>
      expect(mockToastError).toHaveBeenCalledWith(
        "OAuth was denied by the provider",
      ),
    );
    expect(mockToastSuccess).not.toHaveBeenCalled();
    expect(mockNavigate).toHaveBeenCalledWith({
      to: ".",
      search: {},
      replace: true,
    });
  });

  it("falls back to a generic message when provider_status is error with no message", async () => {
    routerState.search = { provider_status: "error" };

    render(<KeyDetailPage />);

    // `search.message ?? "Failed to connect service"` — the fallback fires
    // when the callback carried no human-readable reason.
    await waitFor(() =>
      expect(mockToastError).toHaveBeenCalledWith("Failed to connect service"),
    );
  });
});

describe("KeyDetailPage — node-routed extras", () => {
  it("keeps node setup behind advanced disclosure", async () => {
    const user = userEvent.setup();
    hooks.nodes = [{ id: "node-9", name: "Edge Node" }];
    hooks.key.data = makeKey({ node_id: "node-9" });

    render(<KeyDetailPage />);

    expect(screen.getByText("API Usage")).toBeInTheDocument();
    await user.click(screen.getByRole("tab", { name: "Advanced" }));
    // Node Setup helper card appears for node-routed non-SSH keys.
    expect(screen.getByText("Node Setup")).toBeInTheDocument();
    // The setup command embeds the slug.
    expect(
      screen.getByText(/nyxid node credentials setup --service openai-x/),
    ).toBeInTheDocument();
  });
});

describe("KeyDetailPage — SSH branch", () => {
  const sshService: SshTerminalService = {
    id: "ssh-svc-1",
    is_active: true,
    service_type: "ssh",
    ssh_config: {
      host: "fixture.test",
      port: 22,
      ssh_auth_mode: "cert",
      certificate_auth_enabled: true,
      certificate_ttl_minutes: 15,
      allowed_principals: ["deploy"],
      ca_public_key: null,
    },
  };

  it("uses service configuration even when the connection has a CA public key", async () => {
    hooks.key.data = makeKey({
      service_type: "ssh",
      catalog_service_id: "ssh-svc-1",
      ssh_ca_public_key: "ssh-ed25519 fixture",
    });
    hooks.sshService.isPending = true;
    const user = userEvent.setup();
    const page = <TooltipProvider><KeyDetailPage /></TooltipProvider>;
    const { rerender } = render(page);
    const terminal = screen.getByRole("button", { name: "Terminal" });
    expect(terminal).toHaveAccessibleDescription("Checking SSH service configuration…");

    hooks.sshService = { data: undefined, isPending: false, error: new Error("offline") };
    rerender(<TooltipProvider><KeyDetailPage /></TooltipProvider>);
    expect(terminal).toHaveAccessibleDescription("Could not load SSH service configuration. Try again.");

    hooks.sshService = {
      data: { ...sshService, ssh_config: { ...sshService.ssh_config!, certificate_auth_enabled: false } },
      isPending: false,
      error: null,
    };
    rerender(<TooltipProvider><KeyDetailPage /></TooltipProvider>);
    expect(terminal).toHaveAttribute("aria-disabled", "true");
    expect(terminal).toHaveAccessibleDescription(/certificate authentication is not enabled/i);
    act(() => terminal.focus());
    expect(await screen.findByRole("tooltip")).toHaveTextContent(/certificate authentication is not enabled/i);
    await user.keyboard("{Enter}");
    await user.click(terminal);
    expect(mockNavigate).not.toHaveBeenCalled();
  });

  it.each([
    ["node_key", ["deploy"], null],
    ["proxy_only", ["deploy"], /proxy-only/i],
    ["node_key", [], /no ssh principal/i],
  ] as const)("uses connection mode %s and catalog principals %j", async (mode, principals, reason) => {
    hooks.key.data = makeKey({
      service_type: "ssh",
      catalog_service_id: "ssh-svc-1",
      ssh_auth_mode: mode,
      ssh_allowed_principals: ["stale-principal"],
    });
    hooks.sshService.data = {
      ...sshService,
      ssh_config: { ...sshService.ssh_config!, allowed_principals: principals },
    };
    const user = userEvent.setup();
    render(<TooltipProvider><KeyDetailPage /></TooltipProvider>);
    const terminal = screen.getByRole("button", { name: "Terminal" });
    await user.click(terminal);
    if (reason) {
      expect(terminal).toHaveAccessibleDescription(reason);
      expect(mockNavigate).not.toHaveBeenCalled();
    } else {
      expect(mockNavigate).toHaveBeenCalledWith({
        to: "/ssh/$serviceId/terminal",
        params: { serviceId: "ssh-svc-1" },
        search: { principal: "deploy", returnKeyId: "key-1" },
      });
    }
  });

  it("renders SSH connection details and routes the terminal button to the SSH terminal", async () => {
    hooks.sshService.data = sshService;
    hooks.key.data = makeKey({
      service_type: "ssh",
      api_key_id: null,
      credential_type: "none",
      auth_method: "none",
      catalog_service_id: "ssh-svc-1",
      endpoint_url: "ssh://bastion.example.com",
      ssh_host: "bastion.example.com",
      ssh_port: 2222,
      ssh_ca_public_key: "ssh-ed25519 AAAACA...",
      ssh_allowed_principals: ["deploy", "ops"],
      ssh_certificate_ttl_minutes: 15,
    });

    const user = userEvent.setup();
    render(<KeyDetailPage />);

    // SSH usage instructions are the SSH equivalent of API Usage on Overview.
    expect(screen.getByTestId("ssh-instructions")).toBeInTheDocument();
    expect(screen.getByRole("tabpanel", { name: "Overview" })).toBeVisible();
    // The non-SSH-only API usage / OpenAPI sections are absent.
    expect(screen.queryByText("API Usage")).not.toBeInTheDocument();

    await user.click(screen.getByRole("tab", { name: "Advanced" }));
    // SSH connection setup details remain available behind Advanced.
    expect(screen.getByText("bastion.example.com:2222")).toBeInTheDocument();
    expect(screen.getByText("15 minutes")).toBeInTheDocument();
    expect(screen.getByText("deploy")).toBeInTheDocument();
    expect(screen.getByText("ops")).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: /Terminal/i }));
    expect(mockNavigate).toHaveBeenCalledWith({
      to: "/ssh/$serviceId/terminal",
      params: { serviceId: "ssh-svc-1" },
      search: { principal: "deploy", returnKeyId: "key-1" },
    });
  });
});

describe("KeyDetailPage — Lark permission setup", () => {
  it("renders the permissions deep link and pre-selected scopes after usage", () => {
    hooks.key.data = makeKey({
      permission_setup_url: "https://open.larksuite.com/app/abc/permission",
      permission_setup_scopes: ["im:message", "contact:user.id:readonly"],
    });

    render(<KeyDetailPage />);

    const link = screen.getByRole("link", { name: /Open Permissions Page/i });
    expect(link).toHaveAttribute(
      "href",
      "https://open.larksuite.com/app/abc/permission",
    );
    expect(screen.getByText("im:message")).toBeInTheDocument();
    expect(screen.getByText("contact:user.id:readonly")).toBeInTheDocument();
  });
});


describe("explicit platform connection cosmetics", () => {
  it("offers cosmetic editors while keeping routing and auth platform managed", async () => {
    hooks.key.data = makeKey({ credential_binding: "platform", auto_connected: false, api_key_id: null });
    render(<KeyDetailPage />);
    expect(screen.getByText("Recommended Skills")).toBeInTheDocument();
    expect(screen.getByText("User-Agent override")).toBeInTheDocument();
    expect(screen.queryByRole("tab", { name: "Advanced" })).not.toBeInTheDocument();
    const notSet = screen.getByText("Not set");
    await userEvent.click(notSet.parentElement!.querySelector("button")!);
    const input = screen.getByPlaceholderText("nyxid-service-skill-authoring, my-service-skill");
    await userEvent.type(input, "read-docs");
    const buttons = within(input.closest("div")!).getAllByRole("button");
    await userEvent.click(buttons[buttons.length - 1]!);
    expect(hooks.updateKey).toHaveBeenCalledWith({ keyId: "key-1", recommended_skills: ["read-docs"] }, expect.anything());
    expect(hooks.updateEndpoint).not.toHaveBeenCalled();
  });
});


it("lets retained UUID history own expected missing details state", () => {
  routerState.keyId = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
  hooks.key = { data: undefined, isLoading: false, error: new ApiError(404, { error: "not_found", error_code: 1404, message: "Key does not exist" }), refetch: vi.fn() };
  render(<KeyDetailPage />);
  expect(screen.getByRole("heading", { name: "Service history" })).toBeInTheDocument();
  expect(screen.queryByText("Key does not exist")).not.toBeInTheDocument();
  expect(screen.queryByRole("button", { name: "Retry" })).not.toBeInTheDocument();
});

it("shows the ownership card in Advanced only when the backend authorizes the catalog owner", async () => {
  const user = userEvent.setup();
  const view = render(<KeyDetailPage />);
  await user.click(screen.getByRole("tab", { name: "Advanced" }));
  expect(screen.queryByText("Ownership transfer")).not.toBeInTheDocument();
  hooks.canTransfer = true;
  view.rerender(<KeyDetailPage />);
  expect(within(screen.getByRole("tabpanel", { name: "Advanced" })).getByText("Ownership transfer")).toBeVisible();
  hooks.transferResource = null;
  view.rerender(<KeyDetailPage />);
  expect(screen.queryByText("Ownership transfer")).not.toBeInTheDocument();
});

it("opens ownership review in Advanced using the catalog resource and owner", async () => {
  hooks.canTransfer = true;
  const user = userEvent.setup();
  render(<KeyDetailPage />);
  expect(screen.queryByText("Ownership transfer")).not.toBeInTheDocument();
  await user.click(screen.getByRole("tab", { name: "Advanced" }));
  mockNavigate.mockClear();
  expect(screen.getByText("Transfer the catalog definition for OpenAI to another person or organization.")).toBeVisible();
  await user.click(screen.getByRole("button", { name: "Transfer ownership" }));
  const dialog = screen.getByRole("dialog", { name: "Transfer ownership" });
  expect(within(dialog).getByText("cat-1")).toBeVisible();
  expect(within(dialog).getByText("catalog-owner")).toBeVisible();
  expect(mockNavigate).not.toHaveBeenCalled();
});

it.each([true, false])("offers Advanced to an authorized catalog owner for a platform connection (auto-connected: %s)", async (autoConnected) => {
  hooks.key.data = makeKey({ credential_binding: "platform", auto_connected: autoConnected, api_key_id: null });
  const user = userEvent.setup();
  const view = render(<KeyDetailPage />);
  expect(screen.queryByRole("tab", { name: "Advanced" })).not.toBeInTheDocument();
  hooks.canTransfer = true;
  view.rerender(<KeyDetailPage />);
  expect(screen.queryByText("Ownership transfer")).not.toBeInTheDocument();
  await user.click(screen.getByRole("tab", { name: "Advanced" }));
  expect(screen.getByRole("button", { name: "Transfer ownership" })).toBeVisible();
  hooks.canTransfer = false;
  view.rerender(<KeyDetailPage />);
  expect(screen.getByRole("tabpanel", { name: "Overview" })).toBeVisible();
  expect(screen.queryByRole("tab", { name: "Advanced" })).not.toBeInTheDocument();
});


it("shows Monitoring only for flagged people and usable HTTP service overview", () => {
  useAuthStore.setState({ user: { ...useAuthStore.getState().user!, capabilities: { enabled_features: ["services:monitoring"] } } });
  hooks.key.data = makeKey();
  const view = render(<KeyDetailPage />, { wrapper: TooltipProvider });
  expect(screen.getByTestId("service-monitoring")).toHaveTextContent("key-1");
  act(() => { routerState.search = { tab: "advanced" }; });
  expect(screen.queryByTestId("service-monitoring")).not.toBeInTheDocument();
  act(() => { routerState.search = {}; });
  hooks.key.data = makeKey({ service_type: "ssh" });
  view.rerender(<KeyDetailPage />);
  expect(screen.queryByTestId("service-monitoring")).not.toBeInTheDocument();
  hooks.key.data = makeKey({ credential_source: { type: "org", org_id: "org", org_name: "Org", role: "viewer", allowed: false } });
  view.rerender(<KeyDetailPage />);
  expect(screen.queryByTestId("service-monitoring")).not.toBeInTheDocument();
});

it("hides Monitoring on the service overview when the flag is off", () => {
  hooks.key.data = makeKey();
  render(<KeyDetailPage />);
  expect(screen.queryByTestId("service-monitoring")).not.toBeInTheDocument();
});
