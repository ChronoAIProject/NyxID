import type { ReactNode } from "react";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { DownstreamService } from "@/types/api";
import { TooltipProvider } from "@/components/ui/tooltip";
import { ServiceDetailPage } from "./service-detail";

const {
  hooks,
  mockCreateAnonymousEndpoint,
  mockUpdateRule,
  mockToastError,
  mockToastSuccess,
  mockNavigate,
} = vi.hoisted(() => ({
  hooks: {
    service: {
      data: undefined as DownstreamService | undefined,
      isLoading: false,
      isPending: false,
      error: null as unknown,
      refetch: vi.fn(),
    },
    anonymousEndpoints: {
      data: [
        {
          id: "rule-1",
          enabled: true,
          method: "GET" as const,
          path_pattern: "/public/**",
          daily_quota: 25,
        },
      ],
      isLoading: false,
    },
  },
  mockCreateAnonymousEndpoint: vi.fn(),
  mockUpdateRule: vi.fn(),
  mockToastError: vi.fn(),
  mockToastSuccess: vi.fn(),
  mockNavigate: vi.fn(),
}));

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
  useParams: () => ({ serviceId: "svc-1" }),
}));

vi.mock("@/hooks/use-ownership-transfers", () => ({
  useOutgoingTransfers: () => ({ data: [] }),
  useOwnershipTransferAuthorization: () => ({ data: { can_transfer: false } }),
}));

vi.mock("@/hooks/use-services", () => ({
  useService: () => hooks.service,
  useDeleteService: () => ({ mutateAsync: vi.fn(), isPending: false }),
  useTestSshConnection: () => ({ mutateAsync: vi.fn(), isPending: false }),
  useResyncServiceIdentity: () => ({ mutate: vi.fn(), isPending: false }),
}));

vi.mock("@/hooks/use-keys", () => ({
  useKey: () => ({ data: undefined, isPending: true, error: null }),
}));

vi.mock("@/hooks/use-anonymous-endpoints", () => ({
  useAnonymousEndpoints: () => hooks.anonymousEndpoints,
  useCreateAnonymousEndpoint: () => ({
    mutateAsync: mockCreateAnonymousEndpoint,
    isPending: false,
  }),
  useUpdateAnonymousEndpoint: () => ({
    mutateAsync: mockUpdateRule,
    isPending: false,
  }),
  useDeleteAnonymousEndpoint: () => ({
    mutateAsync: vi.fn(),
    isPending: false,
  }),
}));

vi.mock("@/hooks/use-nodes", () => ({
  usePushNodeCredential: () => ({ mutateAsync: vi.fn(), isPending: false }),
}));

vi.mock("@/hooks/use-providers", () => ({
  useMyProviderTokens: () => ({ data: [] }),
  useProvider: () => ({ data: undefined }),
}));

vi.mock("@/hooks/use-developer-apps", () => ({
  useDeveloperApps: () => ({ data: { clients: [] } }),
}));

vi.mock("@/components/layout/dashboard-layout", () => ({
  useBreadcrumbLabel: () => {},
}));

vi.mock("@/components/dashboard/routing-section", () => ({
  RoutingSection: () => <div data-testid="routing-section">Routing</div>,
}));

vi.mock("@/components/shared/default-headers-editor", () => ({
  DefaultHeadersEditor: () => <div data-testid="default-headers-editor" />,
}));

vi.mock("@/components/dashboard/endpoint-list", () => ({
  EndpointList: () => <div data-testid="endpoint-list" />,
}));

vi.mock("@/components/dashboard/mcp-connection-info", () => ({
  McpConnectionInfo: () => <div data-testid="mcp-connection" />,
}));

vi.mock("@/components/dashboard/oidc-credentials-section", () => ({
  OidcCredentialsSection: () => <div data-testid="oidc-credentials" />,
}));

vi.mock("@/components/dashboard/ssh-service-instructions", () => ({
  SshServiceInstructions: () => <div data-testid="ssh-instructions" />,
}));

vi.mock("@/components/dashboard/service-requirements-editor", () => ({
  ServiceRequirementsView: () => <div data-testid="requirements" />,
}));

vi.mock("sonner", () => ({
  toast: { success: mockToastSuccess, error: mockToastError },
}));

function makeService(
  overrides: Partial<DownstreamService> = {},
): DownstreamService {
  return {
    id: "svc-1",
    name: "Public API",
    slug: "public-api",
    description: "Public API",
    base_url: "https://api.example.test",
    service_type: "http",
    visibility: "public",
    auth_method: "none",
    auth_type: "none",
    auth_key_name: "",
    is_active: true,
    oauth_client_id: null,
    api_spec_url: null,
    service_category: "connection",
    requires_user_credential: true,
    created_by: "user-1",
    created_at: "2026-01-01T00:00:00Z",
    updated_at: "2026-01-01T00:00:00Z",
    identity_propagation_mode: "none",
    forward_access_token: false,
    inject_delegation_token: false,
    anonymous_endpoints: [],
    default_request_headers: null,
    ws_frame_injections: null,
    node_id: null,
    your_user_service_id: null,
    your_binding_count: 0,
    ...overrides,
    effective_platform_metric:
      overrides.effective_platform_metric ?? "requests",
  };
}

beforeEach(() => {
  vi.clearAllMocks();
  hooks.service = {
    data: makeService(),
    isLoading: false,
    isPending: false,
    error: null,
    refetch: vi.fn(),
  };
  hooks.anonymousEndpoints = {
    data: [
      {
        id: "rule-1",
        enabled: true,
        method: "GET",
        path_pattern: "/public/**",
        daily_quota: 25,
      },
    ],
    isLoading: false,
  };
  mockCreateAnonymousEndpoint.mockResolvedValue({
    id: "rule-2",
    enabled: false,
    method: "POST",
    path_pattern: "/submit",
    daily_quota: 10,
  });
});

