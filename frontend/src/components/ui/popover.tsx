import { FormViewportContext } from "@/lib/form-viewport";
import * as React from "react";
import * as PopoverPrimitive from "@radix-ui/react-popover";
import { OverlayLayer } from "@/components/ui/overlay-layer";
import { useOverlayLayer } from "@/lib/overlay-layer";
import { cn } from "@/lib/utils";

const Popover = PopoverPrimitive.Root;
const PopoverTrigger = PopoverPrimitive.Trigger;

const PopoverContent = React.forwardRef<
  React.ComponentRef<typeof PopoverPrimitive.Content>,
  React.ComponentPropsWithoutRef<typeof PopoverPrimitive.Content>
>(({ className, align = "center", sideOffset = 4, style, ...props }, ref) => {
  const layer = useOverlayLayer();
  const boundary = React.useContext(FormViewportContext);
  return (
  <OverlayLayer layer={layer}>
  <PopoverPrimitive.Portal>
    <PopoverPrimitive.Content
      ref={ref}
      collisionBoundary={boundary ?? undefined}
      collisionPadding={4}
      align={align}
      sideOffset={sideOffset}
      className={cn(
        "z-50 w-72 origin-(--radix-popover-content-transform-origin) rounded-[12px] border border-border bg-popover p-4 text-popover-foreground shadow-lg shadow-primary/5 outline-none data-[state=open]:animate-in data-[state=closed]:animate-out data-[state=closed]:fade-out-0 data-[state=open]:fade-in-0 data-[state=closed]:zoom-out-95 data-[state=open]:zoom-in-95 data-[side=bottom]:slide-in-from-top-2 data-[side=left]:slide-in-from-right-2 data-[side=right]:slide-in-from-left-2 data-[side=top]:slide-in-from-bottom-2",
        boundary && "max-h-(--radix-popover-content-available-height) overflow-y-auto",
        className,
      )}
      {...props}
      style={{ ...style, zIndex: layer }}
    />
  </PopoverPrimitive.Portal>
  </OverlayLayer>
  );
});
PopoverContent.displayName = PopoverPrimitive.Content.displayName;

export { Popover, PopoverTrigger, PopoverContent };
