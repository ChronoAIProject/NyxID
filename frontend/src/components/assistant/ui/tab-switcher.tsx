import * as React from "react";
import * as TabsPrimitive from "@radix-ui/react-tabs";
import { cn } from "@/lib/utils";

/*
 * Tab switcher (DESIGN.md "Tabs"):
 * an outlined track with a violet pill that slides to the chosen option.
 * One look on every assistant page. Radix supplies the tab roles, arrow-key
 * movement and the panel wiring; this file supplies the track and the pill.
 */
export const AssistantTabs = TabsPrimitive.Root;

export const AssistantTabPanel = React.forwardRef<
  React.ComponentRef<typeof TabsPrimitive.Content>,
  React.ComponentPropsWithoutRef<typeof TabsPrimitive.Content>
>(({ className, ...props }, ref) => (
  <TabsPrimitive.Content
    ref={ref}
    className={cn("focus-visible:outline-2 focus-visible:outline-offset-4 focus-visible:outline-violet-deep", className)}
    {...props}
  />
));
AssistantTabPanel.displayName = "AssistantTabPanel";

interface PillBox {
  readonly left: number;
  readonly width: number;
}

export const AssistantTabList = React.forwardRef<
  React.ComponentRef<typeof TabsPrimitive.List>,
  React.ComponentPropsWithoutRef<typeof TabsPrimitive.List>
>(({ className, children, onKeyDown, onPointerDown, ...props }, forwardedRef) => {
  const listRef = React.useRef<HTMLDivElement | null>(null);
  const pillRef = React.useRef<HTMLSpanElement | null>(null);
  const [pill, setPill] = React.useState<PillBox | null>(null);
  // Where the pill visibly was when the selection changed (mid-glide too), so
  // a new glide continues from there instead of jumping.
  const from = React.useRef<PillBox | null>(null);
  // Keyboard tab changes never animate (DESIGN.md "Tabs").
  const byKeyboard = React.useRef(false);

  const setRefs = React.useCallback(
    (node: HTMLDivElement | null) => {
      listRef.current = node;
      if (typeof forwardedRef === "function") forwardedRef(node);
      else if (forwardedRef) forwardedRef.current = node;
    },
    [forwardedRef],
  );

  React.useLayoutEffect(() => {
    const list = listRef.current;
    if (!list) return;
    const measure = () => {
      const active = list.querySelector<HTMLElement>('[role="tab"][data-state="active"]');
      if (!active) {
        setPill(null);
        return;
      }
      const shown = pillRef.current;
      if (shown) {
        const box = shown.getBoundingClientRect();
        from.current = { left: box.left - list.getBoundingClientRect().left - list.clientLeft + list.scrollLeft, width: box.width };
      }
      setPill((previous) =>
        previous && previous.left === active.offsetLeft && previous.width === active.offsetWidth
          ? previous
          : { left: active.offsetLeft, width: active.offsetWidth },
      );
    };
    measure();
    // Radix flips data-state on the triggers; labels can also change width
    // (counts, translation) and the track can resize with the page.
    const mutations = new MutationObserver(measure);
    mutations.observe(list, { subtree: true, attributes: true, attributeFilter: ["data-state"], childList: true, characterData: true });
    const resize = new ResizeObserver(measure);
    resize.observe(list);
    for (const tab of list.querySelectorAll('[role="tab"]')) resize.observe(tab);
    return () => {
      mutations.disconnect();
      resize.disconnect();
    };
  }, []);

  // The pill takes its new size at once and glides there with a transform
  // (translate + scaleX from the left edge), so no layout animates. The first
  // placement, keyboard changes and reduced motion don't animate.
  React.useLayoutEffect(() => {
    const element = pillRef.current;
    const start = from.current;
    from.current = null;
    if (!element || !pill || !start || !start.width) return;
    if (byKeyboard.current || matchMedia("(prefers-reduced-motion: reduce)").matches) return;
    if (Math.abs(start.left - pill.left) < 0.5 && Math.abs(start.width - pill.width) < 0.5) return;
    element.getAnimations().forEach((animation) => animation.cancel());
    element.animate(
      [
        { transform: `translateX(${start.left}px) scaleX(${start.width / pill.width})` },
        { transform: `translateX(${pill.left}px) scaleX(1)` },
      ],
      { duration: 240, easing: "cubic-bezier(0.23, 1, 0.32, 1)" },
    );
  }, [pill]);

  return (
    <TabsPrimitive.List
      ref={setRefs}
      className={cn("assistant-ui relative inline-flex max-w-full gap-0.5 rounded-full border border-line p-1", className)}
      onKeyDown={(event) => {
        byKeyboard.current = true;
        onKeyDown?.(event);
      }}
      onPointerDown={(event) => {
        byKeyboard.current = false;
        onPointerDown?.(event);
      }}
      {...props}
    >
      {pill ? (
        <span
          ref={pillRef}
          aria-hidden
          data-tab-pill=""
          className="pointer-events-none absolute top-1 bottom-1 left-0 origin-left rounded-full border border-tint-edge bg-tint shadow-tint dark:backdrop-blur-[12px] dark:backdrop-saturate-[1.4]"
          style={{ transform: `translateX(${pill.left}px)`, width: pill.width }}
        />
      ) : null}
      {children}
    </TabsPrimitive.List>
  );
});
AssistantTabList.displayName = "AssistantTabList";

export const AssistantTab = React.forwardRef<
  React.ComponentRef<typeof TabsPrimitive.Trigger>,
  React.ComponentPropsWithoutRef<typeof TabsPrimitive.Trigger>
>(({ className, ...props }, ref) => (
  <TabsPrimitive.Trigger
    ref={ref}
    className={cn(
      "assistant-ui relative z-[1] h-8 shrink-0 cursor-pointer rounded-full px-[18px] whitespace-nowrap type-secondary text-muted-foreground transition-[color,transform,translate,scale] duration-150 ease-out-strong",
      "hover:text-foreground active:scale-[0.97] active:duration-100",
      // Selected: 500 and the tint colour; unselected stays 400 (DESIGN.md "Assistant type").
      "data-[state=active]:type-secondary-emphasis data-[state=active]:text-tint-foreground",
      "focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-violet-deep",
      "disabled:cursor-not-allowed disabled:opacity-35",
      className,
    )}
    {...props}
  />
));
AssistantTab.displayName = "AssistantTab";
