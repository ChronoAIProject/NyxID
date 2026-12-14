import { describe, it, expect } from "vitest";
import {
  createServiceSchema,
  serviceResponseAllowanceMetricsSchema,
  updateServiceSchema,
  redirectUriSchema,
  sshServiceConfigSchema,
  AUTH_TYPES,
  SERVICE_CATEGORIES,
  SERVICE_TYPES,
  IDENTITY_PROPAGATION_MODES,
} from "./services";

describe("constants", () => {
  it("AUTH_TYPES contains expected values", () => {
    expect(AUTH_TYPES).toEqual([
      "none",
      "api_key",
      "oauth2",
      "basic",
      "bearer",
      "bot_bearer",
      "ifttt_webhook",
      "ifttt_mcp",
      "body",
      "path",
      "oidc",
    ]);
  });

  it("SERVICE_CATEGORIES contains expected values", () => {
    expect(SERVICE_CATEGORIES).toEqual(["provider", "connection", "internal"]);
  });

  it("SERVICE_TYPES contains expected values", () => {
    expect(SERVICE_TYPES).toEqual(["http", "ssh"]);
  });

  it("IDENTITY_PROPAGATION_MODES contains expected values", () => {
    expect(IDENTITY_PROPAGATION_MODES).toEqual([
      "none",
      "headers",
      "jwt",
      "both",
    ]);
  });
});

describe("createServiceSchema", () => {
  it("accepts vendor bearer schemes and rejects invalid tokens or other auth methods", () => {
    const base = {
      name: "Mail",
      service_type: "http",
      base_url: "https://mail.example.test",
      auth_type: "bearer",
    };
    for (const auth_scheme of [
      undefined,
      "",
      "Bearer",
      "Zoho-oauthtoken",
      "a".repeat(64),
    ]) {
      expect(
        createServiceSchema.safeParse({ ...base, auth_scheme }).success,
      ).toBe(true);
    }
    for (const auth_scheme of [
      "two words",
      "Bearer\r\n",
      "é",
      "a".repeat(65),
    ]) {
      expect(
        createServiceSchema.safeParse({ ...base, auth_scheme }).success,
      ).toBe(false);
    }
    expect(
      createServiceSchema.safeParse({
        ...base,
        auth_type: "api_key",
        auth_scheme: "Zoho-oauthtoken",
      }).success,
    ).toBe(false);
  });

  it("accepts a write-only credential for an internal HTTP service", () => {
    const result = createServiceSchema.safeParse({
      name: "Platform X",
      service_type: "http",
      visibility: "public",
      base_url: "https://api.x.com",
      auth_type: "bearer",
      credential: "vendor-secret",
      service_category: "internal",
    });

    expect(result.success).toBe(true);
    if (result.success) {
      expect(result.data.credential).toBe("vendor-secret");
    }
  });

  it("rejects a master credential on a user-credential service", () => {
    const result = createServiceSchema.safeParse({
      name: "Platform X",
      service_type: "http",
      visibility: "public",
      base_url: "https://api.x.com",
      auth_type: "bearer",
      credential: "vendor-secret",
      service_category: "connection",
    });

    expect(result.success).toBe(false);
    if (!result.success) {
      expect(result.error.issues).toContainEqual(
        expect.objectContaining({
          path: ["service_category"],
          message: "A master credential requires the Internal category",
        }),
      );
    }
  });

  const validData = {
    name: "My Service",
    service_type: "http" as const,
    base_url: "https://api.example.com",
    auth_type: "api_key" as const,
  };

  it("accepts valid service data", () => {
    const result = createServiceSchema.safeParse(validData);
    expect(result.success).toBe(true);
  });

  it("accepts data with optional fields", () => {
    const result = createServiceSchema.safeParse({
      ...validData,
      description: "A test service",
      service_category: "connection" as const,
    });
    expect(result.success).toBe(true);
  });

  it("rejects empty name", () => {
    const result = createServiceSchema.safeParse({
      ...validData,
      name: "",
    });
    expect(result.success).toBe(false);
  });

  it("rejects name over 200 characters", () => {
    const result = createServiceSchema.safeParse({
      ...validData,
      name: "a".repeat(201),
    });
    expect(result.success).toBe(false);
  });

  it("rejects invalid base URL", () => {
    const result = createServiceSchema.safeParse({
      ...validData,
      base_url: "not-a-url",
    });
    expect(result.success).toBe(false);
  });

  it("rejects empty base URL", () => {
    const result = createServiceSchema.safeParse({
      ...validData,
      base_url: "",
    });
    expect(result.success).toBe(false);
  });

  it("rejects invalid auth_type", () => {
    const result = createServiceSchema.safeParse({
      ...validData,
      auth_type: "invalid",
    });
    expect(result.success).toBe(false);
  });

  it("accepts all valid auth types", () => {
    for (const authType of AUTH_TYPES) {
      const result = createServiceSchema.safeParse({
        ...validData,
        auth_type: authType,
        // `body` auth requires auth_key_name to identify the JSON field.
        auth_key_name: authType === "body" ? "app_secret" : undefined,
      });
      expect(result.success).toBe(true);
    }
  });

  it("rejects body auth without auth_key_name", () => {
    const result = createServiceSchema.safeParse({
      ...validData,
      auth_type: "body",
    });
    expect(result.success).toBe(false);
  });

  it("accepts body auth with auth_key_name", () => {
    const result = createServiceSchema.safeParse({
      ...validData,
      auth_type: "body",
      auth_key_name: "app_secret",
    });
    expect(result.success).toBe(true);
  });

  it("rejects description over 500 characters", () => {
    const result = createServiceSchema.safeParse({
      ...validData,
      description: "a".repeat(501),
    });
    expect(result.success).toBe(false);
  });

  it("accepts valid ssh service data", () => {
    const result = createServiceSchema.safeParse({
      name: "SSH Bastion",
      service_type: "ssh" as const,
      host: "ssh.internal.example",
      port: "22",
      certificate_auth_enabled: true,
      certificate_ttl_minutes: "30",
      allowed_principals: "ubuntu, deploy",
    });

    expect(result.success).toBe(true);
  });
});

