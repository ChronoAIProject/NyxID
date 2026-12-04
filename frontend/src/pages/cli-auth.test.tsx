import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

// Mode-B-adjacent CLI auth landing page (`/cli-auth`). The CLI opens this
// URL with `?port=…&state=…&client_ua=…`; the page mints a fresh access
// token via the cookie session and bounces it back to the CLI's loopback
// callback. These tests pin: the loading/invalid/authenticated branches,
// the unauthenticated → /login redirect (preserving return_to), and the
// S256-bound single-use code delivery to the exact loopback callback.

const { mockNavigate, mockPost, storeState } = vi.hoisted(() => ({
  mockNavigate: vi.fn(),
  mockPost: vi.fn(),
  storeState: { isAuthenticated: false, isLoading: false },
}));

vi.mock("@tanstack/react-router", () => ({
  useNavigate: () => mockNavigate,
  useSearch: () => Object.fromEntries(new URLSearchParams(window.location.search)),
}));

vi.mock("@/stores/auth-store", () => ({
  useAuthStore: Object.assign(() => storeState, { getState: () => storeState }),
}));

vi.mock("@/lib/api-client", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/api-client")>()),
  api: { post: mockPost },
  apiClient: (path: string, options: { body?: unknown }) => mockPost(path, options.body),
}));

import { ApiError } from "@/lib/api-client";
import { CliAuthPage } from "./cli-auth";

const challenge = "A".repeat(43);
const deliveryCode = "a".repeat(64);
let assignSpy: ReturnType<typeof vi.spyOn>;

function setSearch(params: Record<string, string>) {
  window.history.replaceState({}, "", `/cli-auth?${new URLSearchParams({ state: "test-state", code_challenge: challenge, ...params })}`);
}

beforeEach(() => {
  vi.clearAllMocks();
  storeState.isAuthenticated = false;
  storeState.isLoading = false;
  window.history.pushState({}, "", "/cli-auth");
  assignSpy = vi
    .spyOn(window.location, "assign")
    .mockImplementation(() => {});
});

afterEach(() => {
  assignSpy.mockRestore();
});

