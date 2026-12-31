import { useId, useLayoutEffect, useRef, useState, type FocusEvent, type ReactNode } from "react";
import { ChevronLeft, ChevronRight } from "lucide-react";
import { translateUi, useUiTranslation } from "@/i18n/use-ui-translation";
import { cn } from "@/lib/utils";
import { AssistantButton } from "../ui/button";
import { ASSISTANT_CHIP_CONTROL } from "../ui/surfaces";

/** The list's own padding at both ends of the chips. */
const LIST_SPARE = 4 + 4;
/** What the controls add to the chips' line besides their width: the gap and their end padding. */
const CONTROLS_SPARE = 6 + 4;

/**
 * A row of chips that scrolls sideways (DESIGN.md "Assistant Home"). While the
 * chips and `controls` fit on one line, the controls end that line. When they
 * do not, the chips take the whole line and the controls move under it. Only
 * when the chips do not fit even then, two arrows before the controls page
 * through them. The edge that hides more fades through the shell's
 * `data-scroll-fade`. Swipe, wheel and Tab work as in any scroller.
 */
export function ChipScroller({ label, controls, children }: {
  readonly label: string;
  /** Always shown, styled `ASSISTANT_CHIP_CONTROL`. Keeps its element, so focus stays when it changes lines. */
  readonly controls?: ReactNode;
  readonly children: ReactNode;
}) {
  useUiTranslation();
  const listId = useId();
  const rowRef = useRef<HTMLDivElement>(null);
  const listRef = useRef<HTMLUListElement>(null);
  const controlsRef = useRef<HTMLDivElement>(null);
  const [hidden, setHidden] = useState({ wraps: false, scrolls: false, before: false, after: false });

  // Before paint, so the second line never pushes the page down after it shows.
  useLayoutEffect(() => {
    const row = rowRef.current;
    const list = listRef.current;
    const first = list?.firstElementChild;
    const last = list?.lastElementChild;
    if (!row || !list || !first || !last) return;
    let frame = 0;
    function measure() {
      frame = 0;
      // Widths that are the same on one line and on two, wherever the list is
      // scrolled, so the answer cannot change with the layout it leads to.
      const chips = last!.getBoundingClientRect().right - first!.getBoundingClientRect().left;
      const line = row!.getBoundingClientRect().width;
      const beside = controlsRef.current ? controlsRef.current.getBoundingClientRect().width + CONTROLS_SPARE : 0;
      // The list has the whole line once the controls are under it.
      const scrolls = chips + LIST_SPARE > line + 1;
      const next = {
        wraps: scrolls || chips + LIST_SPARE + beside > line,
        scrolls,
        before: list!.scrollLeft > 1,
        after: list!.scrollWidth - list!.clientWidth - list!.scrollLeft > 1,
      };
      setHidden((current) =>
        current.wraps === next.wraps && current.scrolls === next.scrolls && current.before === next.before && current.after === next.after ? current : next);
    }
    measure();
    list.addEventListener("scroll", measure, { passive: true });
    // Tells when an end of the row is cut off or shows whole again, whatever caused it.
    const cutOff = typeof IntersectionObserver === "undefined" ? null
      : new IntersectionObserver(measure, { root: list, threshold: 0.99 });
    for (const chip of new Set([first, last])) cutOff?.observe(chip);
    // Room gained while the row is already on two lines cuts nothing off, so
    // sizes are watched too, a frame later so the change is not part of the
    // observer's own delivery.
    const soon = () => { frame ||= requestAnimationFrame(measure); };
    const resize = typeof ResizeObserver === "undefined" ? null : new ResizeObserver(soon);
    if (resize) for (const element of [row, ...list.children, controlsRef.current]) { if (element) resize.observe(element); }
    else window.addEventListener("resize", soon);
    return () => {
      cancelAnimationFrame(frame);
      list.removeEventListener("scroll", measure);
      window.removeEventListener("resize", soon);
      cutOff?.disconnect();
      resize?.disconnect();
    };
  }, [children]);

  /**
   * Browsers leave a focused chip alone when part of it already shows, so
   * keyboard focus brings the whole chip in. A click never moves the row.
   */
  const revealFocused = ({ target }: FocusEvent<HTMLElement>) => {
    if (target.matches(":focus-visible")) target.scrollIntoView({ inline: "nearest", block: "nearest" });
  };
  /** Most of a page, so the last chip in view stays in view. */
  const page = (direction: 1 | -1) => {
    const list = listRef.current;
    list?.scrollBy({ left: direction * list.clientWidth * 0.8 });
  };
  const arrow = (direction: 1 | -1, more: boolean, name: string, icon: ReactNode) => (
    <AssistantButton
      // Not `size="icon"`: icon buttons size themselves from their padding,
      // and these match the text control beside them exactly.
      variant="text"
      aria-label={name}
      title={name}
      aria-controls={listId}
      // Stays focusable at the end of the row, so keyboard focus is not lost there.
      aria-disabled={!more}
      className={cn(ASSISTANT_CHIP_CONTROL, "w-7 px-0 aria-disabled:cursor-default aria-disabled:opacity-35 aria-disabled:hover:bg-transparent aria-disabled:hover:text-faint")}
      onClick={() => { if (more) page(direction); }}
    >
      {icon}
    </AssistantButton>
  );

  return (
    <div ref={rowRef} className={cn("-ml-1 flex min-w-0 items-center gap-x-1.5 gap-y-0.5", hidden.wraps && "flex-wrap")}>
      <ul
        ref={listRef}
        id={listId}
        aria-label={label}
        data-scroll-fade=""
        onFocus={revealFocused}
        className={cn(
          // The padding leaves room for focus outlines; the scroll padding keeps
          // a revealed chip clear of the fade. `scroll-smooth` turns off with
          // reduced motion (app.css).
          "flex min-w-0 scroll-px-7 gap-2.5 overflow-x-auto scroll-smooth p-1",
          "[scrollbar-width:none] [&::-webkit-scrollbar]:hidden",
          hidden.wraps ? "basis-full" : "flex-1",
        )}
      >
        {children}
      </ul>
      {hidden.scrolls || controls ? (
        <div data-chip-controls="" className="ml-auto flex shrink-0 items-center gap-1 pr-1">
          {hidden.scrolls ? (
            <>
              {arrow(-1, hidden.before, translateUi("Previous suggestions"), <ChevronLeft aria-hidden="true" />)}
              {arrow(1, hidden.after, translateUi("More suggestions"), <ChevronRight aria-hidden="true" />)}
            </>
          ) : null}
          {controls ? <div ref={controlsRef} className="flex">{controls}</div> : null}
        </div>
      ) : null}
    </div>
  );
}
