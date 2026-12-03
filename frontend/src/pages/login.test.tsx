import { render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { LoginPage } from "./login";

const { storeState } = vi.hoisted(() => ({
  storeState: { mfaRequired: false, mfaToken: null as string | null, sessionVerificationUnavailable: false, checkAuth: vi.fn() },
}));

// Stub children so we can assert WHICH one renders and WITH WHAT props.
vi.mock("@/components/auth/auth-flow", () => ({
  AuthFlow: (props: Record<string, unknown>) => (
    <div data-testid="auth-flow" data-props={JSON.stringify(props)} />
  ),
}));

vi.mock("@/components/auth/mfa-verify-form", () => ({
  MfaVerifyForm: (props: Record<string, unknown>) => (
    <div data-testid="mfa-verify-form" data-props={JSON.stringify(props)} />
  ),
}));

vi.mock("@/components/auth/web-device-login", () => ({
  WebDeviceLogin: (props: Record<string, unknown>) => (
    <div data-testid="web-device-login" data-props={JSON.stringify(props)}>
      Continue with the NyxID app
    </div>
  ),
}));

vi.mock("@/stores/auth-store", () => ({
  useAuthStore: (selector: (s: typeof storeState) => unknown) =>
    selector(storeState),
}));

beforeEach(() => {
  vi.clearAllMocks();
  storeState.mfaRequired = false;
  storeState.mfaToken = null;
  storeState.sessionVerificationUnavailable = false;
  window.history.pushState({}, "", "/login");
});

afterEach(() => {
  window.history.pushState({}, "", "/");
});

describe("LoginPage", () => {
  it("shows verification retry while the issuer is unavailable", () => {
    storeState.sessionVerificationUnavailable = true;
    render(<LoginPage />);
    expect(screen.getByRole("alert")).toHaveTextContent("Your session cannot be verified right now.");
    expect(screen.getByRole("button", { name: "Try again" })).toBeInTheDocument();
    expect(screen.queryByTestId("auth-flow")).not.toBeInTheDocument();
  });

  it("uses cookie MFA after a social callback even when password MFA state is stale", () => {
    storeState.mfaRequired = true;
    window.history.pushState({}, "", "/login?mfa=required&return_to=%2Fdashboard");
    render(<LoginPage />);
    expect(JSON.parse(screen.getByTestId("mfa-verify-form").dataset.props ?? "{}")).toEqual({ returnTo: "/dashboard", cookieChallenge: true });
    expect(screen.queryByTestId("auth-flow")).not.toBeInTheDocument();
    expect(JSON.parse(screen.getByTestId("web-device-login").dataset.props ?? "{}")).toEqual({
      allowAppHandoff: true,
      returnTo: "/dashboard",
      isOpen: false,
    });
  });

  it("explains an expired social challenge before showing sign-in", () => {
    window.history.pushState({}, "", "/login?mfa=expired");
    render(<LoginPage />);
    expect(screen.getByRole("alert")).toHaveTextContent("Your verification expired. Please sign in again.");
    expect(screen.getByTestId("auth-flow")).toBeInTheDocument();
  });
  it("renders the login AuthFlow (initialPanel=0) and forwards return_to, social error, and invite code", () => {
    window.history.pushState(
      {},
      "",
      "/login?enable_email=true&return_to=%2Fdashboard&error=access_denied&code=INVITE-5",
    );

    render(<LoginPage />);

    expect(screen.queryByTestId("mfa-verify-form")).not.toBeInTheDocument();
    const flow = screen.getByTestId("auth-flow");
    expect(JSON.parse(flow.dataset.props ?? "{}")).toEqual({
      allowAppHandoff: true,
      initialPanel: 0,
      enableEmailLogin: true,
      returnTo: "/dashboard",
      socialError: "access_denied",
      initialInviteCode: "INVITE-5",
    });
  });

  it.each([
    "",
    "?enable_email=false",
    "?enable_email=1",
    "?enable_email=TRUE",
    "?enable_email=",
  ])("keeps email login configured by the server for /login%s", (search) => {
    window.history.pushState({}, "", `/login${search}`);

    render(<LoginPage />);

    const flow = screen.getByTestId("auth-flow");
    expect(JSON.parse(flow.dataset.props ?? "{}")).toEqual({
      allowAppHandoff: true,
      initialPanel: 0,
    });
  });

  it("does not treat a device user_code query as login-page state", () => {
    window.history.pushState({}, "", "/login?user_code=ABCD-EFGH");

    render(<LoginPage />);

    const flow = screen.getByTestId("auth-flow");
    expect(JSON.parse(flow.dataset.props ?? "{}")).toEqual({
      allowAppHandoff: true,
      initialPanel: 0,
    });
  });

  it.each([["legacy-password-proof", false], [null, true]])(
    "renders MFA with the body or cookie challenge when the store has %p",
    (token, cookieChallenge) => {
    storeState.mfaRequired = true;
    storeState.mfaToken = token;
    window.history.pushState({}, "", "/login?return_to=%2Fdashboard");

    render(<LoginPage />);

    expect(screen.queryByTestId("auth-flow")).not.toBeInTheDocument();
    const form = screen.getByTestId("mfa-verify-form");
    expect(JSON.parse(form.dataset.props ?? "{}")).toEqual({
      returnTo: "/dashboard",
      cookieChallenge,
    });
    expect(JSON.parse(screen.getByTestId("web-device-login").dataset.props ?? "{}")).toEqual({
      allowAppHandoff: true,
      returnTo: "/dashboard",
      isOpen: false,
    });
  });
});
