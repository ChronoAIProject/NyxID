/*
 * The ordered dither shared by the sign-in picture and the assistant's pages
 * (DESIGN.md "Sign-in pages", "Assistant shell"): square cells whose tone an 8x8
 * Bayer matrix rounds to one of a few inks.
 */

/** One dither cell, in CSS pixels. */
export const DITHER_CELL = 3;

/** Thresholds from 0 to 1; the cell at (x, y) reads `BAYER[(y & 7) * 8 + (x & 7)]`. */
export const BAYER: readonly number[] = [
  0, 32, 8, 40, 2, 34, 10, 42, 48, 16, 56, 24, 50, 18, 58, 26, 12, 44, 4, 36, 14, 46, 6, 38, 60, 28, 52, 20,
  62, 30, 54, 22, 3, 35, 11, 43, 1, 33, 9, 41, 51, 19, 59, 27, 49, 17, 57, 25, 15, 47, 7, 39, 13, 45, 5, 37,
  63, 31, 55, 23, 61, 29, 53, 21,
].map((value) => (value + 0.5) / 64);
