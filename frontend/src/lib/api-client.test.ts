import { describe, it, expect, vi, beforeEach, afterEach } from "vitest";
import { apiClient, ApiError, api } from "./api-client";
import { advanceAuthRevision } from "./auth-revision";

const mockFetch = vi.fn();
const { mockSetUser, mockOpenExternal } = vi.hoisted(() => ({
  mockSetUser: vi.fn(),
  mockOpenExternal: vi.fn(),
}));
vi.mock("./navigation", () => ({ openExternal: mockOpenExternal }));

vi.mock("@/stores/auth-store", () => ({
  useAuthStore: {
    getState: () => ({
      setUser: mockSetUser,
    }),
  },
}));

vi.stubGlobal("fetch", mockFetch);

let testClock = 0;

function jsonResponse(body: unknown, status = 200): Response {
  return {
    ok: status >= 200 && status < 300,
    status,
    json: () => Promise.resolve(body),
    headers: new Headers(),
  } as Response;
}

beforeEach(() => {
  vi.useFakeTimers();
  testClock += 1_000;
  vi.setSystemTime(testClock);
  mockFetch.mockReset();
  mockSetUser.mockReset();
  mockOpenExternal.mockReset();
});

afterEach(() => {
  vi.useRealTimers();
});

describe("apiClient", () => {
  it("forwards an audit GET cancellation signal to fetch", async () => {
    mockFetch.mockResolvedValueOnce(jsonResponse({ entries: [] }));
    const controller = new AbortController();
    await apiClient("/admin/audit-log", { signal: controller.signal });
    expect(mockFetch).toHaveBeenCalledWith(
      "/api/v1/admin/audit-log",
      expect.objectContaining({ signal: controller.signal }),
    );
  });
  it("supports GET cancellation together with caller-owned session refusal handling", async () => {
    mockFetch.mockResolvedValueOnce(jsonResponse({ error: "unauthorized", error_code: 2000, message: "Unauthorized" }, 401));
    const controller = new AbortController();
    const authorityGuard = vi.fn();
    await expect(api.get("/billing/wallet/readiness", {
      signal: controller.signal,
      preserveSessionOn401: true,
      authorityGuard,
    })).rejects.toThrow(ApiError);
    expect(mockFetch).toHaveBeenCalledExactlyOnceWith(
      "/api/v1/billing/wallet/readiness",
      expect.objectContaining({ method: "GET", signal: controller.signal }),
    );
    expect(authorityGuard).toHaveBeenCalled();
    expect(mockSetUser).not.toHaveBeenCalled();
  });
  it("makes a GET request by default", async () => {
    mockFetch.mockResolvedValueOnce(jsonResponse({ id: "1" }));

    const result = await apiClient<{ id: string }>("/users/me");
    expect(result).toEqual({ id: "1" });
    expect(mockFetch).toHaveBeenCalledWith(
      "/api/v1/users/me",
      expect.objectContaining({ method: "GET", credentials: "include" }),
    );
  });

  it("sends JSON body for POST requests", async () => {
    mockFetch.mockResolvedValueOnce(jsonResponse({ success: true }));

    await apiClient("/auth/login", {
      method: "POST",
      body: { email: "test@test.com" },
    });

    const [, config] = mockFetch.mock.calls[0] as [string, RequestInit];
    expect(config.method).toBe("POST");
    expect(config.body).toBe('{"email":"test@test.com"}');
  });

  it("returns undefined for 204 status", async () => {
    mockFetch.mockResolvedValueOnce({
      ok: true,
      status: 204,
      json: () => Promise.reject(new Error("No body")),
      headers: new Headers(),
    } as Response);

    const result = await apiClient<void>("/auth/logout");
    expect(result).toBeUndefined();
  });

  it("throws ApiError on non-ok non-401 response", async () => {
    mockFetch.mockResolvedValueOnce({
      ok: false,
      status: 400,
      json: () =>
        Promise.resolve({
          error: "bad_request",
          error_code: 1000,
          message: "Invalid input",
        }),
      headers: new Headers(),
    } as Response);

    await expect(apiClient("/protected")).rejects.toThrow(ApiError);
  });

  it("ApiError contains status and error details", async () => {
    mockFetch.mockResolvedValueOnce({
      ok: false,
      status: 403,
      json: () =>
        Promise.resolve({
          error: "forbidden",
          error_code: 1002,
          message: "Access denied",
        }),
      headers: new Headers(),
    } as Response);

    try {
      await apiClient("/admin");
      expect.fail("should have thrown");
    } catch (err) {
      expect(err).toBeInstanceOf(ApiError);
      const apiErr = err as ApiError;
      expect(apiErr.status).toBe(403);
      expect(apiErr.errorCode).toBe(1002);
      expect(apiErr.message).toBe("Access denied");
    }
  });

  it("handles non-JSON error response", async () => {
    mockFetch.mockResolvedValueOnce({
      ok: false,
      status: 500,
      json: () => Promise.reject(new Error("Invalid JSON")),
      headers: new Headers(),
    } as Response);

    try {
      await apiClient("/broken");
      expect.fail("should have thrown");
    } catch (err) {
      expect(err).toBeInstanceOf(ApiError);
      const apiErr = err as ApiError;
      expect(apiErr.status).toBe(500);
      expect(apiErr.errorCode).toBe(-1);
    }
  });

  it("does not send body when undefined", async () => {
    mockFetch.mockResolvedValueOnce(jsonResponse({ ok: true }));

    await apiClient("/endpoint");

    const [, config] = mockFetch.mock.calls[0] as [string, RequestInit];
    expect(config.body).toBeUndefined();
  });

  it("exposes the raw response through the opt-in callback", async () => {
    const response = jsonResponse({ ok: true });
    const onResponse = vi.fn();
    mockFetch.mockResolvedValueOnce(response);

    await apiClient("/endpoint", { onResponse });

    expect(onResponse).toHaveBeenCalledOnce();
    expect(onResponse).toHaveBeenCalledWith(response);
  });

  it("does not let a response observer reject the application request", async () => {
    mockFetch.mockResolvedValueOnce(jsonResponse({ ok: true }));

    await expect(
      apiClient("/endpoint", {
        onResponse: () => {
          throw new Error("diagnostic observer failed");
        },
      }),
    ).resolves.toEqual({ ok: true });
  });
});

