import { useContext, useRef, useState, type ReactNode } from "react";
import { ChevronDown, MessagesSquare } from "lucide-react";
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover";
import { translateUi, useUiTranslation } from "@/i18n/use-ui-translation";
import { cn } from "@/lib/utils";
import { AssistantThreadsSlotContext } from "./assistant-threads-context";
import { AssistantButton } from "./ui/button";
import { ASSISTANT_MENU, ASSISTANT_MENU_OVERLAP, growFromTrigger } from "./ui/menu-motion";

/** The chat header's place for the open agent's "Threads" menu; empty until the sidebar fills it. */
export function AssistantThreadsSlot() {
  const register = useContext(AssistantThreadsSlotContext);
  return register ? <div ref={register} data-thread-menu-slot="" className="flex shrink-0 empty:hidden" /> : null;
}

function MenuBody({ close, children }: { readonly close: () => void; readonly children: (close: () => void) => ReactNode }) {
  return children(close);
}

/**
 * A chat header menu (DESIGN.md "Chat heading"): a text button with a chevron
 * that a panel grows out of, on the solid popover surface. An agent's chat
 * lists its threads here and a crew's chat its members. In the compact header
 * only the icons show. `children` gets a function that closes the panel.
 */
export function ChatHeaderMenu({
  label,
  title,
  icon,
  unread = false,
  className,
  children,
}: {
  /** The button's visible word. */
  readonly label: string;
  /** What the menu lists, for assistive technology; starts with `label`. */
  readonly title: string;
  readonly icon?: ReactNode;
  readonly unread?: boolean;
  readonly className?: string;
  readonly children: (close: () => void) => ReactNode;
}) {
  useUiTranslation();
  const [open, setOpen] = useState(false);
  const panel = useRef<HTMLDivElement>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  /** An item was chosen; its page, dialog or drawer takes focus from here on. */
  const chosen = useRef(false);
  const close = () => {
    chosen.current = true;
    // A dialog or drawer opened by the item hands focus back to this button.
    trigger.current?.focus({ preventScroll: true });
    setOpen(false);
  };
  return (
    <Popover open={open} onOpenChange={setOpen}>
      <PopoverTrigger asChild>
        <AssistantButton
          ref={trigger}
          variant="text"
          title={title}
          aria-label={unread ? translateUi("{{title}}, unread", { title }) : title}
          className="relative data-[state=open]:bg-overlay data-[state=open]:text-foreground"
        >
          {icon ?? <MessagesSquare aria-hidden="true" />}
          <span className="[[data-compact=true]_&]:sr-only">{label}</span>
          <ChevronDown aria-hidden="true" className="opacity-70" />
          {unread ? (
            <span aria-hidden="true" data-unread-marker="" className="absolute top-1 left-5 size-1.5 rounded-full bg-primary ring-2 ring-background" />
          ) : null}
        </AssistantButton>
      </PopoverTrigger>
      <PopoverContent
        ref={panel}
        align="end"
        sideOffset={ASSISTANT_MENU_OVERLAP}
        collisionPadding={12}
        aria-label={title}
        data-chat-header-menu=""
        onAnimationStart={growFromTrigger}
        className={cn(
          ASSISTANT_MENU,
          "flex max-h-[min(560px,var(--radix-popover-content-available-height))] w-[min(360px,calc(100vw-24px))] flex-col overflow-hidden rounded-[14px] p-0",
          className,
        )}
        onOpenAutoFocus={(event) => {
          chosen.current = false;
          // Search is where the keyboard starts; on touch it would raise the
          // on-screen keyboard over the list.
          event.preventDefault();
          const search = window.matchMedia?.("(hover: none)").matches ? null
            : panel.current?.querySelector<HTMLElement>('input[type="search"]');
          (search ?? panel.current)?.focus({ preventScroll: true });
        }}
        onCloseAutoFocus={(event) => {
          if (chosen.current) event.preventDefault();
        }}
        onEscapeKeyDown={(event) => {
          // Escape in a rename form cancels the rename, not the menu.
          if (event.target instanceof Element && event.target.closest("form")) event.preventDefault();
        }}
      >
        <MenuBody close={close}>{children}</MenuBody>
      </PopoverContent>
    </Popover>
  );
}
