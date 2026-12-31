import { useEffect, useRef } from "react";
import { usePrefersStill } from "@/hooks/use-prefers-still";
import { useResolvedTheme } from "@/hooks/use-theme";
import { BAYER, DITHER_CELL } from "@/lib/ordered-dither";

/** The two inks are one violet at two quiet strengths, so one token serves both themes. */
const INK_ALPHA = [0.16, 0.45] as const;

/** Space kept between the text and the picture. */
const GAP = 24;
/** Beside the greeting when at least this much is free there, otherwise a small spot beside the date. */
const BESIDE_GREETING = { min: 200, max: 420 } as const;
const BESIDE_DATE = { min: 60, max: 180 } as const;
/** About 12 frames a second: enough for a slow drift, and little work. */
const FRAME_MS = 80;

/** A soft ellipse: 1 at its centre and 0 from its edge outwards. */
function glow(u: number, v: number, cu: number, cv: number, ru: number, rv: number): number {
  const distance = ((u - cu) / ru) ** 2 + ((v - cv) / rv) ** 2;
  return distance >= 1 ? 0 : (1 - distance) ** 2;
}

/**
 * How much ink (0 none, 1 and 2 the two inks) belongs at a point of the
 * picture, from 0 to 1 each way, `t` seconds in. Two glows drift a few percent
 * around their places over 18 to 29 seconds, and never reach an edge, so every
 * edge fades to nothing in every frame.
 */
function tone(u: number, v: number, t: number, strength: number): number {
  return strength * glow(u, v, 0.6 + 0.04 * Math.sin(t * 0.35), 0.5 + 0.05 * Math.sin(t * 0.28), 0.34, 0.42)
    + 0.7 * glow(u, v, 0.38 + 0.04 * Math.sin(t * 0.22), 0.6 + 0.04 * Math.sin(t * 0.31), 0.32, 0.34);
}

/**
 * The violet dither beside Home's greeting (DESIGN.md "Assistant Home"): the
 * sign-in picture's cells and matrix, drifting slowly. The canvas covers only
 * the space the header's text leaves free, so it never runs behind the text;
 * past the column it may use the page's empty margin. It stops while the tab is
 * hidden, and reduced motion draws one still frame.
 */
export function HomeDither() {
  const canvasRef = useRef<HTMLCanvasElement>(null);
  const theme = useResolvedTheme();
  const still = usePrefersStill();

  useEffect(() => {
    const canvas = canvasRef.current;
    const header = canvas?.parentElement;
    const ctx = canvas?.getContext("2d");
    if (!canvas || !header || !ctx) return;
    const [date, ...rest] = [...header.children].filter((child): child is HTMLElement => child instanceof HTMLElement && child !== canvas);
    if (!date) return;
    const text = [date, ...rest];
    const scroller = header.closest<HTMLElement>("[data-chat-transcript]");
    const start = performance.now();
    let strength = 1;
    let last = start;
    let frame = 0;

    /** Fits the canvas to the free space. */
    function fit() {
      const margin = scroller
        ? Math.max(0, scroller.getBoundingClientRect().left + scroller.clientWidth - header!.getBoundingClientRect().right)
        : 0;
      const inside = (blocks: readonly HTMLElement[]) =>
        header!.clientWidth - GAP - Math.max(...blocks.map((block) => block.offsetLeft + block.offsetWidth));
      const beside = inside(text) + margin >= BESIDE_GREETING.min;
      const limits = beside ? BESIDE_GREETING : BESIDE_DATE;
      const column = inside(beside ? text : [date!]);
      const room = Math.min(column + margin, limits.max);
      const bottom = beside ? header!.clientHeight : date!.offsetTop + date!.offsetHeight;
      const width = room < limits.min ? 0 : Math.floor(room / DITHER_CELL);
      const height = Math.floor((bottom - canvas!.offsetTop) / DITHER_CELL);
      canvas!.width = width;
      canvas!.height = height;
      canvas!.style.width = `${width * DITHER_CELL}px`;
      canvas!.style.height = `${height * DITHER_CELL}px`;
      // Only what the column cannot hold runs into the margin.
      canvas!.style.right = `${-Math.max(0, room - column)}px`;
      strength = beside ? 1.5 : 1.2;
    }

    function paint(now: number) {
      const { width, height } = canvas!;
      const t = (now - start) / 1000;
      ctx!.clearRect(0, 0, width, height);
      // Read here: resizing a canvas also resets its ink.
      ctx!.fillStyle = getComputedStyle(canvas!).color;
      for (let y = 0; y < height; y++) {
        for (let x = 0; x < width; x++) {
          const value = tone((x + 0.5) / width, (y + 0.5) / height, t, strength);
          const low = Math.floor(value);
          const ink = Math.min(2, low + (value - low > BAYER[(y & 7) * 8 + (x & 7)]! ? 1 : 0));
          if (!ink) continue;
          ctx!.globalAlpha = INK_ALPHA[ink - 1]!;
          ctx!.fillRect(x, y, 1, 1);
        }
      }
    }

    function loop(now: number) {
      frame = 0;
      if (now - last >= FRAME_MS) {
        last = now;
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
    }

    redraw();
    run();
    document.addEventListener("visibilitychange", run);
    const resize = typeof ResizeObserver === "undefined" ? null : new ResizeObserver(redraw);
    // The text blocks hug their text, so a new greeting, name or language resizes them.
    for (const element of scroller ? [scroller, header, ...text] : [header, ...text]) resize?.observe(element);
    return () => {
      cancelAnimationFrame(frame);
      document.removeEventListener("visibilitychange", run);
      resize?.disconnect();
    };
  }, [theme, still]);

  return (
    <canvas
      ref={canvasRef}
      aria-hidden="true"
      data-home-dither=""
      className="pointer-events-none absolute -top-[34px] right-0 -z-10 text-violet [image-rendering:pixelated] forced-colors:hidden"
    />
  );
}
