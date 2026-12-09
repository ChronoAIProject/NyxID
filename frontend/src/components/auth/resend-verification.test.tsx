import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { ApiError } from "@/lib/api-error";
import { ResendVerification } from "./resend-verification";

const { post } = vi.hoisted(() => ({ post: vi.fn() }));
vi.mock("@/lib/api-client", async () => ({
  ApiError: (await import("@/lib/api-error")).ApiError,
  api: { post },
}));
afterEach(() => post.mockReset());

it("sends an explicit mobile recovery request and blocks concurrent clicks", async () => {
  let finish!: () => void;
  post.mockReturnValue(
    new Promise<void>((resolve) => {
      finish = resolve;
    }),
  );
  render(<ResendVerification email="person@example.test" fromMobile />);
  const button = screen.getByRole("button", {
    name: "Resend verification email",
  });
  fireEvent.click(button);
  fireEvent.click(button);
  await waitFor(() => expect(post).toHaveBeenCalledTimes(1));
  expect(post).toHaveBeenCalledWith("/auth/resend-verification", {
    email: "person@example.test",
    from_mobile: true,
  });
  finish();
  expect(await screen.findByRole("status")).toHaveTextContent(
    "If this account needs verification",
  );
});

it.each([429, 503])(
  "shows safe recovery feedback for HTTP %s and permits retry",
  async (status) => {
    post.mockRejectedValue(
      new ApiError(status, {
        error: "unavailable",
        error_code: 1005,
        message: "private relay diagnostic",
      }),
    );
    render(<ResendVerification email="person@example.test" />);
    fireEvent.click(
      screen.getByRole("button", { name: "Resend verification email" }),
    );
    expect(await screen.findByRole("alert")).toHaveTextContent(
      status === 429 ? "Please wait" : "Could not request",
    );
    expect(screen.queryByText("private relay diagnostic")).toBeNull();
    post.mockResolvedValue({ message: "accepted" });
    fireEvent.click(
      screen.getByRole("button", { name: "Resend verification email" }),
    );
    expect(await screen.findByRole("status")).toHaveTextContent(
      "Check your inbox",
    );
  },
);

it("validates the address before requesting recovery", async () => {
  render(<ResendVerification />);
  fireEvent.change(screen.getByLabelText("Email"), {
    target: { value: "invalid" },
  });
  fireEvent.click(
    screen.getByRole("button", { name: "Resend verification email" }),
  );
  expect(await screen.findByText("Invalid email address")).toBeVisible();
  expect(post).not.toHaveBeenCalled();
});

it("accepts keyboard form submission when an address is requested", async () => {
  post.mockResolvedValue({ message: "accepted" });
  render(<ResendVerification />);
  fireEvent.change(screen.getByLabelText("Email"), {
    target: { value: "person@example.test" },
  });
  fireEvent.submit(
    screen.getByRole("form", { name: "Resend verification email" }),
  );
  expect(await screen.findByRole("status")).toHaveTextContent(
    "Check your inbox",
  );
});
