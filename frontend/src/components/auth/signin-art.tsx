import { useEffect, useRef, useState, type RefObject } from "react";
import { Pause, Play } from "lucide-react";
import { translateUi, useUiTranslation } from "@/i18n/use-ui-translation";

/*
 * The sign-in picture (DESIGN.md "Sign-in pages"): the NyxID mark drawn as a three-tone ordered dither in a
 * dithered field of slow-drifting glow. A grid of 3 px cells; each cell's tone mixes the glow field with the
 * mark, then an 8x8 Bayer matrix rounds it to one of three inks (--signin-ink-0..2). The mark is centred in
 * the open space beside the form card (`openRef`). It develops once on load, a soft light circles inside the
 * mark and leans toward the pointer, the pause button stops it, and reduced motion draws one still frame.
 */

const CELL = 3;
const MARK_SRC = "/nyxid-icon-white.svg";
const BAYER = [
  0, 32, 8, 40, 2, 34, 10, 42, 48, 16, 56, 24, 50, 18, 58, 26, 12, 44, 4, 36, 14, 46, 6, 38, 60, 28, 52, 20,
  62, 30, 54, 22, 3, 35, 11, 43, 1, 33, 9, 41, 51, 19, 59, 27, 49, 17, 57, 25, 15, 47, 7, 39, 13, 45, 5, 37,
  63, 31, 55, 23, 61, 29, 53, 21,
].map((value) => (value + 0.5) / 64);

type Rgb = readonly [number, number, number];

function prefersStill(): boolean {
  return (
    (typeof window.matchMedia === "function" && window.matchMedia("(prefers-reduced-motion: reduce)").matches) ||
    document.documentElement.classList.contains("motion-reduce")
  );
}

function hexToRgb(value: string): Rgb {
  const hex = value.trim().replace("#", "");
  return [parseInt(hex.slice(0, 2), 16) || 0, parseInt(hex.slice(2, 4), 16) || 0, parseInt(hex.slice(4, 6), 16) || 0];
}

interface Mark {
  readonly cx: number;
  readonly cy: number;
}