describe("updateServiceSchema", () => {
  const validData = {
    service_type: "http" as const,
    name: "Updated Service",
    base_url: "https://api.example.com",
  };

  it("accepts valid update data", () => {
    const result = updateServiceSchema.safeParse(validData);
    expect(result.success).toBe(true);
  });

  it("accepts exact per-unit prices up to the supported bound", () => {
    expect(
      updateServiceSchema.safeParse({
        ...validData,
        platform_price: "1000000.000000",
      }).success,
    ).toBe(true);
    expect(
      updateServiceSchema.safeParse({ ...validData, platform_price: "" })
        .success,
    ).toBe(true);
  });

  it("rejects negative, over-precise, and excessive per-unit prices", () => {
    for (const platform_price of [
      "-1",
      "0.0000000000001",
      "1000000.000000000001",
    ]) {
      expect(
        updateServiceSchema.safeParse({ ...validData, platform_price }).success,
      ).toBe(false);
    }
  });

  it("accepts every delegation token scope the backend allows", () => {
    // Backend source of truth: SERVICE_DELEGATION_SCOPES in backend/src/mw/auth.rs.
    for (const delegation_token_scope of [
      "billing:credits:read",
      "llm:proxy",
      "proxy:*",
      "llm:status",
      "account:read",
      "sandbox:execute",
      "proxy:* sandbox:execute",
    ]) {
      expect(
        updateServiceSchema.safeParse({ ...validData, delegation_token_scope })
          .success,
      ).toBe(true);
    }
  });

  it("rejects a delegation token scope the backend does not allow", () => {
    expect(
      updateServiceSchema.safeParse({
        ...validData,
        delegation_token_scope: "proxy:* sandbox:admin",
      }).success,
    ).toBe(false);
  });

  it("accepts update with identity propagation fields", () => {
    const result = updateServiceSchema.safeParse({
      ...validData,
      identity_propagation_mode: "headers" as const,
      identity_include_user_id: true,
      identity_include_email: false,
      identity_include_name: true,
      identity_jwt_audience: "https://audience.example.com",
    });
    expect(result.success).toBe(true);
  });

  it("accepts empty string for optional URL fields", () => {
    const result = updateServiceSchema.safeParse({
      ...validData,
      openapi_spec_url: "",
      asyncapi_spec_url: "",
      description: "",
    });
    expect(result.success).toBe(true);
  });

  it("rejects invalid openapi_spec_url", () => {
    const result = updateServiceSchema.safeParse({
      ...validData,
      openapi_spec_url: "not-a-url",
    });
    expect(result.success).toBe(false);
  });

  it("accepts ssh service updates", () => {
    const result = updateServiceSchema.safeParse({
      service_type: "ssh" as const,
      name: "SSH Bastion",
      description: "",
      host: "ssh.internal.example",
      port: "22",
      certificate_auth_enabled: false,
      certificate_ttl_minutes: "30",
      allowed_principals: "",
    });

    expect(result.success).toBe(true);
  });
});