it.each([
  ["node_key", false, ["deploy"], null],
  ["cert", true, ["deploy"], null],
  ["cert", false, ["deploy"], /certificate authentication is not enabled/i],
  ["proxy_only", true, ["deploy"], /proxy-only/i],
  ["node_key", false, [], /no ssh principal/i],
] as const)("checks Terminal with %s mode, certificates %s and principals %j", async (mode, certificates, principals, reason) => {
  const sshConfig = {
    host: "fixture.test",
    port: 22,
    ssh_auth_mode: mode,
    certificate_auth_enabled: certificates,
    certificate_ttl_minutes: 15,
    allowed_principals: principals,
    ca_public_key: null,
  };
  hooks.service.data = makeService({ service_type: "ssh", ssh_config: sshConfig });
  const user = userEvent.setup();
  render(<TooltipProvider><ServiceDetailPage /></TooltipProvider>);
  const terminal = screen.getByRole("button", { name: "Terminal" });
  await user.click(terminal);
  if (reason) {
    expect(terminal).toHaveAttribute("aria-disabled", "true");
    expect(await screen.findByRole("tooltip")).toHaveTextContent(reason);
    await user.keyboard("{Enter}");
    expect(mockNavigate).not.toHaveBeenCalled();
  } else {
    expect(mockNavigate).toHaveBeenCalledWith({
      to: "/ssh/$serviceId/terminal",
      params: { serviceId: "svc-1" },
      search: { principal: "deploy" },
    });
  }
});

describe("service detail anonymous endpoints", () => {
  it("renders configured anonymous endpoint rules", () => {
    render(<ServiceDetailPage />);

    expect(
      screen.getByRole("heading", { name: "Anonymous endpoints" }),
    ).toBeInTheDocument();
    expect(screen.getAllByDisplayValue("/public/**").length).toBeGreaterThan(1);
    expect(screen.getByText("Enabled")).toBeInTheDocument();
  });

  it("creates anonymous endpoint drafts from the inline form", async () => {
    const user = userEvent.setup();
    render(<ServiceDetailPage />);

    await user.clear(screen.getByLabelText("Path"));
    await user.type(screen.getByLabelText("Path"), "/submit");
    await user.clear(screen.getByLabelText("Daily quota"));
    await user.type(screen.getByLabelText("Daily quota"), "10");
    await user.click(screen.getByRole("button", { name: /add/i }));

    await waitFor(() =>
      expect(mockCreateAnonymousEndpoint).toHaveBeenCalledWith({
        enabled: false,
        method: "GET",
        path_pattern: "/submit",
        daily_quota: 10,
      }),
    );
    expect(mockToastSuccess).toHaveBeenCalledWith("Anonymous endpoint created");
  });
});

it("reviews public rule enable and quota changes, preserving a draft during refetch", async () => {
  const user = userEvent.setup();
  mockUpdateRule.mockImplementation(async ({ data }) => ({
    ...hooks.anonymousEndpoints.data[0],
    ...data,
  }));
  const view = render(<ServiceDetailPage />);
  const save = screen.getByRole("button", { name: "Save" });
  const row = save.closest("div.grid")!;
  const quota = row.querySelector('input[type="number"]')!;
  fireEvent.change(quota, { target: { value: "50" } });
  hooks.anonymousEndpoints.data = [{ ...hooks.anonymousEndpoints.data[0]! }];
  view.rerender(<ServiceDetailPage />);
  expect(quota).toHaveValue(50);
  await user.click(save);
  expect(mockUpdateRule).not.toHaveBeenCalled();
  await user.click(
    await screen.findByRole("button", { name: "Confirm changes" }),
  );
  await waitFor(() =>
    expect(mockUpdateRule).toHaveBeenCalledExactlyOnceWith({
      serviceId: "svc-1",
      ruleId: "rule-1",
      data: { daily_quota: 50 },
    }),
  );
});

it("stages a public switch and blocks confirmation if its path changes", async () => {
  const user = userEvent.setup();
  const view = render(<ServiceDetailPage />);
  const save = screen.getByRole("button", { name: "Save" });
  const row = save.closest("div.grid")!;
  fireEvent.click(row.querySelector('[role="switch"]')!);
  expect(mockUpdateRule).not.toHaveBeenCalled();
  await user.click(save);
  await screen.findByRole("button", { name: "Confirm changes" });
  hooks.anonymousEndpoints.data = [
    { ...hooks.anonymousEndpoints.data[0]!, path_pattern: "/**" },
  ];
  view.rerender(<ServiceDetailPage />);
  expect(
    screen.getByRole("button", { name: "Confirm changes" }),
  ).toBeDisabled();
});

describe("service detail identity resync", () => {
  it.each([
    [true, true],
    [false, false],
    [undefined, false],
  ])(
    "shows the resync action only when can_resync_identity is %s",
    (flag, visible) => {
      hooks.service.data = makeService({ can_resync_identity: flag });
      render(<ServiceDetailPage />);

      expect(
        screen.queryByRole("button", { name: "Resync connection identity" }) !==
          null,
      ).toBe(visible);
      expect(
        screen.queryByRole("heading", { name: "Connection identity" }) !== null,
      ).toBe(visible);
    },
  );
});

 it("shows service prices in the non-admin tool viewer", () => {
  hooks.service.data = makeService({ offering_kind: "tool", billing: { platform_billable: true } });
  render(<ServiceDetailPage />);
  expect(screen.getByRole("heading", { name: "Service Pricing" })).toBeInTheDocument();
  expect(screen.getByText(/Current rate unavailable/)).toBeInTheDocument();
});