describe("401 auth state handling", () => {
  it("surfaces an analytics 401 without confirming or changing identity", async () => {
    mockFetch.mockResolvedValueOnce(jsonResponse({ error: "unauthorized", message: "Unauthorized" }, 401));
    await expect(apiClient("/users/me/preferences/analytics", { analyticsOnly: true }))
      .rejects.toMatchObject({ status: 401 });
    expect(mockFetch).toHaveBeenCalledExactlyOnceWith(
      "/api/v1/users/me/preferences/analytics",
      expect.objectContaining({ redirect: "error", credentials: "include" }),
    );
    expect(mockSetUser).not.toHaveBeenCalled();
  });

  it("suppresses consent navigation only for an analytics request", async () => {
    const consent_url = "https://example.test/consent";
    const error = { error: "consent_required", consent_url, message: "Consent required" };
    mockFetch.mockResolvedValueOnce(jsonResponse(error, 403)).mockResolvedValueOnce(jsonResponse(error, 403));
    await expect(apiClient("/users/me/analytics/events", { method: "POST", analyticsOnly: true }))
      .rejects.toMatchObject({ status: 403 });
    await vi.dynamicImportSettled();
    expect(mockOpenExternal).not.toHaveBeenCalled();
    await expect(apiClient("/protected")).rejects.toMatchObject({ status: 403 });
    await vi.dynamicImportSettled();
    expect(mockOpenExternal).toHaveBeenCalledExactlyOnceWith(consent_url);
    expect(mockFetch.mock.lastCall?.[1].redirect).toBeUndefined();
  });
  it("does not let a delayed profile 401 clear a newly confirmed session", async () => {
    let release!: (response: Response) => void;
    mockFetch.mockReturnValueOnce(new Promise<Response>(resolve => { release = resolve; }));
    const pending = apiClient("/users/me");
    const assertion = expect(pending).rejects.toThrow(ApiError);
    await vi.waitFor(() => expect(mockFetch).toHaveBeenCalledOnce());
    advanceAuthRevision();
    release(jsonResponse({ error: "unauthorized", error_code: 1001, message: "Old session" }, 401));
    await assertion;
    expect(mockSetUser).not.toHaveBeenCalled();
  });

  function errorResponse(
    status: number,
    errorCode: number,
    message: string,
  ): Response {
    return {
      ok: false,
      status,
      json: () =>
        Promise.resolve({
          error: "error",
          error_code: errorCode,
          message,
        }),
      headers: new Headers(),
    } as Response;
  }

  it("clears auth state on 401 for protected endpoints", async () => {
    mockFetch.mockResolvedValueOnce(
      errorResponse(401, 1001, "Not authenticated"),
    );
    await expect(apiClient("/users/me")).rejects.toThrow(ApiError);
    expect(mockFetch).toHaveBeenCalledTimes(1);
    expect(mockSetUser).toHaveBeenCalledWith(null);
  });

  it("does not clear auth state on 401 when preserveSessionOn401 is set", async () => {
    // Page-scoped integrations (the /assistant transport calling aevatar
    // through the proxy) opt out per request: a 401 there is the downstream
    // rejecting the request, not the NyxID session dying, and must surface
    // as a normal error instead of signing the user out.
    mockFetch.mockResolvedValueOnce(
      errorResponse(401, -1, "Downstream rejected the request"),
    );
    await expect(
      apiClient("/proxy/s/aevatar/api/scopes/abc/nyxid-chat/conversations", {
        preserveSessionOn401: true,
      }),
    ).rejects.toThrow(ApiError);
    expect(mockSetUser).not.toHaveBeenCalled();
  });

  it("still clears auth state on 401 for requests without the opt-out", async () => {
    // The opt-out is per request, not per path: the same proxy endpoint
    // without the flag keeps the strict global behavior.
    mockFetch.mockResolvedValueOnce(errorResponse(401, 1001, "Unauthorized"));
    mockFetch.mockResolvedValueOnce(errorResponse(401, 1001, "Session expired"));
    await expect(
      apiClient("/proxy/s/aevatar/api/scopes/abc/nyxid-chat/conversations"),
    ).rejects.toThrow(ApiError);
    expect(mockSetUser).toHaveBeenCalledWith(null);
  });

  it("keeps auth state when a non-identity 401 is followed by a live session", async () => {
    mockFetch.mockResolvedValueOnce(errorResponse(401, 1001, "Provider rejected"));
    mockFetch.mockResolvedValueOnce(jsonResponse({ id: "user-1" }));

    await expect(apiClient("/proxy/provider")).rejects.toThrow(ApiError);

    expect(mockFetch).toHaveBeenCalledTimes(2);
    expect(mockFetch.mock.calls[1]?.[0]).toBe("/api/v1/users/me");
    expect(mockSetUser).not.toHaveBeenCalled();
  });

  it("keeps auth state when identity confirmation returns a transient 503", async () => {
    mockFetch.mockResolvedValueOnce(errorResponse(401, 1001, "Provider rejected"));
    mockFetch.mockResolvedValueOnce(errorResponse(503, 12900, "Temporarily unavailable"));

    await expect(apiClient("/proxy/provider")).rejects.toThrow(ApiError);

    expect(mockSetUser).not.toHaveBeenCalled();
  });

  it("keeps auth state when identity confirmation fails at the network", async () => {
    mockFetch.mockResolvedValueOnce(errorResponse(401, 1001, "Provider rejected"));
    mockFetch.mockRejectedValueOnce(new TypeError("offline"));

    await expect(apiClient("/proxy/provider")).rejects.toThrow(ApiError);

    expect(mockSetUser).not.toHaveBeenCalled();
  });

  it("uses one identity confirmation for concurrent 401s", async () => {
    mockFetch
      .mockResolvedValueOnce(errorResponse(401, 1001, "Provider rejected"))
      .mockResolvedValueOnce(errorResponse(401, 1001, "Provider rejected"))
      .mockResolvedValueOnce(jsonResponse({ id: "user-1" }));

    const results = await Promise.allSettled([
      apiClient("/proxy/provider-a"),
      apiClient("/proxy/provider-b"),
    ]);

    expect(results.every((result) => result.status === "rejected")).toBe(true);
    expect(mockFetch).toHaveBeenCalledTimes(3);
    expect(mockFetch.mock.calls.filter(([url]) => url === "/api/v1/users/me")).toHaveLength(1);
    expect(mockSetUser).not.toHaveBeenCalled();
  });

  it("rechecks the authority fence before clearing after confirmation", async () => {
    const authorityGuard = vi.fn();
    mockFetch.mockResolvedValueOnce(errorResponse(401, 1001, "Provider rejected"));
    mockFetch.mockResolvedValueOnce(errorResponse(401, 1001, "Session expired"));

    await expect(apiClient("/proxy/provider", { authorityGuard })).rejects.toThrow(ApiError);

    expect(authorityGuard).toHaveBeenCalledTimes(5);
    expect(mockSetUser).toHaveBeenCalledWith(null);
  });

  it("does not clear a replacement authority while identity confirmation is pending", async () => {
    let release!: (response: Response) => void;
    let changed = false;
    const authorityGuard = () => {
      if (changed) throw new Error("Authority changed");
    };
    mockFetch.mockResolvedValueOnce(errorResponse(401, 1001, "Provider rejected"));
    mockFetch.mockReturnValueOnce(new Promise<Response>((resolve) => { release = resolve; }));
    const pending = apiClient("/proxy/provider", { authorityGuard });
    const assertion = expect(pending).rejects.toThrow("Authority changed");
    await vi.waitFor(() => expect(mockFetch).toHaveBeenCalledTimes(2));
    changed = true;
    release(errorResponse(401, 1001, "Session expired"));
    await assertion;
    expect(mockSetUser).not.toHaveBeenCalled();
  });

  it("does not clear auth state for auth endpoints", async () => {
    const authEndpoints = [
      "/auth/login",
      "/auth/register",
      "/auth/refresh",
      "/auth/forgot-password",
      "/auth/reset-password",
      "/auth/verify-email",
      "/auth/resend-verification",
      "/auth/setup",
    ];

    for (const endpoint of authEndpoints) {
      mockFetch.mockReset();
      mockFetch.mockResolvedValueOnce(errorResponse(401, 1001, "Unauthorized"));

      try {
        await apiClient(endpoint);
        expect.fail(`should have thrown for ${endpoint}`);
      } catch (err) {
        expect(err).toBeInstanceOf(ApiError);
        expect((err as ApiError).status).toBe(401);
      }

      expect(mockFetch).toHaveBeenCalledTimes(1);
      expect(mockSetUser).not.toHaveBeenCalled();
    }
  });

  it("throws the original 401 response", async () => {
    mockFetch.mockResolvedValueOnce(errorResponse(401, 1001, "Expired"));

    await expect(apiClient("/users/me")).rejects.toMatchObject({
      status: 401,
      message: "Expired",
    });
  });
});

