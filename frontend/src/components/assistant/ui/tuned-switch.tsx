import * as React from "react";
import * as SwitchPrimitive from "@radix-ui/react-switch";
import { cn } from "@/lib/utils";

/*
 * The "Tuned switch" (DESIGN.md "Switches").
 * 42 × 24, green when on. The thumb slides in 200 ms on a strong ease-out,
 * stretches toward its next side while pressed, the track darkens on hover,
 * and the focus ring follows the pill. Reduced motion removes the slide.
 *
 * Every switch needs a name: pass `aria-label` or `aria-labelledby`.
 */
export const TunedSwitch = React.forwardRef<
  React.ComponentRef<typeof SwitchPrimitive.Root>,
  React.ComponentPropsWithoutRef<typeof SwitchPrimitive.Root>
>(({ className, ...props }, ref) => (
  <SwitchPrimitive.Root
    ref={ref}
    className={cn(
      "group relative inline-block h-6 w-[42px] shrink-0 cursor-pointer rounded-full bg-line-strong transition-colors duration-200 ease-out",
      "hover:bg-[color-mix(in_srgb,var(--color-line-strong),var(--color-foreground)_12%)]",
      "data-[state=checked]:bg-done data-[state=checked]:hover:bg-[color-mix(in_srgb,var(--color-done),#000_10%)]",
      "focus-visible:outline-2 focus-visible:outline-offset-3 focus-visible:outline-violet-deep",
      "disabled:cursor-not-allowed disabled:opacity-35",
      "motion-reduce:transition-none",
      className,
    )}
    {...props}
  >
    <SwitchPrimitive.Thumb
      className={cn(
        "pointer-events-none absolute top-0.5 left-0.5 block h-5 w-5 rounded-full bg-white shadow-[0_1px_3px_rgba(0,0,0,0.25)]",
        // Tailwind 4 writes translate/scale as their own properties, so those are what transition.
        "origin-left transition-[translate,scale] duration-200 ease-out-strong",
        "data-[state=checked]:origin-right data-[state=checked]:translate-x-[18px]",
        // Pressing stretches the knob toward the side it will travel (scale, not width).
        "group-active:scale-x-[1.2]",
        "motion-reduce:transition-none",
      )}
    />
  </SwitchPrimitive.Root>
));
TunedSwitch.displayName = "TunedSwitch";
