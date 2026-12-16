import type { ReactNode } from "react";
import { ChevronRight } from "lucide-react";

export const LOGIN_PROVIDER_ROW_CLASS =
  "flex min-h-[46px] w-full cursor-pointer items-center gap-3 rounded-lg border border-border bg-background px-4 py-2 text-left type-row-title text-foreground transition-colors hover:border-border/80 hover:bg-overlay disabled:cursor-not-allowed disabled:opacity-60";

/** Sign-in pages (DESIGN.md "Sign-in pages"): rows of one list box, split by full-width hairlines. */
export const SIGNIN_ROW_CLASS =
  "assistant-ui flex min-h-[46px] w-full cursor-pointer items-center gap-3 px-4 py-2 text-left type-assistant-row-title text-foreground transition-[background-color,transform,translate,scale] duration-150 ease-out-strong hover:bg-overlay active:scale-[0.985] active:duration-100 focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-violet-deep disabled:cursor-not-allowed disabled:opacity-50";

/** The list box that holds sign-in rows. */
export const SIGNIN_LIST_CLASS =
  "overflow-hidden rounded-[14px] border border-line [&>*+*]:border-t [&>*+*]:border-line";

/** One logo button in the row of Google, GitHub and Apple (shown when the email form is on screen). */
export const SIGNIN_TILE_CLASS =
  "assistant-ui grid h-[46px] cursor-pointer place-items-center rounded-[14px] border border-line text-foreground transition-[background-color,transform,translate,scale] duration-150 ease-out-strong hover:bg-overlay active:scale-[0.97] active:duration-100 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-violet-deep disabled:cursor-not-allowed disabled:opacity-50 [&_svg]:size-5";

import { useLoginAppearance, type LoginAppearance } from "./signin-look";

export type { LoginAppearance } from "./signin-look";

export function LoginProviderRow({
  icon,
  label,
  disabled,
  onClick,
  appearance: own,
}: {
  icon: ReactNode;
  label: string;
  disabled?: boolean;
  onClick: () => void;
  appearance?: LoginAppearance;
}) {
  const appearance = useLoginAppearance(own);
  return (
    <button
      type="button"
      onClick={onClick}
      disabled={disabled}
      className={appearance === "signin" ? SIGNIN_ROW_CLASS : LOGIN_PROVIDER_ROW_CLASS}
    >
      <span
        className="flex size-7 shrink-0 items-center justify-center rounded-lg bg-overlay-strong"
        aria-hidden="true"
      >
        {icon}
      </span>
      <span className="min-w-0 flex-1">{label}</span>
      <ChevronRight
        className={appearance === "signin" ? "size-4 shrink-0 text-faint" : "size-4 shrink-0 text-muted-foreground"}
        aria-hidden="true"
      />
    </button>
  );
}
