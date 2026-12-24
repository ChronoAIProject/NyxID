import {
  act,
  fireEvent,
  render,
  screen,
  waitFor,
} from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { api, ApiError } from "@/lib/api-client";
import { AuthFlow } from "./auth-flow";

const {
  config,
  deviceState,
  mockDeviceClose,
  mockDeviceStart,
  mockNavigate,
  mockOpenExternal,
  loginFn,
  registerFn,
  toastFns,
} = vi.hoisted(() => ({
  config: {
    value: {
      invite_code_required: true,
      email_auth_enabled: true,
      social_providers: ["google", "github"] as string[],
    } as Record<string, unknown> | undefined,
  },
  deviceState: {
    phase: "idle" as string,
    request: null,
    remainingSeconds: null,
    error: null,
  },
  mockDeviceClose: vi.fn(),
  mockDeviceStart: vi.fn(),
  mockNavigate: vi.fn(),
  mockOpenExternal: vi.fn(),
  loginFn: vi.fn(),
  registerFn: vi.fn(),
  toastFns: { info: vi.fn(), error: vi.fn(), success: vi.fn() },
}));

vi.mock("@/hooks/use-public-config", () => ({
  usePublicConfig: () => ({ data: config.value }),
}));

vi.mock("@/hooks/use-auth", () => ({
  useLogin: () => ({ mutateAsync: loginFn, isPending: false }),
  useRegister: () => ({ mutateAsync: registerFn, isPending: false }),
}));

vi.mock("@tanstack/react-router", () => ({
  useNavigate: () => mockNavigate,
  Link: ({
    children,
    to,
  }: {
    readonly children: React.ReactNode;
    readonly to: string;
  }) => <a href={to}>{children}</a>,
}));

vi.mock("@/lib/navigation", () => ({
  openExternal: (url: string) => mockOpenExternal(url),
}));

vi.mock("sonner", () => ({ toast: toastFns }));

vi.mock("@/hooks/use-auth-device", () => ({
  useWebAuthDeviceLogin: () => ({
    ...deviceState,
    start: mockDeviceStart,
    generateNew: vi.fn(),
    close: mockDeviceClose,
  }),
}));

vi.mock("qrcode", () => ({
  default: { toDataURL: vi.fn().mockResolvedValue("data:image/png;base64,qr") },
}));

beforeEach(() => {
  vi.clearAllMocks();
  config.value = {
    invite_code_required: true,
    email_auth_enabled: true,
    social_providers: ["google", "github"],
  };
  deviceState.phase = "idle";
  deviceState.request = null;
  deviceState.remainingSeconds = null;
  deviceState.error = null;
});

afterEach(() => {
  vi.useRealTimers();
});

async function fillLoginAndSubmit(user: ReturnType<typeof userEvent.setup>) {
  await user.type(
    screen.getByPlaceholderText("you@example.com"),
    "user@example.com",
  );
  await user.type(
    screen.getByPlaceholderText("Enter your password"),
    "correct horse",
  );
  await user.click(screen.getByRole("button", { name: "Sign in" }));
}

