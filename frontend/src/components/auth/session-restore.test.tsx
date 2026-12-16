import { fireEvent, render, screen } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { SessionRestore } from "./session-restore";

vi.mock("@/i18n/use-ui-translation", () => ({
  translateUi: (phrase: string) => phrase,
}));

describe("SessionRestore", () => {
  it("announces loading as a status without offering retry", () => {
    render(<SessionRestore failed={false} retrying={false} onRetry={vi.fn()} />);

    expect(screen.getByRole("status")).toHaveTextContent("Loading NyxID…");
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Try again" })).not.toBeInTheDocument();
  });

  it("announces failed verification as an alert and retries on click", () => {
    const onRetry = vi.fn();
    render(<SessionRestore failed retrying={false} onRetry={onRetry} />);

    expect(screen.getByRole("alert")).toHaveTextContent("Your session cannot be verified right now.");
    expect(screen.queryByRole("status")).not.toBeInTheDocument();
    const retry = screen.getByRole("button", { name: "Try again" });
    expect(retry).toBeEnabled();
    fireEvent.click(retry);
    expect(onRetry).toHaveBeenCalledTimes(1);
  });

  it("disables retry while verification is already running", () => {
    const onRetry = vi.fn();
    render(<SessionRestore failed retrying onRetry={onRetry} />);

    expect(screen.getByRole("alert")).toHaveTextContent("Your session cannot be verified right now.");
    const retry = screen.getByRole("button", { name: "Try again" });
    expect(retry).toBeDisabled();
    fireEvent.click(retry);
    expect(onRetry).not.toHaveBeenCalled();
  });
});
