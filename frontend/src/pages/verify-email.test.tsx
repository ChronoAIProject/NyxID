import {
  act,
  fireEvent,
  render,
  screen,
  waitFor,
} from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ApiError } from "@/lib/api-error";
import { VerifyEmailPage } from "./verify-email";

const { post } = vi.hoisted(() => ({ post: vi.fn() }));
vi.mock("@/lib/api-client", async () => ({
  ApiError: (await import("@/lib/api-error")).ApiError,
  api: { post },
}));

const token = "ab".repeat(32);

let restoreHistory: () => void;
beforeEach(() => {
  // Happy DOM emits hashchange for replaceState, unlike browsers. Suppress only
  // those synthetic events; location.hash navigation still reaches the page.
  const replacements: Array<{ oldURL: string; newURL: string }> = [];
  const replaceState = window.history.replaceState.bind(window.history);
  const historySpy = vi
    .spyOn(window.history, "replaceState")
    .mockImplementation((...args) => {
      const oldURL = window.location.href;
      replaceState(...args);
      const newURL = window.location.href;
      if (new URL(oldURL).hash !== new URL(newURL).hash)
        replacements.push({ oldURL, newURL });
    });
  const ignoreReplacement = (event: HashChangeEvent) => {
    const index = replacements.findIndex(
      ({ oldURL, newURL }) =>
        oldURL === event.oldURL && newURL === event.newURL,
    );
    if (index !== -1) {
      replacements.splice(index, 1);
      event.stopImmediatePropagation();
    }
  };
  window.addEventListener("hashchange", ignoreReplacement, true);
  restoreHistory = () => {
    window.removeEventListener("hashchange", ignoreReplacement, true);
    historySpy.mockRestore();
  };
});

afterEach(async () => {
  post.mockReset();
  window.history.replaceState(null, "", "/");
  await new Promise((resolve) => setTimeout(resolve, 0));
  restoreHistory();
});

