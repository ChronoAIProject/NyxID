import { render, screen } from "@testing-library/react";
import { expect, it } from "vitest";
import { ComposerSurface } from "./composer-surface";
import { ASSISTANT_CONTACT_SHADOW } from "./ui/surfaces";

it("draws the same violet focus edge and glow wherever a message is written", () => {
  render(<ComposerSurface data-testid="frame"><textarea aria-label="Message" /></ComposerSurface>);
  const frame = screen.getByTestId("frame");
  expect(frame).toHaveAttribute("data-composer-frame");
  const focus = [...frame.classList].filter((name) => name.includes("focus-within:"));
  // Not limited to Home's column: docked chats, crews and workspaces glow too.
  expect(focus.filter((name) => name.includes("data-composer-inline"))).toEqual([]);
  for (const [theme, blooms] of [["", ["24px"]], ["dark:", ["16px", "36px"]]] as const) {
    expect(focus.some((name) => name.startsWith(`${theme}focus-within:border-[color-mix(in_srgb,var(--color-violet)`))).toBe(true);
    const shadow = focus.find((name) => name.startsWith(`${theme}focus-within:shadow-[`))!;
    for (const bloom of blooms) expect(shadow).toContain(`0_0_${bloom}_color-mix(in_srgb,var(--color-violet)`);
  }
  // At night the box's own dark shadow lies under the bloom, not over it.
  const night = focus.find((name) => name.startsWith("dark:focus-within:shadow-["))!;
  expect(night.indexOf("rgba(0,0,0,0.9)")).toBeGreaterThan(night.lastIndexOf("--color-violet"));
  expect(focus).toContain("forced-colors:focus-within:outline-2");
});

it("rests on the shared contact shadow by day, and only adds the violet glow to it in focus", () => {
  render(<ComposerSurface data-testid="frame" />);
  const day = [...screen.getByTestId("frame").classList].filter((name) => /^(focus-within:)?shadow-\[/.test(name));
  const contact = ASSISTANT_CONTACT_SHADOW.slice("shadow-[".length, -1);
  const [, y, blur, alpha] = /^0_(\d+)px_(\d+)px_rgba\(23,23,26,([\d.]+)\)$/.exec(contact)!.map(Number);
  expect(alpha).toBeLessThanOrEqual(0.025);
  // It ends inside the 4px the row of chips leaves around them.
  expect(y! + blur!).toBeLessThan(4);
  expect(day).toHaveLength(2);
  expect(day[0]).toBe(ASSISTANT_CONTACT_SHADOW);
  expect(day[1]!.startsWith(`focus-within:shadow-[${contact},0_0_0_3px_color-mix(in_srgb,var(--color-violet)`)).toBe(true);
  expect(day[1]!.match(/rgba\(/g)).toHaveLength(1);
});
