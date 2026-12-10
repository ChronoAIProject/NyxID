import { useUiTranslation } from "@/i18n/use-ui-translation";
import { getFormattingLocale } from "@/lib/formatting-locale";
import { cn } from "@/lib/utils";
import type { ReactNode } from "react";
import { AssistantButton } from "./ui/button";
import { ASSISTANT_QUIET_BOX } from "./ui/surfaces";

/**
 * A Home section (DESIGN.md "Assistant Home"): a Host Grotesk
 * heading with an optional faint count, and a text action pulled out by its
 * own padding so its text meets the box edge below.
 */
export function Section({
  id,
  title,
  count,
  action,
  children,
}: {
  readonly id: string;
  readonly title: string;
  readonly count?: number;
  readonly action?: ReactNode;
  readonly children?: ReactNode;
}) {
  useUiTranslation();
  return (
    <section aria-labelledby={id} data-tour={id}>
      <div className="mb-2.5 flex min-h-8 items-center gap-2">
        <h2 id={id} className="type-assistant-section text-foreground">
          {title}
        </h2>
        {count !== undefined ? <span className="type-meta tabular-nums text-faint">{count.toLocaleString(getFormattingLocale())}</span> : null}
        {action ? <span className="ml-auto flex items-center">{action}</span> : null}
      </div>
      {children}
    </section>
  );
}

export type WorkspacePath = "/assistant/automations" | "/assistant/approvals";

/**
 * A heading-row link to another workspace page. It keeps a real address (Tab
 * reaches it, middle-click opens a tab) and hands plain clicks to the router.
 */
export function HeadingLink({
  to,
  onNavigate,
  children,
}: {
  readonly to: WorkspacePath;
  readonly onNavigate?: (to: WorkspacePath) => void;
  readonly children: ReactNode;
}) {
  return (
    <HeadingAction asChild>
      <a
        href={to}
        onClick={(event) => {
          if (!onNavigate || event.defaultPrevented || event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
          event.preventDefault();
          onNavigate(to);
        }}
      >
        {children}
      </a>
    </HeadingAction>
  );
}

/** A heading-row text button whose text, not its hover fill, meets the box edge. */
export function HeadingAction(props: React.ComponentProps<typeof AssistantButton>) {
  return <AssistantButton variant="text" {...props} className={cn("-mr-[9px]", props.className)} />;
}

export function Quiet({ children }: { readonly children: ReactNode }) {
  useUiTranslation();
  return <p className={ASSISTANT_QUIET_BOX}>{children}</p>;
}

export function MoreButton({
  onClick,
  disabled,
  children,
}: {
  readonly onClick: () => void;
  readonly disabled?: boolean;
  readonly children: ReactNode;
}) {
  useUiTranslation();
  return (
    <button
      type="button"
      onClick={onClick}
      disabled={disabled}
      className="assistant-ui w-full px-4 py-2.5 text-left type-secondary text-faint transition-colors hover:bg-overlay hover:text-foreground focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-violet-deep"
    >
      {children}
    </button>
  );
}
