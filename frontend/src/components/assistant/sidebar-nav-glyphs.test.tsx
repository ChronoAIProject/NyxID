import { cleanup, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, expect, it, vi } from "vitest";
import { useThemeStore } from "@/stores/theme-store";
import { HomeGlyph, AutomationsGlyph, MachinesGlyph, PluginsGlyph, ApprovalsGlyph, SearchGlyph, PanelGlyph } from "./sidebar-nav-glyphs";

afterEach(() => {
  cleanup();
  useThemeStore.setState({ motion: "system" });
});

const workspaceGlyphs = [HomeGlyph, AutomationsGlyph, MachinesGlyph, PluginsGlyph, ApprovalsGlyph];

// DESIGN.md "Assistant sidebar": workspace icons hold still; navigation and
// keyboard activation must continue to work under every display-motion setting.
it.each(workspaceGlyphs.flatMap(Glyph => ["system", "reduce"].map(motion => ({ Glyph, motion }))))(
  "$Glyph.name stays decorative and still during pointer and keyboard navigation (motion=$motion)",
  async ({ Glyph, motion }) => {
    useThemeStore.setState({ motion: motion as "system" | "reduce" });
    const open = vi.fn();
    const user = userEvent.setup();
    const { container } = render(<button onClick={open}><Glyph />Open workspace</button>);
    const button = screen.getByRole("button", { name: "Open workspace" });
    const svg = container.querySelector("svg")!;
    expect(svg).toHaveAttribute("aria-hidden", "true");
    expect(svg).toHaveAttribute("focusable", "false");
    const resting = svg.outerHTML;
    await user.hover(button);
    await user.tab();
    await user.click(button);
    await user.keyboard("{Enter} ");
    expect(open).toHaveBeenCalledTimes(3);
    expect(svg.outerHTML).toBe(resting);
    expect(svg.querySelector("animate, animateTransform")).toBeNull();
    expect(svg).not.toHaveAttribute("data-playing");
  },
);

it.each([SearchGlyph, PanelGlyph])("$name header glyph keeps its decorative semantics", Glyph => {
  const { container } = render(<Glyph />);
  expect(container.querySelector("svg")).toHaveAttribute("aria-hidden", "true");
  expect(container.querySelector("svg")).toHaveAttribute("focusable", "false");
});
