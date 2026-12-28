import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { render, screen } from "@testing-library/react";
import { beforeEach, expect, it, vi } from "vitest";
import { api, ApiError } from "@/lib/api-client";
import { ConnectorContinuationPage } from "./connector-continuation";

const id = "8e1fcf2a-e679-4da2-9f54-2d90cd5f0085";
const auth = { isAuthenticated: false, isLoading: false, sessionVerificationUnavailable: false };
const params = { id };

vi.mock("@tanstack/react-router", () => ({
  getRouteApi: () => ({ useParams: () => params }),
}));
vi.mock("@/stores/auth-store", () => ({ useAuthStore: () => auth }));
vi.mock("@/lib/api-client", async (importOriginal) => ({
  ...await importOriginal<typeof import("@/lib/api-client")>(),
  api: { post: vi.fn() },
}));

function show() {
  render(
    <QueryClientProvider client={new QueryClient()}>
      <ConnectorContinuationPage />
    </QueryClientProvider>,
  );
}

beforeEach(() => {
  vi.resetAllMocks();
  params.id = id;
  auth.isAuthenticated = false;
  auth.sessionVerificationUnavailable = false;
  window.history.replaceState({}, "", `/connector-continuation/${id}?recover=1&ignore=untrusted#fragment`);
});

it("preserves the original redirect and account prompt without the recovery hint", () => {
  window.history.replaceState({}, "", `/connector-continuation/${id}`);
  show();
  expect(screen.getByText("Use the NyxID account that started this connection.")).toBeInTheDocument();
  const login = new URL((screen.getByRole("link", { name: "Sign in" }) as HTMLAnchorElement).href);
  expect(login.searchParams.get("return_to")).toBe(`${window.location.origin}/connector-continuation/${id}`);
});

it("explains the missing session before login and returns to only the same request", () => {
  show();
  expect(screen.getByText(/couldn’t find an active session/)).toBeInTheDocument();
  const login = new URL((screen.getByRole("link", { name: "Sign in" }) as HTMLAnchorElement).href);
  expect(login.pathname).toBe("/login");
  expect(login.searchParams.get("return_to")).toBe(`${window.location.origin}/connector-continuation/${id}?recover=1`);
  expect(api.post).not.toHaveBeenCalled();
});

it("shows a restart without requesting a preview for a terminal state", () => {
  params.id = "unavailable";
  show();
  expect(screen.getByRole("link", { name: "Open connections" })).toHaveAttribute("href", "/keys?tab=services");
  expect(api.post).not.toHaveBeenCalled();
});

it("requires a human confirmation after sign-in", async () => {
  auth.isAuthenticated = true;
  vi.mocked(api.post).mockResolvedValue({ account: "owner@example.test", provider: "GitHub" });
  show();
  expect(await screen.findByText("Connect GitHub to owner@example.test?")).toBeInTheDocument();
  const form = screen.getByRole("button", { name: "Confirm connection" }).closest("form");
  expect(form).toHaveAttribute("action", `/api/v1/providers/callback/continuation/${id}/confirm`);
  expect(form).toHaveAttribute("method", "post");
  expect(api.post).toHaveBeenCalledTimes(1);
  expect(api.post).toHaveBeenCalledWith(`/providers/callback/continuation/${id}`, {});
});

it.each([
  [401, "Sign in"],
  [403, "Sign in"],
  [404, "Open connections"],
  [503, "Try again"],
] as const)("offers a safe next step after a %s preview", async (status, label) => {
  auth.isAuthenticated = true;
  vi.mocked(api.post).mockRejectedValue(new ApiError(status, {
    error_code: 0, error: "unknown_error", message: "private detail",
  }));
  show();
  expect(await screen.findByText(label)).toBeInTheDocument();
  if (status === 403) {
    const login = new URL((screen.getByRole("link", { name: label }) as HTMLAnchorElement).href);
    expect(login.searchParams.get("direct")).toBe("true");
    expect(login.searchParams.get("return_to")).toBe(`${window.location.origin}/connector-continuation/${id}?recover=1`);
  }
  expect(screen.queryByText("private detail")).not.toBeInTheDocument();
  expect(screen.queryByText("Confirm connection")).not.toBeInTheDocument();
});
