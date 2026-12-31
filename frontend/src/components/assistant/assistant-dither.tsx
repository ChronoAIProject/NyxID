import { memo, useEffect, useRef, type ComponentProps } from "react";
import { usePrefersStill } from "@/hooks/use-prefers-still";
import { useResolvedTheme } from "@/hooks/use-theme";
import { DITHER_CELL } from "@/lib/ordered-dither";
import { cn } from "@/lib/utils";
import { HOME_DITHER, PAGE_DITHER, ditherInks, ditherWeights, orbit, type DitherField, type QuietArea } from "./dither-field";

/** Space kept quiet around the text, and how far the field takes to rise past it, in CSS pixels. */
const CLEAR = 12;
const FEATHER = { min: 24, max: 160 } as const;
/** About 12 frames a second on Home: enough for a slow drift, and little work. Other pages take half. */
const HOME_FRAME_MS = 80;
const PAGE_FRAME_MS = 160;

const cells = (pixels: number) => Math.round(pixels / DITHER_CELL);
const feather = (room: number) => Math.max(1, cells(Math.min(FEATHER.max, Math.max(FEATHER.min, room))));

/** The elements whose size redraws a picture, and how strongly each of its cells shows the field. */
interface DitherPlan {
  readonly watch: readonly Element[];
  readonly weigh: (width: number, height: number) => Float32Array;
  /** Moves what drifts with the picture. */
  readonly drift?: (seconds: number) => void;
}

/**
 * The sign-in picture's cells and matrix over the whole parent element, which
 * clips them, drifting slowly behind its content. Pictures follow the window's
 * clock, so the next page goes on where this one was. They stop while the tab or
 * the picture is hidden, and reduced motion draws the clock's first frame. At
 * night the picture is weaker, so its dots stay under the glow.
 */
function DitherCanvas({ field, prepare, frameMs, className, ...props }: {
  readonly field: DitherField;
  /** Keep it stable: a new one starts the picture again. */
  readonly prepare: (page: HTMLElement) => DitherPlan | undefined;
  readonly frameMs: number;
} & ComponentProps<"canvas">) {
  const canvasRef = useRef<HTMLCanvasElement>(null);
  const theme = useResolvedTheme();
  const still = usePrefersStill();

  useEffect(() => {
    const canvas = canvasRef.current;
    const page = canvas?.parentElement;
    const plan = page ? prepare(page) : undefined;
    const ctx = canvas?.getContext("2d");
    if (!canvas || !page || !plan || !ctx) return;
    let last = performance.now();
    let frame = 0;
    let weights: Float32Array = new Float32Array();
    let inks = new Uint8Array();
    let image: ImageData | undefined;

    /** Covers the page. */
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
      weights = plan!.weigh(width, height);
      inks = new Uint8Array(width * height);
      image = ctx!.createImageData(width, height);
    }

    function paint(now: number) {
      if (!image) return;
      const { width, height } = canvas!;
      ditherInks(field, inks, weights, width, height, now / 1000);
      plan!.drift?.(now / 1000);
      for (let index = 0; index < inks.length; index++) {
        const ink = inks[index]!;
        image.data[index * 4 + 3] = ink ? field.inks[ink - 1]! * 255 : 0;
      }
      ctx!.putImageData(image, 0, 0);
      // Colours the cells just placed, with the theme's violet.
      ctx!.globalCompositeOperation = "source-in";
      ctx!.fillStyle = getComputedStyle(canvas!).color;
      ctx!.fillRect(0, 0, width, height);
    }

    function loop(now: number) {
      frame = 0;
      if (now - last >= frameMs) {
        last = now;
        // A page without size and forced colours leave nothing to draw.
        if (!image || getComputedStyle(canvas!).display === "none") return;
        paint(now);
      }
      run();
    }
    function run() {
      if (!frame && !still && !document.hidden) frame = requestAnimationFrame(loop);
    }
    function redraw() {
      fit();
      paint(still ? 0 : last);
      run();
    }

    redraw();
    document.addEventListener("visibilitychange", run);
    const resize = typeof ResizeObserver === "undefined" ? null : new ResizeObserver(redraw);
    for (const element of plan.watch) resize?.observe(element);
    return () => {
      cancelAnimationFrame(frame);
      document.removeEventListener("visibilitychange", run);
      resize?.disconnect();
    };
  }, [field, prepare, frameMs, theme, still]);

  return (
    <canvas
      {...props}
      ref={canvasRef}
      aria-hidden="true"
      className={cn("pointer-events-none absolute top-0 left-0 max-w-none text-violet [image-rendering:pixelated] dark:opacity-60 forced-colors:hidden", className)}
    />
  );
}

/** Puts the night's glow where the picture's main glow is. A percentage is of the element, which covers the page. */
const glowAt = (seconds: number) => {
  const { u, v } = orbit(seconds);
  return `translate(${((u - 0.5) * 100).toFixed(2)}%, ${((v - 0.5) * 100).toFixed(2)}%)`;
};
const REST = { transform: glowAt(0) };

/** Home's text column, which its picture stays quiet behind. */
function homePlan(page: HTMLElement): DitherPlan | undefined {
  const scroll = page.querySelector<HTMLElement>(":scope > [data-chat-transcript]");
  const column = scroll?.firstElementChild;
  const header = column?.querySelector<HTMLElement>("header");
  if (!scroll || !(column instanceof HTMLElement) || !header) return undefined;
  const text = [...header.children].filter((child): child is HTMLElement => child instanceof HTMLElement);
  const glow = page.querySelector<HTMLElement>(":scope > [data-home-glow]");

  /** Finds the text to stay quiet behind. */
  function weigh(width: number, height: number) {
    const origin = page.getBoundingClientRect();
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
    return ditherWeights(width, height, areas, { x: feather(left), y: feather(page.clientHeight - bottom) });
  }
  // The header's text hugs its words, so a new greeting, name or language resizes it.
  return { watch: [page, column, ...text], weigh, drift: (seconds) => { if (glow) glow.style.transform = glowAt(seconds); } };
}

/**
 * Home's background (DESIGN.md "Assistant Home"), over the whole slab. It lies
 * behind the scroller and does not move with it. It stays faint behind the text
 * and rises across the free space to the slab's edges. At night the slab's own
 * glow circles with it, in place of the one at rest on other pages.
 */
export function HomeDither() {
  return (
    <>
      <div data-home-glow="" aria-hidden="true" className="assistant-home-glow" style={REST} />
      <DitherCanvas field={HOME_DITHER} prepare={homePlan} frameMs={HOME_FRAME_MS} data-home-dither="" className="-z-10" />
    </>
  );
}

/** The field is faint enough to run behind text, so nothing on the page is measured. */
const coverPage = (page: HTMLElement): DitherPlan => ({
  watch: [page],
  weigh: (width, height) => ditherWeights(width, height, [], { x: 1, y: 1 }),
});

/**
 * The quieter background of every assistant page but Home (DESIGN.md "Assistant
 * shell"), which the shell draws in its slab, just above the night glow.
 */
export const PageDither = memo(function PageDither() {
  return <DitherCanvas field={PAGE_DITHER} prepare={coverPage} frameMs={PAGE_FRAME_MS} data-page-dither="" className="-z-1" />;
});
