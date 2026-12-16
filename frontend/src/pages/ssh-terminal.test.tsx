import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, it, vi } from "vitest";
import { ApiError } from "@/lib/api-error";
import type { SshServiceConfig } from "@/types/api";
import type { SshTerminalConnection, SshTerminalService } from "@/lib/ssh-terminal-availability";
import { SshTerminalPage } from "./ssh-terminal";

const fixtures = vi.hoisted(() => ({
  service: undefined as (SshTerminalService & { name: string; your_user_service_id?: string }) | undefined,
  connection: undefined as SshTerminalConnection | undefined,
  connectionError: null as Error | null,
  returnKeyId: undefined as string | undefined,
  useKey: vi.fn(),
  navigate: vi.fn(),
}));

vi.mock("@tanstack/react-router", () => ({
  useNavigate: () => fixtures.navigate,
  useParams: () => ({ serviceId: "catalog" }),
  useSearch: () => ({ returnKeyId: fixtures.returnKeyId }),
}));
vi.mock("@/hooks/use-services", () => ({
  useService: () => ({ data: fixtures.service, isPending: false, error: null }),
}));
vi.mock("@/hooks/use-keys", () => ({
  useKey: (id: string) => {
    fixtures.useKey(id);
    return { data: fixtures.connection, isPending: false, error: fixtures.connectionError };
  },
}));
vi.mock("@/hooks/use-public-config", () => ({ usePublicConfig: () => ({}) }));
vi.mock("@/components/dashboard/ssh-web-terminal", () => ({
  SshWebTerminal: ({ serviceId, principal }: { serviceId: string; principal: string }) =>
    <div data-testid="terminal">{serviceId}/{principal}</div>,
}));

beforeEach(() => {
  fixtures.connection = undefined;
  fixtures.connectionError = null;
  fixtures.returnKeyId = undefined;
  fixtures.useKey.mockClear();
  fixtures.navigate.mockClear();
});

function setCatalog(
  config: Partial<SshServiceConfig> = {},
  personalKeyId?: string,
) {
  fixtures.service = {
    id: "catalog", name: "Fixture", service_type: "ssh", is_active: true,
    your_user_service_id: personalKeyId,
    ssh_config: {
      host: "fixture.test", port: 22, ssh_auth_mode: "cert",
      certificate_auth_enabled: true, allowed_principals: ["deploy"],
      certificate_ttl_minutes: 15, ca_public_key: null, ...config,
    },
  };
}

function lookupError(status: number) {
  return new ApiError(status, { error: "fixture_error", error_code: 1, message: "Fixture lookup error" });
}

it.each([
  ["node_key", false, ["deploy"], null],
  ["proxy_only", true, ["deploy"], /proxy-only/i],
  ["cert", true, [], /no ssh principal/i],
  [undefined, true, ["deploy"], null],
] as const)("guards the direct route for %s with certificates %s and principals %j", (mode, certificates, principals, reason) => {
  setCatalog({ ssh_auth_mode: mode, certificate_auth_enabled: certificates, allowed_principals: principals });
  render(<SshTerminalPage />);
  if (reason) {
    expect(screen.getByText(reason)).toBeVisible();
    expect(screen.queryByTestId("terminal")).not.toBeInTheDocument();
  } else {
    expect(screen.getByTestId("terminal")).toHaveTextContent("catalog/deploy");
  }
});

it.each([true, false])("checks the known connection mode with a personal binding present: %s", (personal) => {
  fixtures.returnKeyId = "return-key";
  setCatalog({}, personal ? "personal-key" : undefined);
  fixtures.connection = { catalog_service_id: "catalog", is_active: true, ssh_auth_mode: "proxy_only" };

  render(<SshTerminalPage />);
  expect(fixtures.useKey).toHaveBeenCalledWith(personal ? "personal-key" : "return-key");
  expect(screen.getByText(/proxy-only/i)).toBeVisible();
  expect(screen.queryByTestId("terminal")).not.toBeInTheDocument();
});

it("keeps a valid return destination and active connection mode", async () => {
  setCatalog({ certificate_auth_enabled: false });
  fixtures.returnKeyId = "active-key";
  fixtures.connection = { catalog_service_id: "catalog", is_active: true, ssh_auth_mode: "node_key" };

  render(<SshTerminalPage />);
  expect(screen.getByTestId("terminal")).toHaveTextContent("catalog/deploy");
  await userEvent.click(screen.getByRole("button", { name: "Close" }));
  expect(fixtures.navigate).toHaveBeenCalledWith({ to: "/keys/$keyId", params: { keyId: "active-key" } });
});

it.each([404, 403])("opens an eligible catalog and returns to AI Services after an optional lookup returns %s", async (status) => {
  setCatalog();
  fixtures.returnKeyId = "obsolete-key";
  fixtures.connectionError = lookupError(status);

  render(<SshTerminalPage />);
  expect(screen.getByTestId("terminal")).toHaveTextContent("catalog/deploy");
  await userEvent.click(screen.getByRole("button", { name: "Close" }));
  expect(fixtures.navigate).toHaveBeenCalledWith({ to: "/keys" });
});

it.each([404, 403, 503])("refuses to launch when the catalog-selected connection lookup returns %s", (status) => {
  setCatalog({}, "personal-key");
  fixtures.returnKeyId = "obsolete-key";
  fixtures.connectionError = lookupError(status);

  render(<SshTerminalPage />);
  expect(fixtures.useKey).toHaveBeenCalledWith("personal-key");
  expect(screen.getByText(/could not load ssh service configuration/i)).toBeVisible();
  expect(screen.queryByTestId("terminal")).not.toBeInTheDocument();
});

it.each([401, 503])("preserves session and server errors from the optional lookup (%s)", (status) => {
  setCatalog();
  fixtures.returnKeyId = "return-key";
  fixtures.connectionError = lookupError(status);

  render(<SshTerminalPage />);
  expect(screen.getByText(/could not load ssh service configuration/i)).toBeVisible();
  expect(screen.queryByTestId("terminal")).not.toBeInTheDocument();
});

it("keeps the catalog eligibility guard after a stale optional lookup", () => {
  setCatalog({ allowed_principals: [] });
  fixtures.returnKeyId = "obsolete-key";
  fixtures.connectionError = lookupError(404);

  render(<SshTerminalPage />);
  expect(screen.getByText(/no ssh principal/i)).toBeVisible();
  expect(screen.queryByTestId("terminal")).not.toBeInTheDocument();
});
