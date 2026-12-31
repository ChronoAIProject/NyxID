import { fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { growFromTrigger } from "./menu-motion";

afterEach(() => vi.restoreAllMocks());

const at = (element: Element, x: number, y: number, width: number, height: number) =>
  vi.spyOn(element, "getBoundingClientRect").mockReturnValue(new DOMRect(x, y, width, height));

function show(open = "open") {
  render(
    <>
      <button type="button" aria-controls="radix-:r1:">Create</button>
      <div data-testid="place">
        <div id="radix-:r1:" data-state={open} data-testid="menu" onAnimationStart={growFromTrigger}><i data-testid="inside" /></div>
      </div>
    </>,
  );
  at(screen.getByRole("button"), 180, 700, 20, 20);
  return screen.getByTestId("menu");
}

it.each([
  ["below its trigger", 176, 716, "14px -6px"],
  ["above it, where a collision moved it", 176, 560, "14px 150px"],
  ["beside it", 196, 696, "-6px 14px"],
])("aims a menu %s at the middle of the trigger", (_name, x, y, origin) => {
  const menu = show();
  at(screen.getByTestId("place"), x, y, 200, 148);
  fireEvent.animationStart(menu);
  expect(menu.style.getPropertyValue("--menu-origin")).toBe(origin);
});

it("keeps that aim while closing and ignores animations inside the menu", () => {
  const menu = show("closed");
  fireEvent.animationStart(menu);
  fireEvent.animationStart(screen.getByTestId("inside"));
  expect(menu.style.getPropertyValue("--menu-origin")).toBe("");
});
