import { BAYER } from "@/lib/ordered-dither";

/** The two inks are one violet at two quiet strengths, so one token serves both themes. */
export const HOME_DITHER_INKS = [0.11, 0.26] as const;

/** How much of the field shows behind text: a faint first ink only. */
const QUIET = 0.08;

/** A block of text or controls, in cells. */
export interface QuietArea {
  readonly left: number;
  readonly top: number;
  readonly right: number;
  readonly bottom: number;
}

/** Cells over which the field rises from quiet to full, across and down. */
export interface QuietFeather {
  readonly x: number;
  readonly y: number;
}

/** Three soft glows: centre and radii as shares of the page, strength, and drift speeds in radians a second. */
const GLOWS = [
  { u: 0.94, v: 0.22, ru: 0.3, rv: 0.36, strength: 0.95, du: 0.31, dv: 0.23 },
  { u: 0.04, v: 0.7, ru: 0.28, rv: 0.4, strength: 0.8, du: 0.22, dv: 0.29 },
  { u: 0.6, v: 1.04, ru: 0.46, rv: 0.3, strength: 0.9, du: 0.19, dv: 0.26 },
] as const;

/**
 * How strongly each cell shows the field: `QUIET` on the text and controls,
 * rising smoothly to 1 across the free space around them.
 */
export function ditherWeights(width: number, height: number, areas: readonly QuietArea[], feather: QuietFeather): Float32Array {
  const weights = new Float32Array(width * height);
  for (let y = 0; y < height; y++) {
    for (let x = 0; x < width; x++) {
      let nearest = 1;
      for (const area of areas) {
        const dx = Math.max(area.left - x, 0, x + 1 - area.right) / feather.x;
        const dy = Math.max(area.top - y, 0, y + 1 - area.bottom) / feather.y;
        nearest = Math.min(nearest, dx * dx + dy * dy);
      }
      const distance = Math.sqrt(nearest);
      weights[y * width + x] = QUIET + (1 - QUIET) * distance * distance * (3 - 2 * distance);
    }
  }
  return weights;
}

/**
 * Fills `cells` with the ink of every cell (0 none, 1 and 2 the two inks),
 * `seconds` in. The glows drift a few percent of the page over 20 to 33
 * seconds. Each glow is a product of a row and a column term, so a frame costs
 * a few multiplications per cell however large the page is.
 */
export function ditherInks(cells: Uint8Array, weights: Float32Array, width: number, height: number, seconds: number): void {
  const across = GLOWS.map((glow) => {
    const centre = glow.u + 0.05 * Math.sin(seconds * glow.du);
    const strength = glow.strength * (1 + 0.12 * Math.sin(seconds * glow.dv + 1));
    return Float32Array.from({ length: width }, (_, x) =>
      strength * Math.exp(-2 * (((x + 0.5) / width - centre) / glow.ru) ** 2));
  });
  const down = GLOWS.map((glow) => {
    const centre = glow.v + 0.05 * Math.sin(seconds * glow.dv);
    return Float32Array.from({ length: height }, (_, y) =>
      Math.exp(-2 * (((y + 0.5) / height - centre) / glow.rv) ** 2));
  });
  const [ax, bx, cx] = across as [Float32Array, Float32Array, Float32Array];
  for (let y = 0; y < height; y++) {
    const v = (y + 0.5) / height;
    const base = 0.2 + 0.25 * v * v;
    const ay = down[0]![y]!, by = down[1]![y]!, cy = down[2]![y]!;
    const row = y * width;
    const thresholds = (y & 7) * 8;
    for (let x = 0; x < width; x++) {
      const tone = weights[row + x]! * (base + ax[x]! * ay + bx[x]! * by + cx[x]! * cy);
      const low = tone | 0;
      cells[row + x] = Math.min(2, low + (tone - low > BAYER[thresholds + (x & 7)]! ? 1 : 0));
    }
  }
}
