import type { ComponentProps } from "react";
import { cn } from "@/lib/utils";
import { ASSISTANT_CONTACT_SHADOW } from "./ui/surfaces";

/**
 * The frame of every box a person writes a message in (DESIGN.md "Composer"):
 * Home, docked chats, crews, the workspace chat panel and work messages. It
 * owns the surface, the edge and the focus treatment: a soft violet edge and a
 * slight glow added to the resting shadow. At night the glow is a tight and a
 * wide bloom, painted over the box's dark shadow so it shows on every side.
 * Forced colours drop both, so an outline marks focus there.
 *
 * By day the edge is one fine border over the contact shadow Home's chips share.
 *
 * Inside Home's column (`data-composer-inline`) it is larger and solid, so the
 * page's dither never shows through.
 */
export function ComposerSurface({ dragging = false, className, ...props }: ComponentProps<"div"> & { readonly dragging?: boolean }) {
  return (
    <div
      {...props}
      data-composer-frame=""
      className={cn(
        ASSISTANT_CONTACT_SHADOW,
        "relative rounded-[22px] border bg-[color-mix(in_srgb,var(--color-surface)_82%,transparent)] px-3 py-2 backdrop-blur-[24px] backdrop-saturate-[1.8] transition-[color,background-color,border-color,box-shadow] dark:border-t-white/14 dark:bg-[color-mix(in_srgb,#15131F_78%,transparent)] dark:shadow-[0_24px_48px_-24px_rgba(0,0,0,0.9)]",
        "[[data-composer-inline]_&]:rounded-[24px] [[data-composer-inline]_&]:bg-panel [[data-composer-inline]_&]:px-5 [[data-composer-inline]_&]:pt-4 [[data-composer-inline]_&]:pb-3 dark:[[data-composer-inline]_&]:bg-panel",
        "focus-within:border-[color-mix(in_srgb,var(--color-violet)_60%,transparent)] focus-within:shadow-[0_1px_2px_rgba(23,23,26,0.025),0_0_0_3px_color-mix(in_srgb,var(--color-violet)_10%,transparent),0_0_24px_color-mix(in_srgb,var(--color-violet)_16%,transparent)] dark:focus-within:border-[color-mix(in_srgb,var(--color-violet)_60%,transparent)] dark:focus-within:shadow-[0_0_0_3px_color-mix(in_srgb,var(--color-violet)_14%,transparent),0_0_16px_color-mix(in_srgb,var(--color-violet)_25%,transparent),0_0_36px_color-mix(in_srgb,var(--color-violet)_18%,transparent),0_24px_48px_-24px_rgba(0,0,0,0.9)]",
        "forced-colors:focus-within:outline-2 forced-colors:focus-within:outline-offset-2 forced-colors:focus-within:outline-[Highlight]",
        dragging ? "border-primary ring-1 ring-primary" : "border-line",
        className,
      )}
    />
  );
}
