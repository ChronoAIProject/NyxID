import { render, screen } from "@testing-library/react";
import { expect, it } from "vitest";
import { ComposerSurface } from "./composer-surface";

it("draws the same violet focus edge and glow wherever a message is written", () => {
  render(<ComposerSurface data-testid="frame"><textarea aria-label="Message" /></ComposerSurface>);
  const frame = screen.getByTestId("frame");
  expect(frame).toHaveAttribute("data-composer-frame");
  const focus = [...frame.classList].filter((name) => name.includes("focus-within:"));
  // Not limited to Home's column: docked chats, crews and workspaces glow too.
  expect(focus.filter((name) => name.includes("data-composer-inline"))).toEqual([]);
  for (const theme of ["", "dark:"]) {
    expect(focus.some((name) => name.startsWith(`${theme}focus-within:border-[color-mix(in_srgb,var(--color-violet)`))).toBe(true);
    expect(focus.some((name) => name.startsWith(`${theme}focus-within:shadow-[`) && name.includes("0_0_24px_color-mix(in_srgb,var(--color-violet)"))).toBe(true);
  }
  expect(focus).toContain("forced-colors:focus-within:outline-2");
});

it("keeps the day shadow faint, at rest and focused", () => {
  render(<ComposerSurface data-testid="frame" />);
  const day = [...screen.getByTestId("frame").classList].filter((name) => /^(focus-within:)?shadow-\[/.test(name));
  expect(day).toHaveLength(2);
  for (const shadow of day) {
    const greys = [...shadow.matchAll(/rgba\(23,23,26,([\d.]+)\)/g)].map((match) => Number(match[1]));
    expect(greys).toHaveLength(2);
    expect(Math.max(...greys)).toBeLessThanOrEqual(0.12);
  }
});
