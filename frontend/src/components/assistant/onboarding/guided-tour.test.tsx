import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { GuidedTour } from "./guided-tour";

const steps = [
  { target: "composer", title: "Ask NyxBot anything", body: "Type a request." },
  { target: "missing", title: "Not on screen", body: "Skipped." },
  { target: "approvals", title: "Approvals", body: "Decisions wait here." },
];

beforeEach(() => {
  // jsdom has no layout; give the targets a box.
  vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockReturnValue({
    x: 10, y: 10, top: 10, left: 10, right: 110, bottom: 50, width: 100, height: 40, toJSON: () => ({}),
  } as DOMRect);
  globalThis.ResizeObserver ??= class {
    observe() {}
    disconnect() {}
    unobserve() {}
  } as unknown as typeof ResizeObserver;
  Element.prototype.scrollIntoView ??= () => undefined;
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

it("walks the on-screen targets and skips ones that are not there", async () => {
  const user = userEvent.setup();
  const onClose = vi.fn();
  const screenTargets = (
    <>
      <div data-tour="composer">composer</div>
      <a data-tour="approvals" href="/assistant/approvals">Approvals</a>
    </>
  );
  // The tour opens over a screen that is already rendered.
  const { rerender } = render(screenTargets);
  rerender(<>{screenTargets}<GuidedTour steps={steps} onClose={onClose} /></>);
  expect(screen.getByRole("dialog", { name: "Ask NyxBot anything" })).toBeTruthy();
  expect(screen.getByText("1 of 2")).toBeTruthy();
  await user.click(screen.getByRole("button", { name: "Next" }));
  expect(screen.getByRole("dialog", { name: "Approvals" })).toBeTruthy();
  expect(screen.queryByText("Not on screen")).toBeNull();
  await user.click(screen.getByRole("button", { name: "Done" }));
  expect(onClose).toHaveBeenCalledTimes(1);
});

it("Escape ends the tour", async () => {
  const user = userEvent.setup();
  const onClose = vi.fn();
  const target = <div data-tour="composer">composer</div>;
  const { rerender } = render(target);
  rerender(<>{target}<GuidedTour steps={steps} onClose={onClose} /></>);
  await user.keyboard("{Escape}");
  expect(onClose).toHaveBeenCalledTimes(1);
});

it("arrow keys typed into a field do not move the tour", async () => {
  const user = userEvent.setup();
  const targets = (
    <>
      <input aria-label="Field" />
      <div data-tour="composer">composer</div>
      <a data-tour="approvals" href="/assistant/approvals">Approvals</a>
    </>
  );
  const { rerender } = render(targets);
  rerender(<>{targets}<GuidedTour steps={steps} onClose={vi.fn()} /></>);
  screen.getByRole("textbox", { name: "Field" }).focus();
  await user.keyboard("{ArrowRight}");
  expect(screen.getByRole("dialog", { name: "Ask NyxBot anything" })).toBeTruthy();
});

it("shows narrow-screen users where to find agents and workspace tools", async () => {
  const targets = <><div data-tour="composer" /><button data-tour="workspace-menu">Open chats</button></>;
  const view = render(targets);
  view.rerender(<>{targets}<GuidedTour onClose={vi.fn()} /></>);
  await userEvent.click(screen.getByRole("button", { name: "Next" }));
  expect(screen.getByRole("dialog", { name: "Your workspace" })).toHaveTextContent("Open this menu to find your agents, chats, approvals and automations.");
  expect(screen.getByRole("button", { name: "Done" })).toBeVisible();
});

it("repositions the active sidebar step when resizing hides its target", async () => {
  let narrow = false;
  const box = (left: number, width: number) => DOMRect.fromRect({ x: left, y: 10, width, height: 40 });
  vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (this: HTMLElement) {
    if (this.dataset.tour === "sidebar") return box(250, narrow ? 0 : 100);
    if (this.dataset.tour === "workspace-menu") return box(310, narrow ? 40 : 0);
    return box(20, 100);
  });
  vi.spyOn(HTMLElement.prototype, "offsetWidth", "get").mockReturnValue(300);
  vi.spyOn(window, "innerWidth", "get").mockImplementation(() => narrow ? 390 : 1512);
  const targets = <><div data-tour="composer" /><aside data-tour="sidebar" /><button data-tour="workspace-menu">Open chats</button></>;
  const view = render(targets);
  const close = vi.fn();
  view.rerender(<>{targets}<GuidedTour onClose={close} /></>);
  await userEvent.click(screen.getByRole("button", { name: "Next" }));
  const dialog = screen.getByRole("dialog", { name: "Your workspace" });
  await waitFor(() => expect(parseFloat(dialog.style.left)).toBeGreaterThan(300));
  narrow = true;
  fireEvent(window, new Event("resize"));
  await waitFor(() => {
    expect(parseFloat(dialog.style.left)).toBeGreaterThanOrEqual(0);
    expect(parseFloat(dialog.style.left) + dialog.offsetWidth).toBeLessThanOrEqual(390);
  });
  await userEvent.click(screen.getByRole("button", { name: "Done" }));
  expect(close).toHaveBeenCalledOnce();
});
