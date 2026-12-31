import { useEffect, useState } from "react";

/** Reduced motion, from the system or from Settings → Display → Motion. */
export function prefersStill(): boolean {
  return (
    (typeof window.matchMedia === "function" && window.matchMedia("(prefers-reduced-motion: reduce)").matches) ||
    document.documentElement.classList.contains("motion-reduce")
  );
}

/** `prefersStill`, following both settings while mounted. For canvas motion, which CSS cannot switch off. */
export function usePrefersStill(): boolean {
  const [still, setStill] = useState(prefersStill);
  useEffect(() => {
    const update = () => setStill(prefersStill());
    const media = typeof window.matchMedia === "function" ? window.matchMedia("(prefers-reduced-motion: reduce)") : null;
    media?.addEventListener?.("change", update);
    const classes = new MutationObserver(update);
    classes.observe(document.documentElement, { attributes: true, attributeFilter: ["class"] });
    return () => {
      media?.removeEventListener?.("change", update);
      classes.disconnect();
    };
  }, []);
  return still;
}
