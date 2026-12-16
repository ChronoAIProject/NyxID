import {
  act,
  fireEvent,
  render,
  screen,
  waitFor,
} from "@testing-library/react";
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

it("uses the current recipient after a same-user email refresh", async () => {
  post.mockResolvedValue({ message: "accepted" });
  const view = render(<ResendVerification email="before@example.test" />);
  view.rerender(<ResendVerification email="after@example.test" />);
  fireEvent.click(
    screen.getByRole("button", { name: "Resend verification email" }),
  );
  await waitFor(() => expect(post).toHaveBeenCalledTimes(1));
  expect(post).toHaveBeenCalledWith("/auth/resend-verification", {
    email: "after@example.test",
    from_mobile: false,
  });
});

it("clears completed feedback when the fixed recipient changes", async () => {
  post.mockResolvedValue({ message: "accepted" });
  const view = render(<ResendVerification email="before@example.test" />);
  fireEvent.click(
    screen.getByRole("button", { name: "Resend verification email" }),
  );
  await screen.findByRole("status");
  view.rerender(<ResendVerification email="after@example.test" />);
  expect(screen.queryByRole("status")).toBeNull();
});

it.each([false, true])(
  "ignores a late response for the old fixed recipient (error: %s)",
  async (failed) => {
    let finish!: () => void;
    post.mockReturnValueOnce(
      new Promise<void>((resolve, reject) => {
        finish = () =>
          failed
            ? reject(
                new ApiError(429, {
                  error: "rate_limited",
                  error_code: 1005,
                  message: "Please wait",
                }),
              )
            : resolve();
      }),
    );
    const view = render(<ResendVerification email="before@example.test" />);
    fireEvent.click(
      screen.getByRole("button", { name: "Resend verification email" }),
    );
    await waitFor(() => expect(post).toHaveBeenCalledTimes(1));
    view.rerender(<ResendVerification email="after@example.test" />);
    await act(async () => finish());
    await waitFor(() =>
      expect(
        screen.getByRole("button", {
          name: "Resend verification email",
        }),
      ).not.toBeDisabled(),
    );
    expect(screen.queryByRole("status")).toBeNull();
    expect(screen.queryByRole("alert")).toBeNull();
    post.mockResolvedValue({ message: "accepted" });
    fireEvent.click(
      screen.getByRole("button", { name: "Resend verification email" }),
    );
    await screen.findByRole("status");
    expect(post).toHaveBeenLastCalledWith("/auth/resend-verification", {
      email: "after@example.test",
      from_mobile: false,
    });
  },
);

it.each([false, true])(
  "editable recovery hides feedback after the recipient changes (error: %s)",
  async (failed) => {
    let finish!: () => void;
    post.mockReturnValueOnce(
      new Promise<void>((resolve, reject) => {
        finish = () =>
          failed
            ? reject(
                new ApiError(429, {
                  error: "rate_limited",
                  error_code: 1005,
                  message: "Please wait",
                }),
              )
            : resolve();
      }),
    );
    render(<ResendVerification />);
    fireEvent.change(screen.getByLabelText("Email"), {
      target: { value: "before@example.test" },
    });
    fireEvent.submit(screen.getByRole("form"));
    await waitFor(() => expect(post).toHaveBeenCalledTimes(1));
    fireEvent.change(screen.getByLabelText("Email"), {
      target: { value: "after@example.test" },
    });
    await act(async () => finish());
    expect(screen.queryByRole("status")).toBeNull();
    expect(screen.queryByRole("alert")).toBeNull();
    post.mockResolvedValue({ message: "accepted" });
    fireEvent.submit(screen.getByRole("form"));
    expect(await screen.findByRole("status")).toHaveTextContent(
      "Check your inbox",
    );
    expect(post).toHaveBeenLastCalledWith("/auth/resend-verification", {
      email: "after@example.test",
      from_mobile: false,
    });
    fireEvent.change(screen.getByLabelText("Email"), {
      target: { value: "third@example.test" },
    });
    expect(screen.queryByRole("status")).toBeNull();
  },
);

it.each([false, true])(
  "preserves pending recipient deduplication across A to B to A (error: %s)",
  async (failed) => {
    let finish!: () => void;
    post.mockReturnValueOnce(
      new Promise<void>((resolve, reject) => {
        finish = () =>
          failed
            ? reject(
                new ApiError(503, {
                  error: "unavailable",
                  error_code: 1005,
                  message: "Unavailable",
                }),
              )
            : resolve();
      }),
    );
    const view = render(<ResendVerification email="before@example.test" />);
    const press = () =>
      fireEvent.click(
        screen.getByRole("button", { name: "Resend verification email" }),
      );
    press();
    await waitFor(() => expect(post).toHaveBeenCalledTimes(1));
    view.rerender(<ResendVerification email="after@example.test" />);
    post.mockResolvedValue({ message: "accepted" });
    press();
    await screen.findByRole("status");
    expect(post).toHaveBeenCalledTimes(2);
    view.rerender(<ResendVerification email="before@example.test" />);
    await act(async () => press());
    expect(post).toHaveBeenCalledTimes(2);
    await act(async () => finish());
    expect(screen.queryByRole("status")).toBeNull();
    expect(screen.queryByRole("alert")).toBeNull();
    press();
    await screen.findByRole("status");
    expect(post).toHaveBeenCalledTimes(3);
  },
);
