import { act, cleanup, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const { mockNavigate } = vi.hoisted(() => ({
  mockNavigate: vi.fn(),
}));

vi.mock("@tanstack/react-router", () => ({
  useNavigate: () => mockNavigate,
}));

import { OAuthErrorPage } from "./oauth-error";
import { appI18n } from "@/i18n";

function setSearch(query: string) {
  window.history.pushState({}, "", `/oauth/error${query}`);
}

beforeEach(() => {
  vi.clearAllMocks();
});

afterEach(async () => {
  cleanup();
  await appI18n.changeLanguage("en");
  window.history.pushState({}, "", "/");
});

describe("OAuthErrorPage", () => {
  it("uses fixed public copy for a known error code", () => {
    setSearch("?code=invalid_scope&message=The%20requested%20scope%20is%20invalid");

    render(<OAuthErrorPage />);

    // ERROR_LABELS["invalid_scope"] === "Invalid Scope" (rendered as CardTitle).
    expect(screen.getByText("Invalid Scope")).toBeInTheDocument();
    // Query-supplied messages cannot replace public copy.
    expect(
      screen.getByText("The requested scope is invalid. Contact the application developer."),
    ).toBeInTheDocument();
    // The raw error code is surfaced under the "Error code" label.
    const codeBlock = screen.getByText("Error code").parentElement!;
    expect(within(codeBlock).getByText("invalid_scope")).toBeInTheDocument();
  });

  it("falls back to the generic title for an unrecognized error code", () => {
    setSearch("?code=teapot&message=Short%20and%20stout");

    render(<OAuthErrorPage />);

    expect(screen.getByText("Authorization Error")).toBeInTheDocument();
    expect(screen.queryByText("teapot")).not.toBeInTheDocument();
    expect(screen.queryByText("Short and stout")).not.toBeInTheDocument();
    expect(screen.getByText("unknown_error")).toBeInTheDocument();
  });

  it("uses default code and message when params are absent", () => {
    setSearch("");

    render(<OAuthErrorPage />);

    // No code -> "unknown_error" -> generic "Authorization Error" title.
    expect(screen.getByText("Authorization Error")).toBeInTheDocument();
    expect(screen.getByText("unknown_error")).toBeInTheDocument();
    expect(
      screen.getByText("An unexpected error occurred during authorization."),
    ).toBeInTheDocument();
  });

  it("localizes fixed fallback copy while discarding query details", async () => {
    setSearch("?code=custom_code");
    const view = render(<OAuthErrorPage />);
    await act(() => appI18n.changeLanguage("zh-CN").then(() => undefined));
    expect(screen.getByText("授权错误")).toBeInTheDocument();
    expect(screen.getByText("授权时出现意外错误。")).toBeInTheDocument();
    expect(screen.queryByText("custom_code")).not.toBeInTheDocument();
    setSearch("?code=custom_code&message=Provider-specific%20detail");
    view.rerender(<OAuthErrorPage />);
    expect(screen.queryByText("Provider-specific detail")).not.toBeInTheDocument();
    expect(screen.getByText("授权时出现意外错误。")).toBeInTheDocument();
  });

  it("links a missing required service to the existing connection flow", async () => {
    const user = userEvent.setup();
    const backSpy = vi
      .spyOn(window.history, "back")
      .mockImplementation(() => undefined);
    setSearch(
      "?code=required_service_not_connected" +
        "&message=Required%20service%20is%20not%20connected" +
        "&service_slug=chrono-llm-public" +
        "&service_name=Chrono%20Public%20LLM",
    );

    render(<OAuthErrorPage />);

    expect(screen.getByText("Connect a Required Service")).toBeInTheDocument();
    expect(screen.queryByText("Chrono Public LLM")).not.toBeInTheDocument();
    expect(screen.getByText("chrono-llm-public")).toBeInTheDocument();
    expect(
      screen.getByText("Connect the required service, then retry authorization."),
    ).toBeInTheDocument();

    const connect = screen.getByRole("link", { name: /Connect service/ });
    expect(connect).toHaveAttribute(
      "href",
      "/keys?tab=services&slug=chrono-llm-public",
    );
    expect(connect).toHaveAttribute("target", "_blank");

    await user.click(
      screen.getByRole("button", { name: /Retry authorization/ }),
    );
    expect(backSpy).toHaveBeenCalledTimes(1);
    backSpy.mockRestore();
  });

  it.each(["_internal", "-legacy", "a".repeat(160)])("preserves valid catalog recovery slug %s", (slug) => {
    setSearch(`?code=required_service_not_connected&service_slug=${slug}`);
    render(<OAuthErrorPage />);
    expect(screen.getByRole("link", { name: /Connect service/ })).toHaveAttribute(
      "href", `/keys?tab=services&slug=${slug}`,
    );
  });

  it("rejects unsafe service identifiers and ignores a spoofed display name", () => {
    setSearch("?code=required_service_not_connected&service_slug=javascript%3Aalert(1)&service_name=ATTACKER&message=INTERNAL_DETAIL");
    render(<OAuthErrorPage />);
    expect(screen.queryByRole("link", { name: /Connect service/ })).not.toBeInTheDocument();
    expect(screen.queryByText(/ATTACKER|INTERNAL_DETAIL|javascript:/)).not.toBeInTheDocument();
    expect(screen.getByText("Connect the required service, then retry authorization.")).toBeInTheDocument();
  });

  it("Go Back calls window.history.back()", async () => {
    const user = userEvent.setup();
    setSearch("?code=login_required");
    const backSpy = vi.spyOn(window.history, "back").mockImplementation(() => undefined);

    render(<OAuthErrorPage />);

    await user.click(screen.getByRole("button", { name: "Go Back" }));
    expect(backSpy).toHaveBeenCalledTimes(1);
    backSpy.mockRestore();
  });

  it("Home navigates to /dashboard", async () => {
    const user = userEvent.setup();
    setSearch("?code=login_required");

    render(<OAuthErrorPage />);

    await user.click(screen.getByRole("button", { name: "Home" }));
    expect(mockNavigate).toHaveBeenCalledWith({ to: "/dashboard" });
  });

  it("maps each documented error code to its label", () => {
    const cases: Record<string, string> = {
      invalid_request: "Invalid Request",
      invalid_redirect_uri: "Invalid Redirect URI",
      not_found: "Client Not Found",
      bad_request: "Bad Request",
      pkce_verification_failed: "PKCE Verification Failed",
      consent_required: "Consent Required",
      login_required: "Login Required",
      required_service_not_connected: "Connect a Required Service",
    };
    for (const [code, label] of Object.entries(cases)) {
      setSearch(`?code=${code}`);
      const { unmount } = render(<OAuthErrorPage />);
      // CardTitle is a styled div, so match the label by text, not role.
      expect(screen.getByText(label)).toBeInTheDocument();
      // The code block also reflects the same code.
      const codeBlock = screen.getByText("Error code").parentElement!;
      expect(within(codeBlock).getByText(code)).toBeInTheDocument();
      unmount();
    }
  });
});
