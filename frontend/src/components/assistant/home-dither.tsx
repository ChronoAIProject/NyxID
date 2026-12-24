import { useEffect, useRef } from "react";
import { useResolvedTheme } from "@/hooks/use-theme";
import { BAYER, DITHER_CELL } from "@/lib/ordered-dither";

/** The two inks are one violet at two strengths, so one token serves both themes. */
const INK_ALPHA = [0.3, 0.85] as const;

/** Space kept between the text and the picture. */
const GAP = 24;
/** Beside the greeting when at least this much is free there, otherwise a small spot beside the date. */
const BESIDE_GREETING = { min: 200, max: 420 } as const;
const BESIDE_DATE = { min: 60, max: 180 } as const;

/** A soft ellipse: 1 at its centre and 0 from its edge outwards. */
function glow(u: number, v: number, cu: number, cv: number, ru: number, rv: number): number {
  const distance = ((u - cu) / ru) ** 2 + ((v - cv) / rv) ** 2;
  return distance >= 1 ? 0 : (1 - distance) ** 2;
}

/**
 * How much ink (0 none, 1 and 2 the two inks) belongs at a point of the
 * picture, from 0 to 1 each way. Both ellipses end a cell inside the picture,
 * so every edge fades to nothing.
 */
function tone(u: number, v: number, strength: number): number {
  return strength * glow(u, v, 0.6, 0.5, 0.36, 0.46) + 0.7 * glow(u, v, 0.38, 0.6, 0.35, 0.36);
}

/**
 * The violet dither beside Home's greeting (DESIGN.md "Assistant Home"): the
 * sign-in picture's cells and matrix as one still image. The canvas covers only
 * the space the header's text leaves free, so it never runs behind the text. It
 * is drawn once, and again only when that space or the theme changes.
 */
export function HomeDither() {
  const canvasRef = useRef<HTMLCanvasElement>(null);
  const theme = useResolvedTheme();

  useEffect(() => {
    const canvas = canvasRef.current;
    const header = canvas?.parentElement;
    if (!canvas || !header) return;
    const [date, ...rest] = [...header.children].filter((child): child is HTMLElement => child instanceof HTMLElement && child !== canvas);
    if (!date) return;
    const text = [date, ...rest];

    function draw() {
      const ctx = canvas!.getContext("2d");
      if (!ctx) return;
      const free = (blocks: readonly HTMLElement[]) =>
        header!.clientWidth - GAP - Math.max(...blocks.map((block) => block.offsetLeft + block.offsetWidth));
      const beside = free(text) >= BESIDE_GREETING.min;
      const limits = beside ? BESIDE_GREETING : BESIDE_DATE;
      const room = free(beside ? text : [date!]);
      const bottom = beside ? header!.clientHeight : date!.offsetTop + date!.offsetHeight;
      const width = room < limits.min ? 0 : Math.floor(Math.min(room, limits.max) / DITHER_CELL);
      const height = Math.floor((bottom - canvas!.offsetTop) / DITHER_CELL);
      canvas!.width = width;
      canvas!.height = height;
      canvas!.style.width = `${width * DITHER_CELL}px`;
      canvas!.style.height = `${height * DITHER_CELL}px`;
      ctx.fillStyle = getComputedStyle(canvas!).color;
      const strength = beside ? 1.75 : 1.3;
      for (let y = 0; y < height; y++) {
        for (let x = 0; x < width; x++) {
          const value = tone((x + 0.5) / width, (y + 0.5) / height, strength);
          const low = Math.floor(value);
          const ink = Math.min(2, low + (value - low > BAYER[(y & 7) * 8 + (x & 7)]! ? 1 : 0));
          if (!ink) continue;
          ctx.globalAlpha = INK_ALPHA[ink - 1]!;
          ctx.fillRect(x, y, 1, 1);
        }
      }
    }

    draw();
    if (typeof ResizeObserver === "undefined") return;
    const resize = new ResizeObserver(draw);
    // The text blocks hug their text, so a new greeting, name or language resizes them.
    for (const element of [header, ...text]) resize.observe(element);
    return () => resize.disconnect();
  }, [theme]);

  return (
    <canvas
      ref={canvasRef}
      aria-hidden="true"
      data-home-dither=""
      className="pointer-events-none absolute -top-[34px] right-0 -z-10 text-violet [image-rendering:pixelated] forced-colors:hidden"
    />
  );
}
