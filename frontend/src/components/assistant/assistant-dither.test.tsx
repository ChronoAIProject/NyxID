import { cleanup, render } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { DITHER_CELL } from "@/lib/ordered-dither";
import { PageDither } from "./assistant-dither";
import { HOME_DITHER, ORBIT_SECONDS, PAGE_DITHER, ditherInks, ditherWeights, orbit, type DitherField, type QuietArea } from "./dither-field";

afterEach(() => { cleanup(); vi.restoreAllMocks(); });

function field(of: DitherField, width: number, height: number, seconds: number, areas: readonly QuietArea[] = []) {
  const cells = new Uint8Array(width * height);
  ditherInks(of, cells, ditherWeights(width, height, areas, { x: 20, y: 20 }), width, height, seconds);
  return cells;
}
/** The average opacity the picture adds to a page. */
const strength = (of: DitherField, cells: Uint8Array) => cells.reduce((sum, ink) => sum + (ink ? of.inks[ink - 1]! : 0), 0) / cells.length;

describe("the field", () => {
  it("circles Home's main glow around the page, one turn in ORBIT_SECONDS, while the cells stay put", () => {
    const quarter = ORBIT_SECONDS / 4;
    const corners = [0, 1, 2, 3].map((turn) => orbit(turn * quarter));
    // Clockwise from the top right.
    expect(corners.map(({ u, v }) => [u > 0.5 ? "right" : "left", v > 0.5 ? "bottom" : "top"].join(" ")))
      .toEqual(["right top", "right bottom", "left bottom", "left top"]);
    expect(orbit(ORBIT_SECONDS).u).toBeCloseTo(orbit(0).u);
    expect(orbit(ORBIT_SECONDS).v).toBeCloseTo(orbit(0).v);
    // The corner the glow stands in is inkier than when it stands opposite.
    const [width, height] = [400, 283];
    const inTopRight = (seconds: number) => {
      const cells = field(HOME_DITHER, width, height, seconds);
      let inked = 0;
      for (let y = 0; y < height / 3; y++) for (let x = Math.ceil(width * 0.7); x < width; x++) inked += cells[y * width + x]!;
      return inked;
    };
    expect(inTopRight(0)).toBeGreaterThan(inTopRight(2 * quarter) * 2);
  });

  it("is simpler and quieter on other pages, from a phone to a wide window, all through its drift", () => {
    expect(PAGE_DITHER.glows.length).toBeLessThan(HOME_DITHER.glows.length);
    expect(PAGE_DITHER.inks).toHaveLength(1);
    expect(PAGE_DITHER.inks[0]).toBeLessThan(HOME_DITHER.inks[0]!);
    for (const [width, height] of [[107, 230], [400, 283], [560, 320]] as const) for (const seconds of [0, 7, 15, 40]) {
      const page = field(PAGE_DITHER, width, height, seconds);
      expect(strength(PAGE_DITHER, page)).toBeLessThan(strength(HOME_DITHER, field(HOME_DITHER, width, height, seconds)) / 2);
      // Still there: a clear glow on both sides, and few dots in the middle.
      const share = (left: number, right: number, top: number, bottom: number) => {
        let inked = 0;
        for (let y = top; y < bottom; y++) for (let x = left; x < right; x++) if (page[y * width + x]) inked++;
        return inked / ((right - left) * (bottom - top));
      };
      const tenth = Math.round(width / 10), half = Math.round(height / 2);
      expect(share(width - tenth, width, 0, half)).toBeGreaterThan(0.25);
      expect(share(0, tenth, half, height)).toBeGreaterThan(0.2);
      expect(share(Math.round(width * 0.35), Math.round(width * 0.65), 0, height)).toBeLessThan(0.12);
    }
  });
});

describe("the page's picture", () => {
  const putImageData = vi.fn();
  let pending: FrameRequestCallback | undefined;
  let clock = 0;

  function show() {
    putImageData.mockClear();
    pending = undefined;
    clock = performance.now();
    vi.spyOn(HTMLElement.prototype, "clientWidth", "get").mockReturnValue(120);
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(90);
    vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue({
      createImageData: (width: number, height: number) => ({ data: new Uint8ClampedArray(width * height * 4) }), putImageData, fillRect: vi.fn(),
    } as never);
    vi.spyOn(window, "requestAnimationFrame").mockImplementation((callback) => { pending = callback; return 1; });
    return render(<div><PageDither /></div>).container.querySelector<HTMLCanvasElement>("canvas[data-page-dither]")!;
  }
  /** Runs `count` animation frames, 50ms apart, and counts how often the picture is redrawn. */
  function redraws(count: number) {
    putImageData.mockClear();
    for (let frame = 0; frame < count; frame++) {
      const run = pending;
      pending = undefined;
      clock += 50;
      run?.(clock);
    }
    return putImageData.mock.calls.length;
  }

  it("covers its parent, inert, and leaves with forced colours", () => {
    const art = show();
    expect(putImageData).toHaveBeenCalledTimes(1);
    expect(art).toHaveAttribute("aria-hidden", "true");
    expect(art).toHaveClass("pointer-events-none", "absolute", "-z-1", "dark:opacity-60", "forced-colors:hidden");
    expect(art.width * DITHER_CELL).toBeGreaterThanOrEqual(120);
    expect(art.height * DITHER_CELL).toBeGreaterThanOrEqual(90);
  });

  it("drifts at half Home's pace", () => {
    show();
    // 50ms frames: every fourth one is due.
    expect(redraws(16)).toBe(4);
  });

  it("rests while the tab is hidden and goes on when it shows", () => {
    show();
    const hidden = vi.spyOn(document, "hidden", "get").mockReturnValue(true);
    redraws(4);
    expect(redraws(8)).toBe(0);
    hidden.mockReturnValue(false);
    document.dispatchEvent(new Event("visibilitychange"));
    expect(redraws(8)).toBeGreaterThan(0);
  });

  it("holds one still frame with reduced motion, from Settings or the system", () => {
    document.documentElement.classList.add("motion-reduce");
    try {
      show();
      expect(putImageData).toHaveBeenCalledTimes(1);
      expect(redraws(8)).toBe(0);
    } finally {
      document.documentElement.classList.remove("motion-reduce");
    }
    cleanup();
    vi.spyOn(window, "matchMedia").mockImplementation((query) => ({
      matches: query === "(prefers-reduced-motion: reduce)", media: query, addEventListener: vi.fn(), removeEventListener: vi.fn(),
    }) as never);
    show();
    expect(putImageData).toHaveBeenCalledTimes(1);
    expect(redraws(8)).toBe(0);
  });
});
