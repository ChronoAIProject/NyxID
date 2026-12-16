import * as DialogPrimitive from "@radix-ui/react-dialog";
import { OverlayLayer } from "@/components/ui/overlay-layer";
import { useOverlayLayer } from "@/lib/overlay-layer";
import { cn } from "@/lib/utils";

/**
 * A right side panel (DESIGN.md → Side panels): a floating card with a light
 * scrim, built on the Radix dialog so it traps focus, closes with Escape and
 * stacks with other overlays like the shared sheet does.
 */
export function SidePanelContent({
  className,
  children,
  ...props
}: React.ComponentPropsWithoutRef<typeof DialogPrimitive.Content>) {
  const layer = useOverlayLayer();
  return (
    <OverlayLayer layer={layer}>
      <DialogPrimitive.Portal>
        <DialogPrimitive.Overlay
          style={{ zIndex: layer - 1 }}
          className="fixed inset-0 bg-[rgba(23,23,26,0.16)] duration-200 data-[state=closed]:animate-out data-[state=closed]:fade-out-0 data-[state=open]:animate-in data-[state=open]:fade-in-0"
        />
        <DialogPrimitive.Content
          style={{ zIndex: layer }}
          className={cn(
            "fixed inset-y-3 right-3 flex w-[min(420px,calc(100vw-24px))] flex-col rounded-[20px] border border-line bg-panel shadow-[0_30px_60px_-30px_rgba(23,23,26,0.5)] outline-none",
            "ease-out-strong data-[state=open]:duration-300 data-[state=closed]:duration-200 data-[state=open]:animate-in data-[state=open]:slide-in-from-right-8 data-[state=open]:fade-in-0 data-[state=closed]:animate-out data-[state=closed]:slide-out-to-right-8 data-[state=closed]:fade-out-0 motion-reduce:[--tw-enter-translate-x:0]! motion-reduce:[--tw-exit-translate-x:0]!",
            className,
          )}
          {...props}
        >
          {children}
        </DialogPrimitive.Content>
      </DialogPrimitive.Portal>
    </OverlayLayer>
  );
}
