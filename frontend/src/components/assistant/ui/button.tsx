import * as React from "react";
import { Slot } from "@radix-ui/react-slot";
import { cva, type VariantProps } from "class-variance-authority";
import { Loader2 } from "lucide-react";
import { cn } from "@/lib/utils";

/*
 * Assistant buttons (DESIGN.md "Assistant buttons and boxes").
 * - tint: the main action. Soft violet by day, dim violet glass by night.
 * - quiet: second actions. Soft grey by day, faint glass by night.
 * - text: a text button that sits at the end of a heading row.
 * Every variant presses to 97% and fades colour in 150 ms; hover only
 * applies on devices with a mouse (Tailwind's hover variant).
 */
const assistantButtonVariants = cva(
  "assistant-ui inline-flex shrink-0 cursor-pointer items-center justify-center whitespace-nowrap transition-[background-color,color,box-shadow,transform,translate,scale] duration-150 ease-out-strong active:scale-[0.97] active:duration-100 disabled:pointer-events-none disabled:opacity-35 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-violet-deep [&_svg]:pointer-events-none [&_svg]:size-4 [&_svg]:shrink-0",
  {
    variants: {
      variant: {
        tint: "gap-[7px] rounded-full border border-tint-edge bg-tint text-tint-foreground shadow-tint hover:bg-tint-hover",
        quiet: "gap-1.5 rounded-full border border-quiet-edge bg-quiet text-foreground shadow-quiet hover:bg-quiet-hover",
        deny: "gap-1.5 rounded-full border border-quiet-edge bg-quiet text-foreground shadow-quiet hover:bg-stop-soft hover:text-stop",
        text: "gap-1.5 rounded-[8px] text-muted-foreground hover:bg-overlay hover:text-foreground",
      },
      solid: { true: "", false: "" },
      size: {
        default: "h-[34px] px-[15px] type-body-strong",
        sm: "h-[30px] px-3 type-secondary-strong",
        quiet: "h-[30px] px-3 type-secondary-emphasis",
        text: "h-7 px-[9px] type-secondary-emphasis",
        icon: "size-8 rounded-lg",
      },
    },
    compoundVariants: [{
      variant: ["tint", "quiet", "deny"],
      solid: false,
      className: "dark:backdrop-blur-[12px] dark:backdrop-saturate-[1.4]",
    }],
    defaultVariants: { variant: "tint", solid: false },
  },
);

export interface AssistantButtonProps
  extends React.ButtonHTMLAttributes<HTMLButtonElement>,
    VariantProps<typeof assistantButtonVariants> {
  readonly asChild?: boolean;
  readonly isLoading?: boolean;
}

export const AssistantButton = React.forwardRef<HTMLButtonElement, AssistantButtonProps>(
  ({ className, variant, size, solid, asChild = false, isLoading = false, disabled, children, type, ...props }, ref) => {
    const Comp = asChild ? Slot : "button";
    // Each variant has its own natural size; `size` overrides it.
    const resolvedSize = size ?? (variant === "quiet" || variant === "deny" ? "quiet" : variant === "text" ? "text" : "default");
    return (
      <Comp
        ref={ref}
        // A plain <button> inside a form would submit it; callers opt in.
        type={asChild ? undefined : (type ?? "button")}
        className={cn(assistantButtonVariants({ variant, solid, size: resolvedSize }), className)}
        disabled={disabled ?? isLoading}
        aria-busy={isLoading || undefined}
        data-icon-button={resolvedSize === "icon" ? "" : undefined}
        {...props}
      >
        {isLoading && !asChild ? (
          <>
            <Loader2 className="animate-spin" aria-hidden />
            {children}
          </>
        ) : (
          children
        )}
      </Comp>
    );
  },
);
AssistantButton.displayName = "AssistantButton";

export { assistantButtonVariants };
