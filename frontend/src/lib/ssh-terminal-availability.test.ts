import { describe, expect, it } from "vitest";
import {
  getSshTerminalAvailability,
  type SshTerminalConnection,
  type SshTerminalService,
} from "./ssh-terminal-availability";
import type { SshServiceConfig } from "@/types/api";

const config: SshServiceConfig = {
  host: "fixture.test",
  port: 22,
  certificate_auth_enabled: false,
  certificate_ttl_minutes: 15,
  allowed_principals: ["deploy"],
  ca_public_key: null,
};

function serviceQuery(sshConfig: SshServiceConfig, overrides?: Partial<SshTerminalService>) {
  return {
    data: { id: "catalog", service_type: "ssh", is_active: true, ssh_config: sshConfig, ...overrides },
    isPending: false,
    error: null,
  };
}

describe("getSshTerminalAvailability", () => {
  it.each([
    ["node_key", false, ["deploy"], null],
    ["proxy_only", true, ["deploy"], /proxy-only/i],
    ["cert", false, ["deploy"], /certificate authentication/i],
    ["cert", true, [], /no ssh principal/i],
    ["node_key", false, [], /no ssh principal/i],
    [undefined, true, ["deploy"], null],
    [undefined, false, ["deploy"], /proxy-only/i],
  ] as const)("checks mode %s with certificates %s and principals %j", (mode, certificates, principals, reason) => {
    const result = getSshTerminalAvailability(serviceQuery({
      ...config,
      ssh_auth_mode: mode,
      certificate_auth_enabled: certificates,
      allowed_principals: principals,
    }));
    if (reason) {
      expect(result).toMatchObject({ status: "unavailable", reason: expect.stringMatching(reason) });
    } else {
      expect(result).toMatchObject({ status: "available", principal: "deploy" });
    }
  });

  it("checks the catalog configuration even with an active connection mode", () => {
    const connection: SshTerminalConnection = {
      catalog_service_id: "catalog",
      is_active: true,
      ssh_auth_mode: "cert",
    };
    const service = serviceQuery({ ...config, ssh_auth_mode: "node_key" });
    expect(getSshTerminalAvailability(service, {
      data: connection, isPending: false, error: null,
    })).toMatchObject({ status: "unavailable", reason: expect.stringMatching(/certificate authentication/i) });
    expect(getSshTerminalAvailability(service, {
      data: { ...connection, is_active: false }, isPending: false, error: null,
    })).toMatchObject({ status: "available", principal: "deploy" });
    expect(getSshTerminalAvailability(service, {
      data: { ...connection, catalog_service_id: "other" }, isPending: false, error: null,
    })).toMatchObject({ status: "available", principal: "deploy" });
  });

  it("refuses an inactive catalog service", () => {
    expect(getSshTerminalAvailability(serviceQuery({ ...config, ssh_auth_mode: "node_key" }, {
      is_active: false,
    }))).toMatchObject({ status: "unavailable", reason: expect.stringMatching(/inactive/i) });
  });
});
