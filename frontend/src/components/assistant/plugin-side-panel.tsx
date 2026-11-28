import { translateUi, useUiTranslation } from "@/i18n/use-ui-translation";
import { useRef, type ReactNode, type Ref } from "react";
import * as DialogPrimitive from "@radix-ui/react-dialog";
import { X } from "lucide-react";
import { OverlayLayer } from "@/components/ui/overlay-layer";
import { useOverlayLayer } from "@/lib/overlay-layer";
import { cn } from "@/lib/utils";
import { AssistantButton } from "./ui/button";

/** The 40 px icon tile used by plugin cards and the panel header. */
export const PLUGIN_ICON_TILE =
  "flex size-10 shrink-0 items-center justify-center rounded-[11px] border border-line bg-box type-body-strong text-muted-foreground";

/**
 * A plugin side panel (DESIGN.md "Side panels"): a floating sheet on
 * the right with the app's icon and name, a scrolling body and an optional
 * footer behind a hairline. It is a Radix dialog, so it traps focus, closes
 * on Escape or a click on the scrim, and hands focus back to the control
 * that opened it. Radix only returns focus to a Dialog.Trigger, and these
 * panels open from ordinary buttons, so the panel remembers its opener.
 */
export function PluginSidePanel({
  open = true,
  onOpenChange,
  icon,
  title,
  description,
  descriptionHidden = false,
  children,
  footer,
  footerRef,
}: {
  readonly open?: boolean;
  readonly onOpenChange: (open: boolean) => void;
  readonly icon: ReactNode;
  readonly title: ReactNode;
  readonly description: ReactNode;
  /** Keep the description for screen readers only. */
  readonly descriptionHidden?: boolean;
  readonly children: ReactNode;
  readonly footer?: ReactNode;
  /** A footer slot other components can portal their actions into. */
  readonly footerRef?: Ref<HTMLDivElement>;
}) {
  useUiTranslation();
  const layer = useOverlayLayer();
  const opener = useRef<HTMLElement | null>(null);
  return (
    <DialogPrimitive.Root open={open} onOpenChange={onOpenChange}>
      <OverlayLayer layer={layer}>
        <DialogPrimitive.Portal>
          <DialogPrimitive.Overlay
            style={{ zIndex: layer - 1 }}
            className="fixed inset-0 bg-[rgba(23,23,26,0.16)] duration-200 data-[state=open]:animate-in data-[state=open]:fade-in-0 data-[state=closed]:animate-out data-[state=closed]:fade-out-0"
          />
          <DialogPrimitive.Content
            style={{ zIndex: layer }}
            onOpenAutoFocus={() => {
              opener.current = document.activeElement instanceof HTMLElement ? document.activeElement : null;
            }}
            onCloseAutoFocus={(event) => {
              event.preventDefault();
              // The opener can be gone (a deleted connection's pill); then focus stays put.
              if (opener.current?.isConnected) opener.current.focus({ preventScroll: true });
              opener.current = null;
            }}
            className={cn(
              "fixed top-3 right-3 bottom-3 flex w-[min(420px,calc(100vw-24px))] flex-col rounded-[20px] border border-line bg-panel text-foreground shadow-[0_30px_60px_-30px_rgba(23,23,26,0.5)] outline-none",
              "ease-out-strong data-[state=open]:duration-300 data-[state=closed]:duration-200 data-[state=open]:animate-in data-[state=open]:slide-in-from-right-8 data-[state=open]:fade-in-0 data-[state=closed]:animate-out data-[state=closed]:slide-out-to-right-8 data-[state=closed]:fade-out-0 motion-reduce:[--tw-enter-translate-x:0]! motion-reduce:[--tw-exit-translate-x:0]!",
            )}
          >
            <div className="flex items-start gap-3 px-[18px] pt-[18px]">
              {icon}
              <div className="min-w-0 flex-1">
                <DialogPrimitive.Title className="line-clamp-4 break-words type-subheading text-foreground">
                  {title}
                </DialogPrimitive.Title>
                <DialogPrimitive.Description
                  className={descriptionHidden ? "sr-only" : "line-clamp-2 type-body text-faint"}
                >
                  {description}
                </DialogPrimitive.Description>
              </div>
              <DialogPrimitive.Close asChild>
                <AssistantButton variant="text" size="icon" aria-label={translateUi("Close")} className="rounded-[10px] text-faint">
                  <X aria-hidden />
                </AssistantButton>
              </DialogPrimitive.Close>
            </div>
            <div className="min-h-0 flex-1 overflow-y-auto px-[18px] pt-3.5 pb-[18px]">{children}</div>
            {footer !== undefined || footerRef ? (
              <div
                ref={footerRef}
                className="flex flex-wrap items-center gap-2 border-t border-line px-[18px] py-3.5 empty:hidden"
              >
                {footer}
              </div>
            ) : null}
          </DialogPrimitive.Content>
        </DialogPrimitive.Portal>
      </OverlayLayer>
    </DialogPrimitive.Root>
  );
}
