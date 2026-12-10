import { render, screen } from "@testing-library/react";
import { beforeEach, expect, it, vi } from "vitest";
import type { SshTerminalConnection, SshTerminalService } from "@/lib/ssh-terminal-availability";
import { SshTerminalPage } from "./ssh-terminal";

const fixtures = vi.hoisted(() => ({
  service: undefined as (SshTerminalService & { name: string; your_user_service_id?: string }) | undefined,
  connection: undefined as SshTerminalConnection | undefined,
  returnKeyId: undefined as string | undefined,
  useKey: vi.fn(),
}));

vi.mock("@tanstack/react-router", () => ({
  useNavigate: () => vi.fn(),
  useParams: () => ({ serviceId: "catalog" }),
  useSearch: () => ({ returnKeyId: fixtures.returnKeyId }),
}));
vi.mock("@/hooks/use-services", () => ({
  useService: () => ({ data: fixtures.service, isPending: false, error: null }),
}));
vi.mock("@/hooks/use-keys", () => ({
  useKey: (id: string) => {
    fixtures.useKey(id);
    return { data: fixtures.connection, isPending: false, error: null };
  },
}));
vi.mock("@/hooks/use-public-config", () => ({ usePublicConfig: () => ({}) }));
vi.mock("@/components/dashboard/ssh-web-terminal", () => ({
  SshWebTerminal: ({ serviceId, principal }: { serviceId: string; principal: string }) =>
    <div data-testid="terminal">{serviceId}/{principal}</div>,
}));

beforeEach(() => {
  fixtures.connection = undefined;
  fixtures.returnKeyId = undefined;
  fixtures.useKey.mockClear();
});

it.each([
  ["node_key", false, ["deploy"], null],
  ["proxy_only", true, ["deploy"], /proxy-only/i],
  ["cert", true, [], /no ssh principal/i],
  [undefined, true, ["deploy"], null],
] as const)("guards the direct route for %s with certificates %s and principals %j", (mode, certificates, principals, reason) => {
  fixtures.service = {
    id: "catalog", name: "Fixture", service_type: "ssh", is_active: true,
    ssh_config: {
      host: "fixture.test", port: 22, ssh_auth_mode: mode,
      certificate_auth_enabled: certificates, allowed_principals: principals,
      certificate_ttl_minutes: 15, ca_public_key: null,
    },
  };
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
  fixtures.service = {
    id: "catalog", name: "Fixture", service_type: "ssh", is_active: true,
    your_user_service_id: personal ? "personal-key" : undefined,
    ssh_config: {
      host: "fixture.test", port: 22, ssh_auth_mode: "cert",
      certificate_auth_enabled: true, allowed_principals: ["deploy"],
      certificate_ttl_minutes: 15, ca_public_key: null,
    },
  };
  fixtures.connection = { catalog_service_id: "catalog", is_active: true, ssh_auth_mode: "proxy_only" };

  render(<SshTerminalPage />);
  expect(fixtures.useKey).toHaveBeenCalledWith(personal ? "personal-key" : "return-key");
  expect(screen.getByText(/proxy-only/i)).toBeVisible();
  expect(screen.queryByTestId("terminal")).not.toBeInTheDocument();
});
