vi.mock("@/components/shared/machine-grant-card", () => ({ MachineGrantCard: () => null }));
vi.mock("@/components/dashboard/api-key-detail/service-scope-card", () => ({
  ServiceScopeCard: () => null,
}));
import userEvent from "@testing-library/user-event";
import { cleanup, render, screen, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { ApiKeyDetailPage } from "./api-key-detail";
import { formatDateTime } from "@/lib/utils";
import { agentKey } from "@/test-utils/api-key";
import type { ApiKey } from "@/types/api";
import type { CredentialSource } from "@/schemas/orgs";

const mocks = vi.hoisted(() => ({
  source: undefined as CredentialSource | undefined,
  revoke: vi.fn(),
  remove: vi.fn(),
  key: {} as Partial<ApiKey>,
  conversation: undefined as string | undefined,
}));
vi.mock("@tanstack/react-router", () => ({
  useSearch: () => ({}),
  useNavigate: () => vi.fn(),
  useParams: () => ({ keyId: "key" }),
  Link: ({ children, search }: {
    children: import("react").ReactNode; search: { c: string };
  }) => <a href={`/assistant?c=${search.c}`}>{children}</a>,
}));
vi.mock("@/components/layout/dashboard-layout", () => ({
  useBreadcrumbLabel: vi.fn(),
}));
vi.mock("@/hooks/use-api-keys", () => ({
  useApiKey: () => ({
    data: agentKey({
      credential_source: mocks.source,
      assistant_conversation_id: mocks.conversation,
      ...mocks.key,
    }),
  }),
  useDeleteApiKey: () => ({ mutateAsync: mocks.remove }),
  useUpdateApiKey: () => ({ mutate: vi.fn() }),
}));
vi.mock("@/hooks/use-agent-key-login", () => ({
  useLoginCredentials: () => ({
    data: [
      {
        id: "cred",
        label: "Workstation",
        secret_prefix: "nyxid_ag_87654321",
        is_active: true,
        expires_at: null,
        last_used_at: null,
        revoked_reason: null,
        created_at: "2026-01-01T00:00:00Z",
      },
    ],
  }),
  useRevokeLoginCredential: () => ({
    mutateAsync: mocks.revoke,
    reset: vi.fn(),
  }),
}));
vi.mock("@/components/dashboard/api-key-detail/node-scope-card", () => ({
  NodeScopeCard: () => null,
}));
vi.mock("@/components/dashboard/api-key-detail/platform-card", () => ({
  PlatformCard: () => null,
}));
vi.mock("@/components/dashboard/api-key-detail/callback-url-card", () => ({
  CallbackUrlCard: () => null,
}));
vi.mock("@/components/dashboard/api-key-detail/rate-limit-card", () => ({
  RateLimitCard: () => null,
}));
vi.mock("@/components/dashboard/api-key-detail/bindings-card", () => ({
  BindingsCard: () => null,
}));
vi.mock("@/components/dashboard/api-key-detail/operation-scope-card", () => ({
  OperationScopeCard: () => null,
}));
vi.mock("@/components/dashboard/api-key-detail/usage-stats-card", () => ({
  UsageStatsCard: () => null,
}));
vi.mock("@/components/dashboard/api-key-detail/verify-key-card", () => ({
  VerifyKeyCard: () => null,
}));
vi.mock("@/components/dashboard/api-key-detail/rotate-key-dialog", () => ({
  RotateKeyDialog: () => null,
}));

afterEach(() => {
  cleanup();
  mocks.remove.mockReset();
  mocks.source = undefined;
  mocks.conversation = undefined;
  mocks.key = {};
});
describe("key detail write access", () => {
  it.each([
    undefined,
    { type: "personal" },
    {
      type: "org",
      org_id: "org",
      org_name: "Team",
      role: "admin",
      allowed: true,
    },
  ] satisfies (CredentialSource | undefined)[])(
    "allows the owner/admin to rotate and revoke keys and credentials (%j)",
    (source) => {
      mocks.source = source;
      render(<ApiKeyDetailPage />);
      expect(
        screen.getByRole("button", { name: "Rotate Key" }),
      ).toBeInTheDocument();
      expect(screen.getAllByRole("button", { name: "Revoke" })).toHaveLength(2);
    },
  );
  it("shows member credential metadata without key or credential mutation actions", () => {
    mocks.source = {
      type: "org",
      org_id: "org",
      org_name: "Team",
      role: "member",
      allowed: true,
    };
    render(<ApiKeyDetailPage />);
    expect(screen.getByText("Workstation")).toBeInTheDocument();
    expect(
      screen.queryByRole("button", { name: "Rotate Key" }),
    ).not.toBeInTheDocument();
    expect(
      screen.queryByRole("button", { name: "Revoke" }),
    ).not.toBeInTheDocument();
    expect(mocks.revoke).not.toHaveBeenCalled();
  });
});


it("links the assistant key detail to its owner conversation", () => {
  mocks.conversation = `nyxa-${"a".repeat(32)}`;
  render(<ApiKeyDetailPage />);
  expect(screen.getByText(/Used by assistant chat/)).toBeVisible();
  expect(screen.getByRole("link", { name: "Open chat" }))
    .toHaveAttribute("href", `/assistant?c=${mocks.conversation}`);
  mocks.conversation = undefined;
});

it("shows the app and the formatted renewal deadline in the key details", () => {
  const deadline = "2099-04-05T12:00:00Z";
  mocks.key = {
    created_by_app: { client_id: "client", name: "Example app" },
    expires_at: "2020-01-01T00:00:00Z",
    renewable_until: deadline,
  };
  render(<ApiKeyDetailPage />);
  expect(screen.getByText("Created by Example app")).toBeVisible();
  expect(screen.getByText(`Expired. Example app can renew this key until ${formatDateTime(deadline)} only while renewal is enabled for this app.`))
    .toBeVisible();
  expect(screen.queryByText("Expired")).not.toBeInTheDocument();
});

it("preserves the original expired status for a response without app fields", () => {
  mocks.key = { expires_at: "2020-01-01T00:00:00Z" };
  render(<ApiKeyDetailPage />);
  expect(screen.getByText("Expired")).toBeVisible();
  expect(screen.queryByText(/Created by|can renew/)).not.toBeInTheDocument();
});

it("warns before revoking an expired app key from the detail page", async () => {
  const user = userEvent.setup();
  mocks.key = {
    created_by_app: { client_id: "client", name: "Example app" },
    expires_at: "2020-01-01T00:00:00Z",
    renewable_until: "2099-04-05T12:00:00Z",
  };
  render(<ApiKeyDetailPage />);
  const header = within(screen.getByRole("banner"));
  expect(header.getByRole("button", { name: "Rotate Key" })).toBeDisabled();
  await user.click(header.getByRole("button", { name: "Revoke" }));
  const dialog = screen.getByRole("dialog", { name: "Revoke API Key" });
  expect(dialog).toHaveAccessibleDescription(/Example app will no longer be able to renew this key\./);
  expect(mocks.remove).not.toHaveBeenCalled();
  await user.click(within(dialog).getByRole("button", { name: "Revoke Key" }));
  expect(mocks.remove).toHaveBeenCalledExactlyOnceWith("key");
  expect(mocks.revoke).not.toHaveBeenCalled();
});

it("offers only proxy and read for an app key and requires a selection", async () => {
  const user = userEvent.setup();
  mocks.key = { created_by_app: { client_id: "app", name: "Tools" }, scopes: "proxy" };
  render(<ApiKeyDetailPage />);
  await user.click(screen.getByRole("button", { name: "Edit" }));
  expect(screen.getAllByRole("checkbox")).toHaveLength(2);
  await user.click(screen.getByRole("checkbox", { name: "proxy" }));
  expect(screen.getByRole("button", { name: "Save" })).toBeDisabled();
  await user.click(screen.getByRole("checkbox", { name: "read" }));
  expect(screen.getByRole("button", { name: "Save" })).toBeEnabled();
});
