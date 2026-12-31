import { useEffect, useRef, type RefObject } from "react";
import { usePrefersStill } from "@/hooks/use-prefers-still";
import { useResolvedTheme } from "@/hooks/use-theme";
import { DITHER_CELL } from "@/lib/ordered-dither";
import { HOME_DITHER_INKS, ditherInks, ditherWeights, type QuietArea } from "./home-dither-field";

/** Space kept quiet around the text, and how far the field takes to rise past it, in CSS pixels. */
const CLEAR = 12;
const FEATHER = { min: 24, max: 160 } as const;
/** About 12 frames a second: enough for a slow drift, and little work. */
const FRAME_MS = 80;

const cells = (pixels: number) => Math.round(pixels / DITHER_CELL);
const feather = (room: number) => Math.max(1, cells(Math.min(FEATHER.max, Math.max(FEATHER.min, room))));

/**
 * Home's background (DESIGN.md "Assistant Home"): the sign-in picture's cells
 * and matrix over the whole slab, drifting slowly. It lies behind the scroller
 * and does not move with it. It stays faint behind the text and rises across
 * the free space to the slab's edges. It stops while the tab or the picture is
 * hidden, and reduced motion draws one still frame. At night the picture is
 * less than half as strong, so its dots stay under the glow.
 */
export function HomeDither({ scroller }: { readonly scroller: RefObject<HTMLElement | null> }) {
  const canvasRef = useRef<HTMLCanvasElement>(null);
  const theme = useResolvedTheme();
  const still = usePrefersStill();

  useEffect(() => {
    const canvas = canvasRef.current;
    const page = canvas?.parentElement;
    const scroll = scroller.current;
    const column = scroll?.firstElementChild;
    const header = column?.querySelector<HTMLElement>("header");
    const ctx = canvas?.getContext("2d");
    if (!canvas || !page || !scroll || !(column instanceof HTMLElement) || !header || !ctx) return;
    const text = [...header.children].filter((child): child is HTMLElement => child instanceof HTMLElement);
    const start = performance.now();
    let last = start;
    let frame = 0;
    let weights: Float32Array = new Float32Array();
    let inks = new Uint8Array();
    let image: ImageData | undefined;

    /** Covers the page, and finds the text to stay quiet behind. */
    function fit() {
      // Whole cells past the right and bottom edges; the page clips them.
      const width = Math.ceil(page!.clientWidth / DITHER_CELL);
      const height = Math.ceil(page!.clientHeight / DITHER_CELL);
      canvas!.width = width;
      canvas!.height = height;
      canvas!.style.width = `${width * DITHER_CELL}px`;
      canvas!.style.height = `${height * DITHER_CELL}px`;
      if (!width || !height) {
        image = undefined;
        return;
      }
      const origin = page!.getBoundingClientRect();
      const box = column!.getBoundingClientRect();
      const left = box.left - origin.left;
      const right = box.right - origin.left;
      const bottom = box.bottom - origin.top - (Number.parseFloat(getComputedStyle(column!).paddingBottom) || 0);
      const scrolls = scroll!.scrollHeight > scroll!.clientHeight + 1;
      const areas: QuietArea[] = scrolls
        // Text can pass anywhere in the column.
        ? [{ left: cells(left - CLEAR), right: cells(right + CLEAR), top: 0, bottom: height }]
        : (() => {
            const textRight = Math.max(...text.map((block) => block.getBoundingClientRect().right)) - origin.left;
            const under = header!.getBoundingClientRect().bottom - origin.top + CLEAR;
            return [
              { left: cells(left - CLEAR), right: cells(textRight + CLEAR), top: 0, bottom: cells(under) },
              { left: cells(left - CLEAR), right: cells(right + CLEAR), top: cells(under), bottom: cells(bottom + CLEAR) },
            ];
          })();
      weights = ditherWeights(width, height, areas, {
        x: feather(left),
        y: feather(page!.clientHeight - bottom),
      });
      inks = new Uint8Array(width * height);
      image = ctx!.createImageData(width, height);
    }

    function paint(now: number) {
      if (!image) return;
      const { width, height } = canvas!;
      ditherInks(inks, weights, width, height, (now - start) / 1000);
      for (let index = 0; index < inks.length; index++) {
        const ink = inks[index]!;
        image.data[index * 4 + 3] = ink ? HOME_DITHER_INKS[ink - 1]! * 255 : 0;
      }
      ctx!.putImageData(image, 0, 0);
      // Colours the cells just placed, with the theme's violet.
      ctx!.globalCompositeOperation = "source-in";
      ctx!.fillStyle = getComputedStyle(canvas!).color;
      ctx!.fillRect(0, 0, width, height);
    }

    function loop(now: number) {
      frame = 0;
      if (now - last >= FRAME_MS) {
        last = now;
        // Forced colours remove the picture, so nothing is left to draw.
        if (getComputedStyle(canvas!).display === "none") return;
        paint(now);
      }
      run();
    }
    function run() {
      if (!frame && !still && !document.hidden) frame = requestAnimationFrame(loop);
    }
    function redraw() {
      fit();
      paint(still ? start : last);
      run();
    }

    redraw();
    document.addEventListener("visibilitychange", run);
    const resize = typeof ResizeObserver === "undefined" ? null : new ResizeObserver(redraw);
    // The header's text hugs its words, so a new greeting, name or language resizes it.
    for (const element of [page, column, ...text]) resize?.observe(element);
    return () => {
      cancelAnimationFrame(frame);
      document.removeEventListener("visibilitychange", run);
      resize?.disconnect();
    };
  }, [scroller, theme, still]);

  return (
    <canvas
      ref={canvasRef}
      aria-hidden="true"
      data-home-dither=""
      className="pointer-events-none absolute top-0 left-0 -z-10 max-w-none text-violet [image-rendering:pixelated] dark:opacity-45 forced-colors:hidden"
    />
  );
}
