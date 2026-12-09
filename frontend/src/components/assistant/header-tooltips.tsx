import { createContext, useContext, type ReactNode } from "react";
import { TooltipProvider } from "@/components/ui/tooltip";

/*
 * The sidebar header's icons (bell, search, hide sidebar) share one tooltip
 * group: once one tooltip is showing, moving to the next opens it at once
 * instead of waiting the delay again. An icon rendered on its own (outside the
 * header) still brings its own group, so it never needs a provider above it.
 */
const InHeaderTooltips = createContext(false);

const DELAY_MS = 200;

export function HeaderTooltips({ children }: { readonly children: ReactNode }) {
  return (
    <TooltipProvider delayDuration={DELAY_MS}>
      <InHeaderTooltips value>{children}</InHeaderTooltips>
    </TooltipProvider>
  );
}

/** Wraps a header icon's tooltip in its own group only when no header group is above it. */
export function HeaderTooltipGroup({ children }: { readonly children: ReactNode }) {
  return useContext(InHeaderTooltips)
    ? children
    : <TooltipProvider delayDuration={DELAY_MS}>{children}</TooltipProvider>;
}
