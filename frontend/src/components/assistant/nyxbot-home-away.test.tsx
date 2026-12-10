import { cleanup, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, expect, it, vi } from "vitest";
import { AwayList } from "./nyxbot-home";
import { specialist } from "./nyxbot-home-test-fixture";

afterEach(cleanup);

it("shows the newest six and reveals the rest six at a time", async () => {
  const agents = Array.from({ length: 14 }, (_, index) => specialist(index + 1));
  render(<AwayList agents={agents} onOpenAgent={vi.fn()} onOpenConversation={vi.fn()} />);
  expect(screen.getAllByRole("listitem")).toHaveLength(6);
  expect(screen.getByText("reply 14")).toBeInTheDocument();
  expect(screen.queryByText("reply 8")).not.toBeInTheDocument();

  await userEvent.click(screen.getByRole("button", { name: "and 8 more" }));
  expect(screen.getAllByRole("listitem")).toHaveLength(12);
  await userEvent.click(screen.getByRole("button", { name: "and 2 more" }));
  expect(screen.getAllByRole("listitem")).toHaveLength(14);
  expect(screen.getByText("reply 1")).toBeInTheDocument();

  await userEvent.click(screen.getByRole("button", { name: "Show less" }));
  expect(screen.getAllByRole("listitem")).toHaveLength(6);
});

it("offers no toggle when everything fits", () => {
  render(<AwayList agents={[specialist(1), specialist(2)]} onOpenAgent={vi.fn()} onOpenConversation={vi.fn()} />);
  expect(screen.getAllByRole("listitem")).toHaveLength(2);
  expect(screen.queryByRole("button", { name: /^Show/ })).not.toBeInTheDocument();
});