describe("CliAuthPage", () => {
  it("shows a terminal cancellation state without retrying the CLI callback", async () => {
    storeState.isAuthenticated = true;
    setSearch({ port: "5555", state: "cancel-step-up" });
    mockPost.mockRejectedValueOnce(
      new ApiError(403, {
        error: "mfa_step_up_required",
        error_code: 2003,
        message: "Verify this session with your authenticator.",
      }),
    );
    render(<CliAuthPage />);
    const user = userEvent.setup();
    await user.click(screen.getByRole("button", { name: "Authorize CLI sign-in" }));
    expect(
      await screen.findByRole("region", { name: "Verify this session" }),
    ).toBeVisible();
    await user.click(screen.getByRole("button", { name: "Cancel" }));
    expect(screen.getByRole("alert")).toHaveTextContent(
      "Verification cancelled. Run nyxid login again.",
    );
    expect(
      screen.queryByRole("region", { name: "Verify this session" }),
    ).not.toBeInTheDocument();
    expect(
      screen.queryByText("Sending credentials to the NyxID CLI..."),
    ).not.toBeInTheDocument();
    expect(assignSpy).not.toHaveBeenCalled();
    expect(mockPost).toHaveBeenCalledTimes(1);
    expect(mockPost).toHaveBeenCalledWith("/auth/cli-token", {
      client_ua: undefined,
      code_challenge: challenge,
      code_challenge_method: "S256",
    });
    expect(storeState.isAuthenticated).toBe(true);
  });

  it("steps up inline and retries the CLI callback without signing out", async () => {
    storeState.isAuthenticated = true;
    setSearch({ port: "5555", state: "step-up" });
    mockPost.mockRejectedValueOnce(new ApiError(403, {error: "mfa_step_up_required", error_code: 2003,
      message: "Approving sign-ins on other devices requires MFA. Verify this session with your authenticator, or approve from a device where you signed in with MFA."}));
    render(<CliAuthPage />);
    const user = userEvent.setup();
    await user.click(screen.getByRole("button", { name: "Authorize CLI sign-in" }));
    expect(await screen.findByRole("region", {name: "Verify this session"})).toBeVisible();
    expect(assignSpy).not.toHaveBeenCalled();
    mockPost.mockResolvedValueOnce({message: "Session verified"}).mockResolvedValueOnce({code: deliveryCode});
    await user.type(screen.getByLabelText("Authenticator code"), "123456");
    await user.click(screen.getByRole("button", {name: "Verify & continue"}));
    await waitFor(() => expect(assignSpy).toHaveBeenCalledTimes(1));
    expect(mockPost.mock.calls.map(([path]) => path)).toEqual(["/auth/cli-token", "/auth/mfa/step-up", "/auth/cli-token"]);
  });
  it("shows a skeleton (no redirect, no token POST) while auth is still loading", () => {
    storeState.isLoading = true;
    setSearch({ port: "5555" });

    const { container } = render(<CliAuthPage />);

    // Skeleton render — none of the resolved-state copy is present.
    expect(container.querySelector('[class*="h-32"]')).toBeTruthy();
    expect(
      screen.queryByText(/Invalid CLI Auth Request/i),
    ).not.toBeInTheDocument();
    expect(
      screen.queryByText(/CLI Authentication/i),
    ).not.toBeInTheDocument();
    expect(assignSpy).not.toHaveBeenCalled();
    expect(mockPost).not.toHaveBeenCalled();
  });

  it("redirects unauthenticated users to /login with a return_to that preserves port/state/client_ua", async () => {
    storeState.isAuthenticated = false;
    setSearch({ port: "5555", state: "xyz", client_ua: "nyxid/1.2" });

    render(<CliAuthPage />);

    await waitFor(() => {
      expect(assignSpy).toHaveBeenCalledTimes(1);
    });
    const target = assignSpy.mock.calls[0]![0] as string;
    expect(target.startsWith("/login?return_to=")).toBe(true);
    const returnTo = decodeURIComponent(target.split("return_to=")[1]!);
    expect(returnTo).toBe(
      `${window.location.origin}/cli-auth?port=5555&state=xyz&client_ua=nyxid%2F1.2&code_challenge=${challenge}`,
    );
    // No token request when not authenticated.
    expect(mockPost).not.toHaveBeenCalled();
  });

  it("renders the invalid-request panel and routes to /dashboard when there is no port", async () => {
    storeState.isAuthenticated = true;
    setSearch({}); // authenticated but missing the CLI callback port

    const user = userEvent.setup();
    render(<CliAuthPage />);

    expect(
      screen.getByRole("heading", { name: /Invalid CLI Auth Request/i }),
    ).toBeInTheDocument();
    // Authenticated-but-no-port must NOT attempt the token callback.
    expect(mockPost).not.toHaveBeenCalled();
    expect(assignSpy).not.toHaveBeenCalled();

    await user.click(screen.getByRole("button", { name: /Go to Dashboard/i }));
    expect(mockNavigate).toHaveBeenCalledWith({ to: "/dashboard" });
  });

  it.each(["@host", "host:1", "0", "65536", "+80", " 80", "80 ", "1e2", "1.5"])(
    "requires a decimal loopback port for %j",
    (port) => {
      storeState.isAuthenticated = true;
      setSearch({ port });
      render(<CliAuthPage />);
      expect(screen.getByRole("heading", { name: "Invalid CLI Auth Request" })).toBeVisible();
      expect(mockPost).not.toHaveBeenCalled();
      expect(assignSpy).not.toHaveBeenCalled();
    },
  );

  it("delivers only a bound code and state to the loopback callback", async () => {
    storeState.isAuthenticated = true;
    setSearch({ port: "5555", state: "st-1", client_ua: "nyxid/9" });
    mockPost.mockResolvedValueOnce({
      code: deliveryCode,
    });

    render(<CliAuthPage />);

    expect(mockPost).not.toHaveBeenCalled();
    expect(assignSpy).not.toHaveBeenCalled();
    expect(screen.getByText("http://127.0.0.1:5555/callback")).toBeVisible();
    await userEvent.click(screen.getByRole("button", { name: "Authorize CLI sign-in" }));
    expect(
      screen.getByRole("heading", { name: /CLI Authentication/i }),
    ).toBeInTheDocument();

    await waitFor(() => {
      expect(mockPost).toHaveBeenCalledWith("/auth/cli-token", {
        client_ua: "nyxid/9",
        code_challenge: challenge,
        code_challenge_method: "S256",
      });
    });
    await waitFor(() => {
      expect(assignSpy).toHaveBeenCalledTimes(1);
    });
    const callback = new URL(assignSpy.mock.calls[0]![0] as string);
    expect(callback.origin).toBe("http://127.0.0.1:5555");
    expect(callback.pathname).toBe("/callback");
    expect(callback.searchParams.get("code")).toBe(deliveryCode);
    expect([...callback.searchParams.keys()].sort()).toEqual(["code", "state"]);
    expect(callback.searchParams.get("state")).toBe("st-1");
  });

  it.each<Record<string, string>>([
    { state: "" }, { code_challenge: "" }, { code_challenge: "invalid" },
  ])("rejects legacy or unbound callback requests before issuance: %j", (params) => {
    storeState.isAuthenticated = true;
    setSearch({ port: "6000", ...params });
    render(<CliAuthPage />);
    expect(screen.getByRole("heading", { name: "Invalid CLI Auth Request" })).toBeVisible();
    expect(mockPost).not.toHaveBeenCalled();
    expect(assignSpy).not.toHaveBeenCalled();
  });

  it("does not redirect bearer tokens returned by an older backend", async () => {
    storeState.isAuthenticated = true;
    setSearch({ port: "6000" });
    mockPost.mockResolvedValueOnce({ access_token: "legacy-access", refresh_token: "legacy-refresh" });
    render(<CliAuthPage />);
    await userEvent.click(screen.getByRole("button", { name: "Authorize CLI sign-in" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("Failed to send token to CLI.");
    expect(assignSpy).not.toHaveBeenCalled();
    expect(document.body.textContent).not.toContain("legacy-access");
    expect(document.body.textContent).not.toContain("legacy-refresh");
  });

  it("renders an in-page failure message (no callback redirect) when token minting fails", async () => {
    storeState.isAuthenticated = true;
    setSearch({ port: "7000" });
    mockPost.mockRejectedValueOnce(new Error("session expired"));

    render(<CliAuthPage />);
    await userEvent.click(screen.getByRole("button", { name: "Authorize CLI sign-in" }));

    await waitFor(() => {
      expect(mockPost).toHaveBeenCalledTimes(1);
    });
    // The catch path rewrites document.body with a failure notice and
    // never redirects to the loopback callback.
    await waitFor(() => {
      expect(document.body.innerHTML).toMatch(
        /Failed to send token to CLI/i,
      );
    });
    expect(assignSpy).not.toHaveBeenCalled();
  });
});