export function SigninArt({
  openRef,
  theme,
}: {
  readonly openRef: RefObject<HTMLElement | null>;
  readonly theme: "light" | "dark";
}) {
  useUiTranslation();
  const canvasRef = useRef<HTMLCanvasElement>(null);
  const [paused, setPaused] = useState(false);
  const [still, setStill] = useState(prefersStill);
  const pausedRef = useRef(paused);
  const resumeRef = useRef<() => void>(() => {});

  useEffect(() => {
    pausedRef.current = paused;
    if (!paused) resumeRef.current();
  }, [paused]);

  useEffect(() => {
    if (typeof window.matchMedia !== "function") return;
    const media = window.matchMedia("(prefers-reduced-motion: reduce)");
    const update = () => setStill(prefersStill());
    media.addEventListener("change", update);
    const classes = new MutationObserver(update);
    classes.observe(document.documentElement, { attributes: true, attributeFilter: ["class"] });
    return () => {
      media.removeEventListener("change", update);
      classes.disconnect();
    };
  }, []);

  useEffect(() => {
    const canvas = canvasRef.current;
    const frame = canvas?.parentElement;
    const ctx = canvas?.getContext("2d");
    if (!canvas || !frame || !ctx) return;

    let width = 1;
    let height = 1;
    let image: ImageData | null = null;
    let inks: Rgb[] = [];
    let mask = new Float32Array(1);
    let mark: Mark = { cx: 0.7, cy: 0.5 };
    let start = performance.now();
    let last = 0;
    let raf = 0;
    const lean = { x: 0, y: 0, tx: 0, ty: 0 };
    const markImage = new Image();

    function prepare() {
      if (!canvas || !frame || !ctx) return;
      const box = frame.getBoundingClientRect();
      width = Math.max(1, Math.round(box.width / CELL));
      height = Math.max(1, Math.round(box.height / CELL));
      canvas.width = width;
      canvas.height = height;
      image = ctx.createImageData(width, height);
      const style = getComputedStyle(frame);
      inks = [0, 1, 2].map((index) => hexToRgb(style.getPropertyValue(`--signin-ink-${index}`)));
      mask = new Float32Array(width * height);
      if (!markImage.complete || !markImage.naturalWidth) return;
      // centre the mark in the open space beside the card, never under it
      const open = (openRef.current ?? frame).getBoundingClientRect();
      const fx = (open.left - box.left) / CELL;
      const fy = (open.top - box.top) / CELL;
      const fw = open.width / CELL;
      const fh = open.height / CELL;
      const size = Math.round(Math.min(fw * 0.56, fh * 0.56));
      const x0 = Math.round(fx + (fw - size) / 2);
      const y0 = Math.round(fy + (fh - size) / 2);
      const scratch = document.createElement("canvas");
      scratch.width = width;
      scratch.height = height;
      const scratchCtx = scratch.getContext("2d", { willReadFrequently: true });
      if (!scratchCtx) return;
      scratchCtx.filter = "blur(0.7px)";
      scratchCtx.drawImage(markImage, x0, y0, size, size);
      const pixels = scratchCtx.getImageData(0, 0, width, height).data;
      for (let index = 0; index < width * height; index++) mask[index] = pixels[index * 4 + 3]! / 255;
      mark = { cx: (x0 + size / 2) / width, cy: (y0 + size / 2) / height };
    }

    function draw(now: number) {
      if (!image || !ctx || inks.length < 3) return;
      const data = image.data;
      const t = (now - start) / 1000;
      const develop = prefersStill() ? 1 : 1 - Math.pow(1 - Math.min(1, t / 1.1), 3);
      const dark = theme === "dark";
      const amp = dark ? 0.72 : 0.55;
      const blobs = [
        [0.2 + 0.08 * Math.sin(t * 0.21), 0.34 + 0.06 * Math.cos(t * 0.17), 0.36, 0.5 * amp],
        [0.6 + 0.1 * Math.cos(t * 0.13), 0.16 + 0.07 * Math.sin(t * 0.19), 0.3, 0.4 * amp],
        [0.88 + 0.05 * Math.sin(t * 0.23 + 1), 0.84 + 0.05 * Math.cos(t * 0.15), 0.28, 0.36 * amp],
        [0.36 + 0.09 * Math.cos(t * 0.11 + 2), 0.14 + 0.08 * Math.sin(t * 0.14), 0.22, 0.28 * amp],
      ] as const;
      // the light inside the mark: a slow circle, pulled toward the pointer
      const hx = mark.cx + 0.16 * Math.cos(t * 0.35) + lean.x * 3;
      const hy = mark.cy + 0.12 * Math.sin(t * 0.35) + lean.y * 3;
      const sheen = ((t / 11) % 1) * 1.8 - 0.4;
      const base = dark ? 0.04 : 0.02;
      const markBase = dark ? 0.64 : 0.56;
      for (let y = 0; y < height; y++) {
        const v = y / height;
        for (let x = 0; x < width; x++) {
          const u = x / width;
          const k = y * width + x;
          let field = base;
          for (const [bx, by, radius, strength] of blobs) {
            const dx = u - bx - lean.x;
            const dy = v - by - lean.y;
            field += strength * Math.exp(-(dx * dx + dy * dy) / (radius * radius));
          }
          const m = mask[k]!;
          const lit = Math.exp(-((u - hx) * (u - hx) + (v - hy) * (v - hy)) / 0.05);
          let value = field * (1 - m) + (markBase + 0.45 * lit) * m;
          value += 0.07 * Math.exp(-Math.pow(u * 0.55 + v * 0.45 - sheen, 2) / 0.006); // a sheen crosses every 11 s
          value = Math.max(0, Math.min(1, value * develop)) * 2;
          const low = Math.floor(value);
          const ink = inks[Math.min(2, low + (value - low > BAYER[(y & 7) * 8 + (x & 7)]! ? 1 : 0))]!;
          const i = k * 4;
          data[i] = ink[0];
          data[i + 1] = ink[1];
          data[i + 2] = ink[2];
          data[i + 3] = 255;
        }
      }
      ctx.putImageData(image, 0, 0);
    }

    function loop(now: number) {
      raf = 0;
      lean.x += (lean.tx - lean.x) * 0.06;
      lean.y += (lean.ty - lean.y) * 0.06;
      if (now - last > 40) {
        // about 24 frames a second
        last = now;
        draw(now);
      }
      if (!pausedRef.current && !prefersStill() && !document.hidden) raf = requestAnimationFrame(loop);
    }

    function run() {
      if (!raf && !pausedRef.current && !prefersStill() && !document.hidden) raf = requestAnimationFrame(loop);
    }

    function redraw() {
      prepare();
      draw(performance.now());
    }

    function onPointer(event: PointerEvent) {
      if (event.pointerType !== "mouse" || !canvas) return;
      const rect = canvas.getBoundingClientRect();
      lean.tx = ((event.clientX - rect.left) / rect.width - 0.5) * 0.08;
      lean.ty = ((event.clientY - rect.top) / rect.height - 0.5) * 0.08;
    }

    markImage.onload = () => {
      start = performance.now();
      redraw();
      run();
    };
    markImage.src = MARK_SRC;
    resumeRef.current = run;
    redraw();
    run();

    const resize = typeof ResizeObserver === "undefined" ? null : new ResizeObserver(redraw);
    resize?.observe(frame);
    document.addEventListener("pointermove", onPointer);
    document.addEventListener("visibilitychange", run);
    return () => {
      cancelAnimationFrame(raf);
      resumeRef.current = () => {};
      markImage.onload = null;
      resize?.disconnect();
      document.removeEventListener("pointermove", onPointer);
      document.removeEventListener("visibilitychange", run);
    };
  }, [openRef, theme, still]);

  return (
    <>
      <canvas ref={canvasRef} className="signin-art" aria-hidden="true" />
      {!still && (
        <button
          type="button"
          className="signin-pause assistant-ui"
          aria-pressed={paused}
          aria-label={paused ? translateUi("Play the animation") : translateUi("Pause the animation")}
          onClick={() => setPaused((value) => !value)}
        >
          {paused ? <Play className="size-3.5" aria-hidden="true" /> : <Pause className="size-3.5" aria-hidden="true" />}
        </button>
      )}
    </>
  );
}
