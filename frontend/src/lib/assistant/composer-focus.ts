import { useEffect, useEffectEvent, useRef, useSyncExternalStore } from "react";
import { HOME_DRAFT_KEY, useAssistantDraftStore } from "@/stores/assistant-draft-store";

/**
 * Whether the composer may take focus without being asked to.
 *
 * On a touch device, focusing a textarea raises the on-screen keyboard over
 * half the screen. Opening a conversation to read it is the common case there,
 * so autofocus would cost a dismiss on nearly every visit; a pointer is the
 * closest available proxy for "typing is cheap here".
 */
export function autoFocusAllowed(): boolean {
  if (typeof window === "undefined") return false;
  // No matchMedia (jsdom, older engines) means no evidence of a touch device.
  if (typeof window.matchMedia !== "function") return true;
  return !window.matchMedia("(pointer: coarse)").matches;
}

/*
 * New chat and the logo ask Home's composer for the caret. The person may press
 * them on another page, so the request waits here until Home is on screen; Home
 * answers it once. It lives only as long as the page, so loading or reloading
 * Home never takes focus by itself.
 */
type HomeRequest = "focus" | "clear";
let waiting: HomeRequest | null = null;
const listeners = new Set<() => void>();
function setWaiting(next: HomeRequest | null) {
  if (waiting === next) return;
  waiting = next;
  for (const listener of listeners) listener();
}
function subscribe(listener: () => void) {
  listeners.add(listener);
  return () => { listeners.delete(listener); };
}

/** The logo: go to Home and write there. What was typed stays. */
export function requestHomeFocus(): void {
  setWaiting(waiting ?? "focus");
}

/**
 * New chat: like the logo, but cancels the message Home was holding. Only
 * Home's own draft goes; every other agent, crew and thread keeps its draft.
 * Call before navigating, so Home never shows the old text on the way in.
 */
export function requestNewChat(): void {
  const { ownerUserId, clearDraft } = useAssistantDraftStore.getState();
  if (ownerUserId) clearDraft(ownerUserId, HOME_DRAFT_KEY);
  setWaiting("clear");
}

/** Home took the request. */
export function answerHomeRequest(): void {
  setWaiting(null);
}

/** What Home's composer is still asked for, if anything. */
export function useHomeRequest(): HomeRequest | null {
  return useSyncExternalStore(subscribe, () => waiting, () => null);
}

/** Runs `act` each time the page bumps `request`, but not for the value found on mount. */
export function useOnRequest(request: number | undefined, act: () => void) {
  const seen = useRef(request);
  const run = useEffectEvent(act);
  useEffect(() => {
    if (seen.current === request) return;
    seen.current = request;
    run();
  }, [request]);
}
