import * as React from "react";
import * as TabsPrimitive from "@radix-ui/react-tabs";
import { cn } from "@/lib/utils";

/*
 * Tab switcher (DESIGN.md "Assistant redesign" → Components → Tab switchers):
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
>(({ className, children, ...props }, forwardedRef) => {
  const listRef = React.useRef<HTMLDivElement | null>(null);
  const [pill, setPill] = React.useState<PillBox | null>(null);
  // The first placement must not animate, or the pill slides in from 0.
  const [placed, setPlaced] = React.useState(false);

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

  React.useEffect(() => {
    if (pill && !placed) {
      const frame = requestAnimationFrame(() => setPlaced(true));
      return () => cancelAnimationFrame(frame);
    }
    return undefined;
  }, [pill, placed]);

  return (
    <TabsPrimitive.List
      ref={setRefs}
      className={cn("assistant-ui relative inline-flex max-w-full gap-0.5 rounded-full border border-line p-1", className)}
      {...props}
    >
      {pill ? (
        <span
          aria-hidden
          data-tab-pill=""
          className={cn(
            "pointer-events-none absolute top-1 bottom-1 left-0 rounded-full border border-tint-edge bg-tint shadow-tint dark:backdrop-blur-[12px] dark:backdrop-saturate-[1.4]",
            placed && "transition-[transform,width] duration-[240ms] ease-out-strong motion-reduce:transition-none",
          )}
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
      "assistant-ui relative z-[1] h-8 cursor-pointer rounded-full px-[18px] whitespace-nowrap type-secondary text-muted-foreground transition-[color,transform] duration-150 ease-out",
      "hover:text-foreground active:scale-[0.97] active:duration-100",
      // Selected: 500 and the tint colour; unselected stays 400 (DESIGN.md "Assistant redesign").
      "data-[state=active]:type-secondary-emphasis data-[state=active]:text-tint-foreground",
      "focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-violet-deep",
      "disabled:cursor-not-allowed disabled:opacity-35",
      className,
    )}
    {...props}
  />
));
AssistantTab.displayName = "AssistantTab";
