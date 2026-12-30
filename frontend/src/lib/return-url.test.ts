import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { isConnectorContinuationPath, isSessionResumeLogin, resolveTrustedAuthReturnTo } from "./return-url";

describe("resolveTrustedAuthReturnTo", () => {
  beforeEach(() => {
    window.history.pushState(null, "", "/login");
  });

  afterEach(() => {
    vi.unstubAllEnvs();
  });

  it.each([
    "//evil.com/x",
    "https://evil.com/",
    "javascript:alert(1)",
    "data:text/html,<script>alert(1)</script>",
    "https://[malformed",
  ])("rejects unsafe or malformed return_to %s", (value) => {
    expect(resolveTrustedAuthReturnTo(value)).toBeNull();
  });

  it("accepts same-origin absolute and site-relative paths as normalized hrefs", () => {
    const absolute = `${window.location.origin}/keys?tab=security#sessions`;

    expect(resolveTrustedAuthReturnTo(absolute)).toBe(absolute);
    expect(resolveTrustedAuthReturnTo("/dashboard?tab=home#top")).toBe(
      `${window.location.origin}/dashboard?tab=home#top`,
    );
  });

  it.each(["device", "agent-key"])("preserves the code query in a same-origin %s approval return_to", (flow) => {
    const path = `/login/${flow}?user_code=2ABCDEFGH`;
    const absolute = `${window.location.origin}${path}`;
    expect(resolveTrustedAuthReturnTo(path)).toBe(absolute);
    expect(resolveTrustedAuthReturnTo(absolute)).toBe(absolute);
  });

  it("accepts a configured backend origin", () => {
    vi.stubEnv("VITE_BACKEND_URL", "https://api.example.test/api/v1/");

    expect(
      resolveTrustedAuthReturnTo("https://api.example.test/session?source=device"),
    ).toBe("https://api.example.test/session?source=device");
  });
});

describe("isSessionResumeLogin", () => {
  function resumeLogin(path: string, options: Record<string, string> = {}) {
    const params = new URLSearchParams({ return_to: path, ...options });
    return new URL(`/login?${params}`, window.location.origin) as unknown as Location;
  }

  it("resumes a same-origin OAuth authorization after browser-session restoration", () => {
    expect(isSessionResumeLogin(resumeLogin("/oauth/authorize?client_id=local-client"))).toBe(true);
  });

  it("resumes a local decision window after session restoration, leaving MFA in charge while pending", () => {
    const path = "/assistant/review/plans/66973522-e335-4028-98a3-ebeb9f9ee537?popup=1";
    expect(isSessionResumeLogin(resumeLogin(path))).toBe(true);
    expect(isSessionResumeLogin(resumeLogin(path, { mfa: "required" }))).toBe(false);
    expect(isSessionResumeLogin(resumeLogin("https://other.example" + path))).toBe(false);
  });

  it.each([
    ["/keys", {}],
    ["/oauth/authorize?prompt=consent+login", {}],
    ["/oauth/authorize", { direct: "true" }],
    ["/oauth/authorize", { mfa: "required" }],
    ["/oauth/authorize", { error: "login_failed" }],
    ["/oauth/authorize", { browser_sso_error: "unavailable" }],
    ["", {}],
  ] as const)("keeps the normal login flow for %s with %j", (path, options) => {
    expect(isSessionResumeLogin(resumeLogin(path, options))).toBe(false);
  });

  it("resumes only local connector continuations and keeps other paths protected", () => {
    const path = "/connector-continuation/8e1fcf2a-e679-4da2-9f54-2d90cd5f0085";
    expect(isConnectorContinuationPath(path)).toBe(true);
    expect(isConnectorContinuationPath("/connector-continuation/unavailable")).toBe(true);
    expect(isSessionResumeLogin(resumeLogin(path))).toBe(false);
    expect(isSessionResumeLogin(resumeLogin(path + "?recover=1"))).toBe(true);
    expect(isSessionResumeLogin(resumeLogin("https://other.example" + path + "?recover=1"))).toBe(false);
    for (const other of [path + "/admin", "/connector-continuation/", "/connector-continuation/x", "/providers/callback"]) {
      expect(isConnectorContinuationPath(other)).toBe(false);
    }
  });

  it("limits session resume handling to the login route", () => {
    const location = new URL("/keys?return_to=%2Foauth%2Fauthorize", window.location.origin);
    expect(isSessionResumeLogin(location as unknown as Location)).toBe(false);
  });
});