describe("sshServiceConfigSchema", () => {
  const validData = {
    host: "ssh.internal.example",
    port: "22",
    certificate_auth_enabled: false,
    certificate_ttl_minutes: "30",
    allowed_principals: "",
  };

  it("accepts a transport-only SSH tunnel config", () => {
    const result = sshServiceConfigSchema.safeParse(validData);
    expect(result.success).toBe(true);
  });

  it("requires principals when certificate auth is enabled", () => {
    const result = sshServiceConfigSchema.safeParse({
      ...validData,
      certificate_auth_enabled: true,
    });
    expect(result.success).toBe(false);
  });

  it("accepts comma separated principals when certificate auth is enabled", () => {
    const result = sshServiceConfigSchema.safeParse({
      ...validData,
      certificate_auth_enabled: true,
      allowed_principals: "ubuntu, deploy",
    });
    expect(result.success).toBe(true);
  });
});

describe("redirectUriSchema", () => {
  it("accepts https URL", () => {
    const result = redirectUriSchema.safeParse("https://example.com/callback");
    expect(result.success).toBe(true);
  });

  it("accepts http URL", () => {
    const result = redirectUriSchema.safeParse(
      "http://localhost:3000/callback",
    );
    expect(result.success).toBe(true);
  });

  it("rejects empty string", () => {
    const result = redirectUriSchema.safeParse("");
    expect(result.success).toBe(false);
  });

  it("rejects non-URL string", () => {
    const result = redirectUriSchema.safeParse("not a url");
    expect(result.success).toBe(false);
  });

  it("rejects javascript: scheme", () => {
    const result = redirectUriSchema.safeParse("javascript:alert(1)");
    expect(result.success).toBe(false);
  });

  it("rejects ftp: scheme", () => {
    const result = redirectUriSchema.safeParse("ftp://files.example.com");
    expect(result.success).toBe(false);
  });
});

it("endpoint rules validate UTF-8 byte limits and reject ambiguous paths", async () => {
  const { proxyOperationPolicySchema } = await import("./services");
  const valid = (path_template: string) =>
    proxyOperationPolicySchema.safeParse({
      rules: [{ method: "GET", path_template }],
    }).success;
  expect(valid("/models/{id}")).toBe(true);
  expect(valid("/" + "é".repeat(1023))).toBe(true);
  expect(valid("/" + "é".repeat(1024))).toBe(false);
  for (const path of [
    "/foo\u0001",
    "/foo\u007f",
    "/a//b",
    "/a/..",
    "/a?b",
    "/a%2fb",
    "/a*",
    "/a/",
  ])
    expect(valid(path)).toBe(false);
});

it("accepts backend allowance units and older responses omitting the list", () => {
  expect(serviceResponseAllowanceMetricsSchema.parse({})).toEqual({});
  expect(
    serviceResponseAllowanceMetricsSchema.parse({
      allowance_metrics: [
        "input_tokens",
        "cache_read_tokens",
        "images",
        "requests",
      ],
    }).allowance_metrics,
  ).toEqual(["input_tokens", "cache_read_tokens", "images", "requests"]);
  expect(
    serviceResponseAllowanceMetricsSchema.safeParse({
      allowance_metrics: ["invalid"],
    }).success,
  ).toBe(false);
});