describe("api convenience methods", () => {
  it("api.get makes GET request", async () => {
    mockFetch.mockResolvedValueOnce(jsonResponse({ data: "test" }));
    const result = await api.get<{ data: string }>("/test");
    expect(result.data).toBe("test");
  });

  it("api.post makes POST request", async () => {
    mockFetch.mockResolvedValueOnce(jsonResponse({ created: true }));
    await api.post("/items", { name: "item" });
    const [, config] = mockFetch.mock.calls[0] as [string, RequestInit];
    expect(config.method).toBe("POST");
  });

  it("api.put makes PUT request", async () => {
    mockFetch.mockResolvedValueOnce(jsonResponse({ updated: true }));
    await api.put("/items/1", { name: "updated" });
    const [, config] = mockFetch.mock.calls[0] as [string, RequestInit];
    expect(config.method).toBe("PUT");
  });

  it("api.patch makes PATCH request", async () => {
    mockFetch.mockResolvedValueOnce(jsonResponse({ patched: true }));
    await api.patch("/items/1", { name: "patched" });
    const [, config] = mockFetch.mock.calls[0] as [string, RequestInit];
    expect(config.method).toBe("PATCH");
  });

  it("api.delete makes DELETE request", async () => {
    mockFetch.mockResolvedValueOnce(jsonResponse({ deleted: true }));
    await api.delete("/items/1");
    const [, config] = mockFetch.mock.calls[0] as [string, RequestInit];
    expect(config.method).toBe("DELETE");
  });
});