describe("VerifyEmailPage", () => {
  it("offers sign-in and carries only the offer id into a new email for a used link", async () => {
    const id = crypto.randomUUID();
    window.history.replaceState(null, "", `/verify-email/confirm#token=${token}&offer_id=${id}&return_to=/other`);
    post.mockRejectedValueOnce(new ApiError(400, { error: "invalid", error_code: 1008, message: "Expired" }));
    render(<VerifyEmailPage />);
    fireEvent.click(screen.getByRole("button", { name: "Verify email" }));
    expect(await screen.findByRole("status")).toHaveTextContent("Sign in to continue to the offer");
    expect(screen.queryByRole("alert")).toBeNull();
    const signIn = screen.getByRole<HTMLAnchorElement>("link", { name: "Sign in" });
    expect(new URL(signIn.href).searchParams.get("return_to")).toBe(`${location.origin}/credits/offers/${id}`);
    fireEvent.change(screen.getByLabelText("Email"), { target: { value: "user@example.test" } });
    fireEvent.click(screen.getByRole("button", { name: "Resend verification email" }));
    await waitFor(() => expect(post).toHaveBeenLastCalledWith("/auth/resend-verification", {
      email: "user@example.test", from_mobile: false, offer_id: id,
    }));
  });

  it.each(["/other", "https://example.test", crypto.randomUUID() + "&offer_id=" + crypto.randomUUID()])(
    "ignores invalid or ambiguous offer destinations (%s)", (id) => {
      window.history.replaceState(null, "", `/verify-email/confirm?return_to=/other#offer_id=${id}&return_to=/other`);
      render(<VerifyEmailPage />);
      expect(screen.getByRole("link", { name: "Sign in" })).toHaveAttribute("href", "/login?enable_email=true");
    },
  );

  it("preserves a valid link across reload before explicit verification", async () => {
    window.history.replaceState(
      null,
      "",
      `/verify-email/confirm#token=${token}&from=mobile`,
    );
    const firstLoad = render(<VerifyEmailPage />);
    firstLoad.unmount();
    render(<VerifyEmailPage />);

    expect(screen.getByRole("button", { name: "Verify email" })).toBeEnabled();
    expect(post).not.toHaveBeenCalled();
    expect(window.location.hash).toBe(`#token=${token}&from=mobile`);
    post.mockResolvedValueOnce({ message: "verified" });
    fireEvent.click(screen.getByRole("button", { name: "Verify email" }));
    expect(await screen.findByRole("status")).toHaveTextContent(
      "Email verified",
    );
    expect(post).toHaveBeenCalledWith("/auth/verify-email", { token });
    expect(window.location.hash).toBe("");
    expect(
      screen.getByRole("link", { name: "Return to the NyxID app" }),
    ).toBeVisible();
  });

  it("keeps the new fragment when an old response wins the hashchange event race", async () => {
    let finishOld!: () => void;
    post.mockReturnValueOnce(
      new Promise<void>((resolve) => {
        finishOld = resolve;
      }),
    );
    window.history.replaceState(
      null,
      "",
      `/verify-email/confirm#token=${token}`,
    );
    render(<VerifyEmailPage />);
    fireEvent.click(screen.getByRole("button", { name: "Verify email" }));

    const freshFragment = `#token=${"cd".repeat(32)}&from=mobile`;
    await act(async () => {
      window.location.hash = freshFragment;
      finishOld();
    });
    await waitFor(() =>
      expect(
        screen.getByRole("button", { name: "Verify email" }),
      ).toBeEnabled(),
    );
    expect(window.location.hash).toBe(freshFragment);
    expect(screen.queryByRole("status")).toBeNull();
    expect(post).toHaveBeenCalledTimes(1);
  });

  it("uses an explicit confirmation and offers a credential-free return to the app", async () => {
    window.history.replaceState(
      null,
      "",
      `/verify-email/confirm#token=${token}&from=mobile`,
    );
    post.mockResolvedValue({ message: "Email verified successfully" });
    render(<VerifyEmailPage />);

    expect(post).not.toHaveBeenCalled();
    expect(
      screen.queryByRole("link", { name: "Return to the NyxID app" }),
    ).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Verify email" }));

    expect(await screen.findByRole("status")).toHaveTextContent(
      "Email verified",
    );
    expect(post).toHaveBeenCalledWith("/auth/verify-email", { token });
    expect(window.location.hash).toBe("");
    expect(
      screen.getByRole("link", { name: "Return to the NyxID app" }),
    ).toHaveAttribute("href", "nyxid://auth/registration-return");
    expect(screen.getByRole("link", { name: "Sign in" })).toHaveAttribute(
      "href",
      "/login?enable_email=true",
    );
  });

  it("handles expired or used links and keeps a sign-in path", async () => {
    window.history.replaceState(
      null,
      "",
      `/verify-email/confirm#token=${token}`,
    );
    post.mockRejectedValue(
      new ApiError(400, {
        error: "bad_request",
        error_code: 1000,
        message: "Invalid or expired verification token",
      }),
    );
    render(<VerifyEmailPage />);
    fireEvent.click(screen.getByRole("button", { name: "Verify email" }));

    expect(await screen.findByRole("alert")).toHaveTextContent(
      "expired, or already used",
    );
    expect(
      screen.queryByRole("link", { name: "Return to the NyxID app" }),
    ).toBeNull();
    expect(screen.getByRole("link", { name: "Sign in" })).toBeVisible();
    post.mockResolvedValue({
      message:
        "If this account needs verification, a new link will be sent. Check your inbox.",
    });
    fireEvent.change(screen.getByLabelText("Email"), {
      target: { value: "person@example.test" },
    });
    fireEvent.click(
      screen.getByRole("button", { name: "Resend verification email" }),
    );
    expect(await screen.findByRole("status")).toHaveTextContent(
      "If this account needs verification",
    );
    expect(post).toHaveBeenLastCalledWith("/auth/resend-verification", {
      email: "person@example.test",
      from_mobile: false,
    });
  });

  it("offers explicit verification for a new link in an existing invalid-link tab", async () => {
    window.history.replaceState(
      null,
      "",
      `/verify-email/confirm#token=${token}`,
    );
    post.mockRejectedValueOnce(
      new ApiError(400, {
        error: "bad_request",
        error_code: 1000,
        message: "Invalid or expired verification token",
      }),
    );
    render(<VerifyEmailPage />);
    fireEvent.click(screen.getByRole("button", { name: "Verify email" }));
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "expired, or already used",
    );

    post.mockResolvedValueOnce({ message: "accepted" });
    fireEvent.change(screen.getByLabelText("Email"), {
      target: { value: "person@example.test" },
    });
    fireEvent.click(
      screen.getByRole("button", { name: "Resend verification email" }),
    );
    expect(await screen.findByRole("status")).toHaveTextContent(
      "Check your inbox",
    );

    const freshToken = "cd".repeat(32);
    await act(async () => {
      window.location.hash = `token=${freshToken}&from=mobile`;
    });
    expect(
      await screen.findByRole("button", { name: "Verify email" }),
    ).toBeEnabled();
    expect(screen.queryByRole("alert")).toBeNull();
    expect(screen.queryByRole("status")).toBeNull();
    expect(window.location.hash).toBe(`#token=${freshToken}&from=mobile`);
    expect(post).toHaveBeenCalledTimes(2);

    post.mockResolvedValueOnce({ message: "verified" });
    fireEvent.click(screen.getByRole("button", { name: "Verify email" }));
    expect(await screen.findByRole("status")).toHaveTextContent(
      "Email verified",
    );
    expect(post).toHaveBeenLastCalledWith("/auth/verify-email", {
      token: freshToken,
    });
    expect(
      screen.getByRole("link", { name: "Return to the NyxID app" }),
    ).toBeVisible();
  });

  it.each([200, 400, 503])(
    "ignores an old HTTP %s response while the new link is pending",
    async (status) => {
      let finishOld!: () => void;
      let finishNew!: () => void;
      post.mockReturnValueOnce(
        new Promise<void>((resolve, reject) => {
          finishOld = () =>
            status === 200
              ? resolve()
              : reject(
                  new ApiError(status, {
                    error: "failure",
                    error_code: 1000,
                    message: "Old request result",
                  }),
                );
        }),
      );
      post.mockReturnValueOnce(
        new Promise<void>((resolve) => {
          finishNew = resolve;
        }),
      );
      window.history.replaceState(
        null,
        "",
        `/verify-email/confirm#token=${token}`,
      );
      render(<VerifyEmailPage />);
      fireEvent.click(screen.getByRole("button", { name: "Verify email" }));
      expect(
        screen.getByRole("button", { name: "Verify email" }),
      ).toBeDisabled();

      const freshToken = "ef".repeat(32);
      await act(async () => {
        window.location.hash = `token=${freshToken}&from=mobile`;
      });
      await waitFor(() =>
        expect(
          screen.getByRole("button", { name: "Verify email" }),
        ).toBeEnabled(),
      );
      expect(post).toHaveBeenCalledTimes(1);
      fireEvent.click(screen.getByRole("button", { name: "Verify email" }));
      expect(post).toHaveBeenLastCalledWith("/auth/verify-email", {
        token: freshToken,
      });

      await act(async () => finishOld());
      expect(
        screen.getByRole("button", { name: "Verify email" }),
      ).toBeDisabled();
      expect(screen.queryByRole("status")).toBeNull();
      expect(screen.queryByRole("alert")).toBeNull();
      expect(window.location.hash).toBe(`#token=${freshToken}&from=mobile`);
      expect(post).toHaveBeenCalledTimes(2);

      await act(async () => finishNew());
      expect(await screen.findByRole("status")).toHaveTextContent(
        "Email verified",
      );
      expect(
        screen.getByRole("link", { name: "Return to the NyxID app" }),
      ).toBeVisible();
    },
  );
});