describe("AuthFlow — login", () => {
  it("renders the NyxID app as the last peer provider row with one divider", () => {
    render(<AuthFlow initialPanel={0} />);

    const google = screen.getByRole("button", { name: "Continue with Google" });
    const nyxidApp = screen.getByRole("button", {
      name: "Continue with the NyxID app",
    });
    expect(nyxidApp.className).toBe(google.className);
    expect(nyxidApp.parentElement?.lastElementChild).toBe(nyxidApp);
    expect(screen.getAllByText("or")).toHaveLength(1);
  });

  it.each([
    { social: [] as string[], email: true, divider: 1 },
    { social: ["google"], email: false, divider: 0 },
    { social: [] as string[], email: false, divider: 0 },
  ])(
    "renders the always-available app method correctly for social=$social email=$email",
    ({ social, email, divider }) => {
      config.value = {
        invite_code_required: true,
        email_auth_enabled: email,
        social_providers: social,
      };
      render(<AuthFlow initialPanel={0} />);

      expect(
        screen.getByRole("button", { name: "Continue with the NyxID app" }),
      ).toBeInTheDocument();
      expect(screen.queryAllByText("or")).toHaveLength(divider);
      if (email) {
        expect(
          screen.getByPlaceholderText("Enter your password"),
        ).toBeInTheDocument();
      } else {
        expect(
          screen.queryByPlaceholderText("Enter your password"),
        ).not.toBeInTheDocument();
      }
    },
  );

  it("replaces all methods, the divider, and the email form while the app panel is open", async () => {
    const user = userEvent.setup();
    render(<AuthFlow initialPanel={0} />);

    await user.click(
      screen.getByRole("button", { name: "Continue with the NyxID app" }),
    );

    expect(mockDeviceStart).toHaveBeenCalledTimes(1);
    expect(
      screen.getByRole("heading", { name: "Continue with the NyxID app" }),
    ).toBeInTheDocument();
    expect(
      screen.queryByRole("button", { name: "Continue with Google" }),
    ).not.toBeInTheDocument();
    expect(screen.queryByText("or")).not.toBeInTheDocument();
    expect(
      screen.queryByPlaceholderText("Enter your password"),
    ).not.toBeInTheDocument();
    expect(
      screen.queryByRole("button", { name: "Sign up" }),
    ).not.toBeInTheDocument();

    await user.click(
      screen.getByRole("button", { name: "Back to all sign-in options" }),
    );
    expect(mockDeviceClose).toHaveBeenCalledTimes(1);
    expect(
      screen.getByRole("button", { name: "Continue with Google" }),
    ).toBeInTheDocument();
    expect(screen.getAllByText("or")).toHaveLength(1);
  });

  it("submits credentials and navigates to the Assistant on success", async () => {
    loginFn.mockResolvedValue({ mfaRequired: false });
    const user = userEvent.setup();
    render(<AuthFlow initialPanel={0} />);

    await fillLoginAndSubmit(user);

    await waitFor(() => {
      expect(loginFn).toHaveBeenCalledWith({
        email: "user@example.com",
        password: "correct horse",
      });
    });
    expect(mockNavigate).toHaveBeenCalledWith({ to: "/assistant" });
  });

  it.each([
    "/login/device?user_code=2ABCDEFGH",
    "/dashboard?explicit=1",
    "/oauth/authorize?client_id=app&state=review&scope=openid",
    "/orgs/join/invitation",
  ])("preserves the explicit same-origin return_to %s", async (path) => {
    loginFn.mockResolvedValue({ mfaRequired: false });
    const assignSpy = vi
      .spyOn(window.location, "assign")
      .mockImplementation(() => {});
    const returnTo = `${window.location.origin}${path}`;
    const user = userEvent.setup();
    render(<AuthFlow initialPanel={0} returnTo={returnTo} />);

    await fillLoginAndSubmit(user);

    await waitFor(() => expect(assignSpy).toHaveBeenCalledWith(returnTo));
    expect(mockNavigate).not.toHaveBeenCalled();
  });

  it("ignores an untrusted-origin return_to and falls back to the Assistant", async () => {
    loginFn.mockResolvedValue({ mfaRequired: false });
    const assignSpy = vi
      .spyOn(window.location, "assign")
      .mockImplementation(() => {});
    const user = userEvent.setup();
    // Open-redirect guard: a protocol-relative return_to must NOT be assigned.
    render(<AuthFlow initialPanel={0} returnTo="//evil.example/keys" />);

    await fillLoginAndSubmit(user);

    await waitFor(() =>
      expect(mockNavigate).toHaveBeenCalledWith({ to: "/assistant" }),
    );
    expect(assignSpy).not.toHaveBeenCalled();
  });

  it("shows the server error message and does not navigate on bad credentials", async () => {
    loginFn.mockRejectedValue(
      new ApiError(401, {
        error: "invalid_credentials",
        error_code: 1001,
        message: "Invalid email or password",
      }),
    );
    const user = userEvent.setup();
    render(<AuthFlow initialPanel={0} />);

    await fillLoginAndSubmit(user);

    expect(
      await screen.findByText("Invalid email or password"),
    ).toBeInTheDocument();
    expect(mockNavigate).not.toHaveBeenCalled();
  });

  it("shows a clean wrong-password message for the server's authentication_failed response", async () => {
    // Exact shape the backend returns for a wrong email or password.
    loginFn.mockRejectedValue(
      new ApiError(401, {
        error: "authentication_failed",
        error_code: 2000,
        message: "Authentication failed: Invalid email or password",
      }),
    );
    const user = userEvent.setup();
    render(<AuthFlow initialPanel={0} />);

    await fillLoginAndSubmit(user);

    expect(await screen.findByRole("alert")).toHaveTextContent(
      /^Invalid email or password$/,
    );
    expect(screen.queryByText(/Authentication failed:/)).not.toBeInTheDocument();
    expect(mockNavigate).not.toHaveBeenCalled();
  });

  it.each(["Invalid MFA code", "This account uses social login. Please sign in with your social provider.", "Password authentication is unavailable", "Authentication changed; sign in again", "Unknown server authentication detail"])("P2-3 sign-in preserves code2000 detail: %s", async (message) => {
    loginFn.mockRejectedValue(new ApiError(401,{error:"authentication_failed",error_code:2000,message:`Authentication failed: ${message}`}));
    const user=userEvent.setup();render(<AuthFlow initialPanel={0}/>);await fillLoginAndSubmit(user);
    expect(await screen.findByRole("alert")).toHaveTextContent(message);
    expect(screen.queryByText(/Authentication failed:/)).not.toBeInTheDocument();
  });

  it("does not navigate when the login response signals MFA is required", async () => {
    loginFn.mockResolvedValue({ mfaRequired: true });
    const user = userEvent.setup();
    render(<AuthFlow initialPanel={0} />);

    await fillLoginAndSubmit(user);

    await waitFor(() => expect(loginFn).toHaveBeenCalled());
    expect(mockNavigate).not.toHaveBeenCalled();
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  });

  it("maps a known social-auth error to a friendly message", () => {
    render(<AuthFlow initialPanel={0} socialError="social_auth_conflict" />);
    expect(screen.getByTestId("social-error")).toHaveTextContent(
      /already linked elsewhere/i,
    );
  });

  it("explains how to share a verified email after a provider refusal", () => {
    render(<AuthFlow initialPanel={0} socialError="social_auth_no_email" />);
    expect(screen.getByRole("alert")).toHaveTextContent("Verify an email address in your provider settings");
  });

  it("falls back to a generic message for an unknown social-auth error", () => {
    render(<AuthFlow initialPanel={0} socialError="totally_unknown" />);
    expect(screen.getByTestId("social-error")).toHaveTextContent(
      "Social sign-in failed. Please try again.",
    );
  });

  it("maps invite_code_already_redeemed to the already-redeemed message", () => {
    render(
      <AuthFlow initialPanel={0} socialError="invite_code_already_redeemed" />,
    );
    expect(screen.getByTestId("social-error")).toHaveTextContent(
      "This invite code has already been redeemed with this account.",
    );
  });

  it("shows reviewer email login directly without enabling email registration", async () => {
    config.value = {
      invite_code_required: true,
      email_auth_enabled: false,
      social_providers: ["google"],
    };
    loginFn.mockResolvedValue({ mfaRequired: false });
    const user = userEvent.setup();
    render(<AuthFlow initialPanel={0} enableEmailLogin />);

    expect(screen.getByPlaceholderText("Enter your password")).toBeInTheDocument();
    expect(
      screen.getByRole("button", { name: /Continue with Google/i }),
    ).toBeInTheDocument();

    await fillLoginAndSubmit(user);
    expect(loginFn).toHaveBeenCalledWith({
      email: "user@example.com",
      password: "correct horse",
    });
    expect(mockNavigate).toHaveBeenCalledWith({ to: "/assistant" });
    expect(registerFn).not.toHaveBeenCalled();

    await user.click(screen.getByRole("button", { name: "Sign up" }));
    await screen.findByRole("heading", { name: "Create your account" });
    expect(
      screen.queryByRole("button", { name: "Continue with Email" }),
    ).not.toBeInTheDocument();
    expect(window.location.pathname).toBe("/register");
    expect(new URLSearchParams(window.location.search).has("enable_email")).toBe(false);

    await user.click(screen.getAllByRole("button", { name: "Sign in" })[0]!);
    await screen.findByPlaceholderText("Enter your password");
    expect(window.location.pathname).toBe("/login");
    expect(new URLSearchParams(window.location.search).get("enable_email")).toBe("true");
  });
});