describe("safe upstream error boundary (#2275)", () => {
  it.each([[503, "<html><center>nginx</center></html>"], [502, "private upstream"], [504, ""], [503, '{"error":']])(
    "sanitizes HTTP %s and retains diagnostic headers", async (status, body) => {
      mockFetch.mockResolvedValueOnce(new Response(body as string, { status: status as number, headers: {
        "x-request-id": "request-2275", "X-NyxID-Trace-Id": "trace-2275",
      } }));
      await expect(apiClient("/assistant/nyxagent/agents")).rejects.toMatchObject({
        status, message: "NyxID is temporarily unavailable. Try again in a moment.", requestId: "request-2275", traceId: "trace-2275",
      });
      expect(mockFetch).toHaveBeenCalledTimes(1);
    });
  it.each([null, [], "<html>nginx</html>", { message: "private proxy body" }, { error: { message: "upstream" } }])(
    "rejects malformed JSON error envelopes", async (body) => {
      mockFetch.mockResolvedValueOnce(jsonResponse(body, 503));
      await expect(apiClient("/broken")).rejects.toThrow("NyxID is temporarily unavailable. Try again in a moment.");
    });
  it("preserves real API errors, legacy symbols and diagnostics", async () => {
    const body = { error: "bad_request", error_code: 1000, message: "Choose a valid name.", details: { field: "name" } };
    mockFetch.mockResolvedValueOnce(jsonResponse(body, 400));
    await expect(apiClient("/edit", { method: "POST" })).rejects.toMatchObject({ status: 400, message: body.message, errorResponse: body });
    mockFetch.mockResolvedValueOnce(jsonResponse({ error: "not_found" }, 404));
    await expect(apiClient("/gone")).rejects.toThrow("not_found");
  });
  it("maps network errors without replaying mutations and preserves cancellation", async () => {
    mockFetch.mockRejectedValueOnce(new TypeError("fetch failed: private address"));
    const request = api.post("/write", {});
    await expect(request).rejects.toBeInstanceOf(TypeError);
    await expect(request).rejects.toMatchObject({ status: 0, message: "Couldn't reach NyxID. Check your connection and try again." });
    expect(mockFetch).toHaveBeenCalledTimes(1);
    const abort = new DOMException("Cancelled", "AbortError");
    mockFetch.mockRejectedValueOnce(abort);
    await expect(api.get("/cancelled")).rejects.toBe(abort);
  });
  it("never displays a successful response's malformed JSON parser snippet", async () => {
    mockFetch.mockResolvedValueOnce(new Response("<html>private proxy page</html>", { status: 200 }));
    await expect(api.get("/broken")).rejects.toMatchObject({ status: 200, message: "NyxID couldn't complete this request. Please try again." });
  });
});
