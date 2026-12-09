import { fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { ApiError } from "@/lib/api-error";
import { VerifyEmailPage } from "./verify-email";

const { post } = vi.hoisted(() => ({ post: vi.fn() }));
vi.mock("@/lib/api-client", async () => ({
  ApiError: (await import("@/lib/api-error")).ApiError,
  api: { post },
}));

const token = "ab".repeat(32);

afterEach(() => {
  post.mockReset();
  window.history.replaceState(null, "", "/");
});

describe("VerifyEmailPage", () => {
  it("uses an explicit confirmation and offers a credential-free return to the app", async () => {
    window.history.replaceState(null, "", `/verify-email/confirm#token=${token}&from=mobile`);
    post.mockResolvedValue({ message: "Email verified successfully" });
    render(<VerifyEmailPage />);

    expect(post).not.toHaveBeenCalled();
    expect(screen.queryByRole("link", { name: "Return to the NyxID app" })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Verify email" }));

    expect(await screen.findByRole("status")).toHaveTextContent("Email verified");
    expect(post).toHaveBeenCalledWith("/auth/verify-email", { token });
    expect(window.location.hash).toBe("");
    expect(screen.getByRole("link", { name: "Return to the NyxID app" })).toHaveAttribute("href", "nyxid://auth/registration-return");
    expect(screen.getByRole("link", { name: "Sign in" })).toHaveAttribute("href", "/login?enable_email=true");
  });

  it("handles expired or used links and keeps a sign-in path", async () => {
    window.history.replaceState(null, "", `/verify-email/confirm#token=${token}`);
    post.mockRejectedValue(new ApiError(400, { error: "bad_request", error_code: 1000, message: "Invalid or expired verification token" }));
    render(<VerifyEmailPage />);
    fireEvent.click(screen.getByRole("button", { name: "Verify email" }));

    expect(await screen.findByRole("alert")).toHaveTextContent("expired, or already used");
    expect(screen.queryByRole("link", { name: "Return to the NyxID app" })).toBeNull();
    expect(screen.getByRole("link", { name: "Sign in" })).toBeVisible();
    post.mockResolvedValue({ message: "If this account needs verification, a new link will be sent. Check your inbox." });
    fireEvent.change(screen.getByLabelText("Email"), { target: { value: "person@example.test" } });
    fireEvent.click(screen.getByRole("button", { name: "Resend verification email" }));
    expect(await screen.findByRole("status")).toHaveTextContent("If this account needs verification");
    expect(post).toHaveBeenLastCalledWith("/auth/resend-verification", { email: "person@example.test", from_mobile: false });
  });
});
