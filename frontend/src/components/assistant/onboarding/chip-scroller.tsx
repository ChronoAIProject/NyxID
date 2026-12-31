import { useId, useLayoutEffect, useRef, useState, type FocusEvent, type ReactNode } from "react";
import { ChevronLeft, ChevronRight } from "lucide-react";
import { translateUi, useUiTranslation } from "@/i18n/use-ui-translation";
import { cn } from "@/lib/utils";
import { AssistantButton } from "../ui/button";
import { ASSISTANT_CHIP_CONTROL } from "../ui/surfaces";

/**
 * A row of chips that scrolls sideways (DESIGN.md "Assistant Home"), with a
 * line of small controls under it. Only when the chips do not fit, two arrows
 * there page through them; `controls` follow the arrows. The edge that hides
 * more fades through the shell's `data-scroll-fade`. Swipe, wheel and Tab work
 * as in any scroller.
 */
export function ChipScroller({ label, controls, children }: {
  readonly label: string;
  /** Always shown at the end of the control line, styled `ASSISTANT_CHIP_CONTROL`. */
  readonly controls?: ReactNode;
  readonly children: ReactNode;
}) {
  useUiTranslation();
  const listId = useId();
  const listRef = useRef<HTMLUListElement>(null);
  const [hidden, setHidden] = useState({ overflows: false, before: false, after: false });

  // Before paint, so the arrows' line never pushes the page down after it shows.
  useLayoutEffect(() => {
    const list = listRef.current;
    if (!list) return;
    function measure() {
      const next = {
        overflows: list!.scrollWidth > list!.clientWidth + 1,
        before: list!.scrollLeft > 1,
        after: list!.scrollWidth - list!.clientWidth - list!.scrollLeft > 1,
      };
      setHidden((current) =>
        current.overflows === next.overflows && current.before === next.before && current.after === next.after ? current : next);
    }
    measure();
    list.addEventListener("scroll", measure, { passive: true });
    const resize = typeof ResizeObserver === "undefined" ? null : new ResizeObserver(measure);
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
      className={cn(ASSISTANT_CHIP_CONTROL, "aria-disabled:cursor-default aria-disabled:opacity-35 aria-disabled:hover:bg-transparent aria-disabled:hover:text-faint")}
      onClick={() => { if (more) page(direction); }}
    >
      {icon}
    </AssistantButton>
  );

  return (
    <div className="-ml-1 min-w-0">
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
        )}
      >
        {children}
      </ul>
      {hidden.overflows || controls ? (
        <div data-chip-controls="" className="mt-0.5 flex items-center justify-end gap-1 pr-1">
          {hidden.overflows ? (
            <>
              {arrow(-1, hidden.before, translateUi("Previous suggestions"), <ChevronLeft aria-hidden="true" />)}
              {arrow(1, hidden.after, translateUi("More suggestions"), <ChevronRight aria-hidden="true" />)}
            </>
          ) : null}
          {controls}
        </div>
      ) : null}
    </div>
  );
}
