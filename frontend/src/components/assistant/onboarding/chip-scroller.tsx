import { useEffect, useId, useRef, useState, type FocusEvent, type ReactNode } from "react";
import { ChevronLeft, ChevronRight } from "lucide-react";
import { translateUi, useUiTranslation } from "@/i18n/use-ui-translation";
import { cn } from "@/lib/utils";
import { AssistantButton } from "../ui/button";

/**
 * A row of chips that scrolls sideways (DESIGN.md "Assistant Home"). When the
 * chips do not fit, arrows after the row page through them; the edge that hides
 * more fades through the shell's `data-scroll-fade`. Swipe, wheel and Tab work
 * as in any scroller, and the arrows sit beside the row, never over a chip.
 */
export function ChipScroller({ label, children }: { readonly label: string; readonly children: ReactNode }) {
  useUiTranslation();
  const listId = useId();
  const frameRef = useRef<HTMLDivElement>(null);
  const listRef = useRef<HTMLUListElement>(null);
  const [hidden, setHidden] = useState({ overflows: false, before: false, after: false });

  useEffect(() => {
    const frame = frameRef.current;
    const list = listRef.current;
    if (!frame || !list) return;
    function measure() {
      const next = {
        // Against the frame, not the list: the arrows narrow the list, and
        // must not be what makes the chips overflow.
        overflows: list!.scrollWidth > frame!.clientWidth + 1,
        before: list!.scrollLeft > 1,
        after: list!.scrollWidth - list!.clientWidth - list!.scrollLeft > 1,
      };
      setHidden((current) =>
        current.overflows === next.overflows && current.before === next.before && current.after === next.after ? current : next);
    }
    measure();
    list.addEventListener("scroll", measure, { passive: true });
    const resize = typeof ResizeObserver === "undefined" ? null : new ResizeObserver(measure);
    resize?.observe(frame);
    resize?.observe(list);
    for (const chip of list.children) resize?.observe(chip);
    return () => {
      list.removeEventListener("scroll", measure);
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
      variant="text"
      size="icon"
      aria-label={name}
      title={name}
      aria-controls={listId}
      // Stays focusable at the end of the row, so keyboard focus is not lost there.
      aria-disabled={!more}
      className="aria-disabled:cursor-default aria-disabled:opacity-35 aria-disabled:hover:bg-transparent aria-disabled:hover:text-muted-foreground"
      onClick={() => { if (more) page(direction); }}
    >
      {icon}
    </AssistantButton>
  );

  return (
    <div ref={frameRef} className="-ml-1 flex min-w-0 items-center gap-1">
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
          "flex min-w-0 flex-1 scroll-px-7 gap-2.5 overflow-x-auto scroll-smooth p-1",
          "[scrollbar-width:none] [&::-webkit-scrollbar]:hidden",
        )}
      >
        {children}
      </ul>
      {hidden.overflows ? (
        <div className="flex shrink-0">
          {arrow(-1, hidden.before, translateUi("Previous suggestions"), <ChevronLeft aria-hidden="true" />)}
          {arrow(1, hidden.after, translateUi("More suggestions"), <ChevronRight aria-hidden="true" />)}
        </div>
      ) : null}
    </div>
  );
}
