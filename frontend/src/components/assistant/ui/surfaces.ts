/*
 * Shared assistant surfaces (DESIGN.md "Assistant buttons and boxes").
 * Class strings rather than components, so lists, links and buttons can all
 * take the same surface without an extra wrapper element.
 */

/** A box: white with a soft lift by day, violet-tinted glass by night. */
export const ASSISTANT_BOX =
  "rounded-[14px] border border-transparent bg-box shadow-box dark:backdrop-blur-[18px] dark:backdrop-saturate-[1.4]";

/** Composite the night box tint over the canvas without sampling the backdrop. */
export const ASSISTANT_SOLID_BOX =
  "border border-transparent bg-background bg-linear-to-b from-box to-box shadow-box";

export const PLUGIN_GRID = "grid grid-cols-[repeat(auto-fill,minmax(min(100%,220px),1fr))] gap-3";
export const PLUGIN_CARD =
  `${ASSISTANT_SOLID_BOX} flex min-w-0 flex-col gap-2.5 rounded-2xl p-4 [content-visibility:auto] [contain-intrinsic-block-size:auto_140px]`;

/** A list box: a box whose rows are separated by hairlines. */
export const ASSISTANT_LIST = `${ASSISTANT_BOX} overflow-hidden [&>*+*]:border-t [&>*+*]:border-line`;

/** A dashed hint box for empty states ("Nothing yet…"). */
export const ASSISTANT_QUIET_BOX =
  "rounded-xl border border-dashed border-line-strong px-4 py-3.5 type-secondary text-muted-foreground";

/** Rows inside a box press to 98.5 % and draw their focus ring inside the row. */
export const ASSISTANT_ROW_PRESS =
  "transition-[background-color,transform,translate,scale] duration-150 ease-out-strong active:scale-[0.985] active:duration-100 focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-violet-deep";

/**
 * The day shadow of message boxes and Home's chips at rest: a trace of contact
 * under their one fine border. Short enough not to be cut off by the chips' row.
 */
export const ASSISTANT_CONTACT_SHADOW = "shadow-[0_1px_2px_rgba(23,23,26,0.025)]";

/** The small quiet controls of a row of chips (arrows, Hide): 28px high, 12px text. */
export const ASSISTANT_CHIP_CONTROL =
  "h-7 min-w-7 rounded-md text-12 text-faint [&_svg]:size-3.5";

/** The light scrim behind an assistant side panel (no blur), shared by every right-hand panel. */
export const ASSISTANT_PANEL_SCRIM = "backdrop-blur-none bg-[rgba(23,23,26,0.16)]";

/**
 * The one content column of the Assistant: Home, chats, crews and every
 * workspace page share the person's saved width (`ChatContentLayout`).
 */
export const ASSISTANT_CONTENT_WIDTH = "mx-auto w-full max-w-[var(--chat-content-width,758px)]";
