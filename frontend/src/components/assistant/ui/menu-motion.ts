import type { AnimationEvent } from "react";
import "./menu-motion.css";

/** On the content of a menu or popover that opens out of its trigger; pair with `growFromTrigger`. */
export const ASSISTANT_MENU = "assistant-menu";

/** On the content of a select in a creation window: the list opens over its field. */
export const ASSISTANT_SELECT = "assistant-menu assistant-menu-over";

/**
 * `sideOffset` of a menu or popover: it laps over the trigger's edge, so the
 * two read as one piece. Less than a menu's padding, because Radix picks the
 * menu item that the opening press is released on.
 */
export const ASSISTANT_MENU_OVERLAP = -4;

/**
 * Aims the growth at the middle of the trigger, wherever collisions moved the
 * menu. Radix places the wrapper before it lets the animation start, and the
 * wrapper itself is never scaled, so its box is the menu's final one.
 */
export function growFromTrigger({ target, currentTarget: menu }: AnimationEvent<HTMLElement>) {
  if (target !== menu || menu.dataset.state !== "open" || !menu.id) return;
  const trigger = document.querySelector(`[aria-controls="${CSS.escape(menu.id)}"]`);
  const place = menu.parentElement;
  if (!trigger || !place) return;
  const from = trigger.getBoundingClientRect();
  const box = place.getBoundingClientRect();
  menu.style.setProperty("--menu-origin", `${from.x + from.width / 2 - box.x}px ${from.y + from.height / 2 - box.y}px`);
}
