import { BAYER } from "@/lib/ordered-dither";

/** A soft glow: centre and radii as shares of the page, strength, and drift speeds in radians a second. */
interface DitherGlow {
  readonly u: number;
  readonly v: number;
  readonly ru: number;
  readonly rv: number;
  readonly strength: number;
  readonly du: number;
  readonly dv: number;
  /** Circles the page (`orbit`) instead of drifting around its centre. */
  readonly orbits?: boolean;
}

/** One slow turn of Home's main glow. */
export const ORBIT_SECONDS = 110;

/** Where Home's main glow stands: clockwise around the page from its top right, as shares of the page. */
export function orbit(seconds: number): { readonly u: number; readonly v: number } {
  const angle = (seconds / ORBIT_SECONDS) * 2 * Math.PI - Math.PI / 4;
  return { u: 0.5 + 0.42 * Math.cos(angle), v: 0.5 + 0.4 * Math.sin(angle) };
}

/** A page's picture: its inks, the tone everywhere and what that gains towards the bottom, and its glows. */
export interface DitherField {
  /** One violet at one or two quiet strengths, so one token serves both themes. */
  readonly inks: readonly number[];
  readonly base: number;
  readonly rise: number;
  readonly glows: readonly DitherGlow[];
}

/*
 * The first ink of both pictures runs behind text: any stronger by day, the
 * faintest text on it falls below 4.5:1.
 */

/** Home: a main glow that circles the page and two that rest at its edges, in two inks. */
export const HOME_DITHER: DitherField = {
  inks: [0.08, 0.17],
  base: 0.16,
  rise: 0.2,
  glows: [
    { u: 0.8, v: 0.22, ru: 0.3, rv: 0.36, strength: 0.8, du: 0.31, dv: 0.23, orbits: true },
    { u: 0.04, v: 0.7, ru: 0.28, rv: 0.4, strength: 0.6, du: 0.22, dv: 0.29 },
    { u: 0.6, v: 1.04, ru: 0.46, rv: 0.3, strength: 0.65, du: 0.19, dv: 0.26 },
  ],
};

/** Every other page: two smaller glows on the side edges in one faint ink, and few dots between them. */
export const PAGE_DITHER: DitherField = {
  inks: [0.07],
  base: 0.04,
  rise: 0.06,
  glows: [
    { u: 1, v: 0.14, ru: 0.2, rv: 0.42, strength: 0.6, du: 0.31, dv: 0.23 },
    { u: 0, v: 0.9, ru: 0.2, rv: 0.4, strength: 0.5, du: 0.22, dv: 0.29 },
  ],
};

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

/**
 * How strongly each cell shows the field: `QUIET` on the text and controls,
 * rising smoothly to 1 across the free space around them. Without areas the
 * whole page shows it in full.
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
 * Fills `cells` with the ink of every cell (0 none, then the field's inks from 1),
 * `seconds` in. The glows drift a few percent of the page over 20 to 33
 * seconds. Each glow is a product of a row and a column term, so a frame costs
 * a few multiplications per cell however large the page is.
 */
export function ditherInks({ inks, base, rise, glows }: DitherField, cells: Uint8Array, weights: Float32Array, width: number, height: number, seconds: number): void {
  const main = orbit(seconds);
  const across = glows.map((glow) => {
    const centre = glow.orbits ? main.u : glow.u + 0.05 * Math.sin(seconds * glow.du);
    const strength = glow.strength * (1 + 0.12 * Math.sin(seconds * glow.dv + 1));
    return Float32Array.from({ length: width }, (_, x) =>
      strength * Math.exp(-2 * (((x + 0.5) / width - centre) / glow.ru) ** 2));
  });
  const down = glows.map((glow) => {
    const centre = glow.orbits ? main.v : glow.v + 0.05 * Math.sin(seconds * glow.dv);
    return Float32Array.from({ length: height }, (_, y) =>
      Math.exp(-2 * (((y + 0.5) / height - centre) / glow.rv) ** 2));
  });
  for (let y = 0; y < height; y++) {
    const v = (y + 0.5) / height;
    const floor = base + rise * v * v;
    const reach = down.map((rows) => rows[y]!);
    const row = y * width;
    const thresholds = (y & 7) * 8;
    for (let x = 0; x < width; x++) {
      let light = floor;
      for (let glow = 0; glow < reach.length; glow++) light += across[glow]![x]! * reach[glow]!;
      const tone = weights[row + x]! * light;
      const low = tone | 0;
      cells[row + x] = Math.min(inks.length, low + (tone - low > BAYER[thresholds + (x & 7)]! ? 1 : 0));
    }
  }
}
