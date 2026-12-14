import { act, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { CreditNotice } from "./credit-notice";

const open = vi.fn();
vi.mock("@/hooks/use-account-panel", () => ({ useAccountPanel: () => ({ open }) }));
vi.mock("@tanstack/react-router", () => ({ Link: ({ children, search }: { children: string; search: object }) =>
  <a href={`/assistant?${new URLSearchParams(search as Record<string, string>)}`}>{children}</a> }));

afterEach(() => {
  localStorage.clear();
  vi.useRealTimers();
});

const low = { level: "low", available: "1.25", own_key: false, valid_for_ms: 5000 } as const;

it("links to personal top-up and offers key setup only when enabled", () => {
  const { rerender } = render(<CreditNotice person="one" status={low} />);
  expect(screen.getByText("Your credits are running low (1.25 left)")).toBeVisible();
  expect(screen.queryByRole("link")).toBeNull();
  fireEvent.click(screen.getByText("Add credits"));
  expect(open).toHaveBeenCalledWith("billing", { panelTab: "billing", panelSection: "billing/topup" });
  rerender(<CreditNotice person="one" status={{ ...low, own_key: true, available: "0.000000000001" }} />);
  expect(screen.getByText(/<0.000001 left/)).toBeVisible();
  expect(screen.getByRole("link", { name: "Use your own model key" })).toHaveAttribute("href", "/assistant?agent=nyxbot&details=overview");
});

it("keeps a dismissal across turns until the level changes, scoped to the person", () => {
  const { rerender } = render(<CreditNotice person="one" status={low} />);
  fireEvent.click(screen.getByLabelText("Dismiss"));
  rerender(<CreditNotice person="one" status={{ ...low, available: "1" }} />);
  expect(screen.queryByRole("status")).toBeNull();
  rerender(<CreditNotice person="two" status={low} />);
  expect(screen.getByRole("status")).toBeVisible();
  rerender(<CreditNotice person="one" status={{ ...low, level: "exhausted", available: null }} />);
  expect(screen.getByText("You're out of credits")).toBeVisible();
  rerender(<CreditNotice person="one" status={low} />);
  expect(screen.getByRole("status")).toBeVisible();
});

it("expires after a day and hides sufficient or unavailable observations", () => {
  vi.useFakeTimers();
  const { rerender } = render(<CreditNotice person="one" status={low} />);
  fireEvent.click(screen.getByLabelText("Dismiss"));
  rerender(<CreditNotice person="one" status={null} />);
  rerender(<CreditNotice person="one" status={low} />);
  expect(screen.queryByRole("status")).toBeNull();
  act(() => vi.advanceTimersByTime(86_400_000));
  expect(screen.getByRole("status")).toBeVisible();
  rerender(<CreditNotice person="one" status={{ ...low, level: "sufficient" }} />);
  expect(screen.queryByRole("status")).toBeNull();
  rerender(<CreditNotice person="one" status={{ ...low, level: null }} />);
  expect(screen.queryByRole("status")).toBeNull();
});