it("leaves room for the focus outline of Forgot password", () => {
  render(<AuthFlow initialPanel={0} />);
  expect(screen.getByRole("link", { name: "Forgot password?" }).closest(".overflow-hidden")).toBeNull();
});

describe("AuthFlow — register", () => {
  it.each(["GitHub", "Google"])("sends the entered invite in the %s registration body", async (provider) => {
    const url = "https://provider.example/authorize?state=opaque";
    const post = vi.spyOn(api, "post").mockResolvedValue({ authorization_url: url });
    try {
      const user = userEvent.setup();
      render(<AuthFlow initialPanel={1} returnTo="/assistant" />);
      await user.type(screen.getByPlaceholderText("NYX-XXXXXXXX"), "nyx-abcd1234");
      await user.click(screen.getByRole("button", { name: `Continue with ${provider}` }));
      expect(post).toHaveBeenCalledWith(`/auth/social/${provider.toLowerCase()}`, {
        invite_code: "NYX-ABCD1234", return_to: "/assistant",
      });
      expect(mockOpenExternal).toHaveBeenCalledWith(url);
    } finally {
      post.mockRestore();
    }
  });

  it.each([404, 405])("falls back to the legacy invite URL when POST returns %i", async (status) => {
    const fetch = vi.spyOn(globalThis, "fetch").mockResolvedValueOnce(new Response(null, { status }));
    try {
      const user = userEvent.setup();
      const returnTo = "/oauth/authorize?client_id=app&state=resume";
      render(<AuthFlow initialPanel={1} initialInviteCode="nyx-abcd1234" returnTo={returnTo} />);
      await user.click(screen.getByRole("button", { name: "Continue with GitHub" }));

      const expectedUrl = `${window.location.origin}/api/v1/auth/social/github?return_to=${encodeURIComponent(returnTo)}&invite_code=NYX-ABCD1234`;
      await waitFor(() => expect(mockOpenExternal).toHaveBeenCalledExactlyOnceWith(expectedUrl));
      expect(fetch).toHaveBeenCalledWith(
        "/api/v1/auth/social/github",
        expect.objectContaining({ method: "POST" }),
      );
      expect(toastFns.error).not.toHaveBeenCalled();
    } finally {
      fetch.mockRestore();
    }
  });

  it("shows the sign-in error when the registration POST returns 503", async () => {
    const fetch = vi.spyOn(globalThis, "fetch").mockResolvedValueOnce(new Response(null, { status: 503 }));
    try {
      const user = userEvent.setup();
      render(<AuthFlow initialPanel={1} initialInviteCode="NYX-ABCD1234" />);
      await user.click(screen.getByRole("button", { name: "Continue with GitHub" }));

      await waitFor(() => expect(toastFns.error).toHaveBeenCalledWith("Social sign-in failed. Please try again."));
      expect(mockOpenExternal).not.toHaveBeenCalled();
    } finally {
      fetch.mockRestore();
    }
  });

  it("allows email registration without a code when the flag is disabled", async () => {
    config.value = {
      invite_code_required: false,
      email_auth_enabled: true,
      social_providers: ["google"],
    };
    const user = userEvent.setup();
    render(<AuthFlow initialPanel={1} />);
    await user.click(
      screen.getByRole("button", { name: /Continue with Email/i }),
    );
    expect(
      screen.queryByPlaceholderText("NYX-XXXXXXXX"),
    ).not.toBeInTheDocument();

    registerFn.mockResolvedValue({ message: "Registration processed. You can now sign in." });
    const nameInput = screen.getByPlaceholderText("John Doe");
    // Wait for the panel transition's delayed autofocus before typing fields.
    await waitFor(() => expect(nameInput).toHaveFocus());
    await user.type(nameInput, "Ada Lovelace");
    await user.type(
      screen.getByPlaceholderText("you@example.com"),
      "ada@example.com",
    );
    await user.type(
      screen.getByPlaceholderText("Min 8 characters"),
      "Hunter22",
    );
    await user.type(
      screen.getByPlaceholderText("Re-enter your password"),
      "Hunter22",
    );
    await user.click(screen.getByRole("button", { name: "Create Account" }));

    // Validation and submit run asynchronously; the instrumented coverage
    // build can exceed the default 1 s wait.
    await waitFor(
      () => {
        expect(registerFn).toHaveBeenCalledWith({
          display_name: "Ada Lovelace",
          email: "ada@example.com",
          password: "Hunter22",
          invite_code: "",
        });
      },
      { timeout: 5000 },
    );
  });

  it("blocks the email step and shows the invite gate when no code is entered", async () => {
    const user = userEvent.setup();
    render(<AuthFlow initialPanel={1} />);

    await user.click(
      screen.getByRole("button", { name: /Continue with Email/i }),
    );

    expect(
      screen.getByText("An invite code is required to use NyxID at this time."),
    ).toBeInTheDocument();
    expect(registerFn).not.toHaveBeenCalled();
  });

  it("submits the registration with the normalized invite code on the happy path", async () => {
    registerFn.mockResolvedValue({ message: "Registration processed. You can now sign in." });
    const user = userEvent.setup();
    render(<AuthFlow initialPanel={1} initialInviteCode="nyx-abcd1234" />);

    await user.type(screen.getByPlaceholderText("John Doe"), "Ada Lovelace");
    await user.type(
      screen.getByPlaceholderText("you@example.com"),
      "ada@example.com",
    );
    await user.type(
      screen.getByPlaceholderText("Min 8 characters"),
      "Hunter22",
    );
    await user.type(
      screen.getByPlaceholderText("Re-enter your password"),
      "Hunter22",
    );
    await user.click(screen.getByRole("button", { name: "Create Account" }));

    await waitFor(() => {
      expect(registerFn).toHaveBeenCalledWith({
        display_name: "Ada Lovelace",
        email: "ada@example.com",
        password: "Hunter22",
        invite_code: "NYX-ABCD1234",
      });
    });
    expect(toastFns.info).toHaveBeenCalledWith("Registration processed. You can now sign in.");
    // The success path slides back to the login view via a timed fade —
    // flush those pending timers inside act() so they don't leak.
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 500));
    });
  });

  it("surfaces an email-already-registered error and stays on the form", async () => {
    registerFn.mockRejectedValue(
      new ApiError(409, {
        error: "email_exists",
        error_code: 1002,
        message: "An account with this email already exists",
      }),
    );
    const user = userEvent.setup();
    render(<AuthFlow initialPanel={1} initialInviteCode="NYX-ABCD1234" />);

    await user.type(screen.getByPlaceholderText("John Doe"), "Ada Lovelace");
    await user.type(
      screen.getByPlaceholderText("you@example.com"),
      "ada@example.com",
    );
    await user.type(
      screen.getByPlaceholderText("Min 8 characters"),
      "Hunter22",
    );
    await user.type(
      screen.getByPlaceholderText("Re-enter your password"),
      "Hunter22",
    );
    await user.click(screen.getByRole("button", { name: "Create Account" }));

    expect(
      await screen.findByText("An account with this email already exists"),
    ).toBeInTheDocument();
    expect(toastFns.info).not.toHaveBeenCalled();
  });
});

describe("AuthFlow — focus after switching to sign-in", () => {
  beforeEach(() => vi.useFakeTimers());
  afterEach(() => vi.useRealTimers());

  function switchToSignIn() {
    render(<AuthFlow initialPanel={1} />);
    fireEvent.click(screen.getAllByRole("button", { name: "Sign in" })[0]!);
    act(() => vi.advanceTimersByTime(250));
  }

  it("puts the cursor into the email field", () => {
    switchToSignIn();
    act(() => vi.advanceTimersByTime(1_000));
    expect(screen.getByPlaceholderText("you@example.com")).toHaveFocus();
  });

  it("leaves someone who already types a password in that field", () => {
    switchToSignIn();
    const password = screen.getByPlaceholderText("Enter your password");
    act(() => password.focus());
    act(() => vi.advanceTimersByTime(1_000));
    expect(password).toHaveFocus();
  });
});
