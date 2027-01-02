import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { translateUi as t } from "@/i18n/use-ui-translation";
import { AssistantButton, type AssistantButtonProps } from "./ui/button";

export function DecisionButton({ review, ...props }: AssistantButtonProps & { review: boolean | undefined }) {
  return review ? <FreshPress {...props} /> : <AssistantButton {...props} />;
}

function FreshPress({ onClick, disabled, ...props }: AssistantButtonProps) {
  const button = useRef<HTMLButtonElement>(null);
  const [ready, setReady] = useState(false);
  const pressed = useRef<"pointer" | "keyboard" | null>(null);
  const stable = useRef("");
  const restart = useRef<() => void>(undefined);

  useLayoutEffect(() => {
    const target = button.current!;
    const details = target.closest("[data-review-actions]")!;
    let visible = false;
    let timer: number;
    function reset() {
      pressed.current = null;
      stable.current = "";
      setReady(false);
      window.clearTimeout(timer);
      const start = position(target);
      if (!disabled && visible && start) {
        timer = window.setTimeout(() => {
          if (position(target) !== start) return reset();
          stable.current = start;
          setReady(true);
        }, 350);
      }
    }
    restart.current = reset;
    const observer = new IntersectionObserver(entries => {
      visible = entries.at(-1)?.intersectionRatio === 1;
      reset();
    }, { threshold: 1 });
    observer.observe(details);
    const size = new ResizeObserver(reset);
    size.observe(details);
    size.observe(target);
    const events = new AbortController();
    const { signal } = events;
    window.addEventListener("blur", reset, { signal });
    window.addEventListener("focus", reset, { signal });
    window.addEventListener("resize", reset, { signal });
    window.addEventListener("scroll", reset, { capture: true, signal });
    window.visualViewport?.addEventListener("resize", reset, { signal });
    window.visualViewport?.addEventListener("scroll", reset, { signal });
    document.addEventListener("visibilitychange", reset, { signal });
    reset();
    return () => {
      window.clearTimeout(timer);
      observer.disconnect();
      size.disconnect();
      events.abort();
    };
  }, [disabled]);

  function settled() {
    if (ready && stable.current && stable.current === position(button.current!)) return true;
    restart.current?.();
    return false;
  }

  return <AssistantButton {...props} ref={button} disabled={disabled} aria-disabled={!ready || disabled}
    className="aria-disabled:opacity-35 active:scale-100"
    onPointerDown={e => {
      pressed.current = e.isTrusted && e.button === 0 && e.isPrimary && settled() ? "pointer" : null;
    }}
    onPointerCancel={() => { pressed.current = null; }}
    onBlur={() => { pressed.current = null; }}
    onKeyDown={e => {
      pressed.current = e.isTrusted && !e.repeat && (e.key === "Enter" || e.key === " ") && settled() ? "keyboard" : null;
    }}
    onClick={e => {
      const press = pressed.current;
      pressed.current = null;
      if (e.isTrusted && press === (e.detail ? "pointer" : "keyboard") && settled()) onClick?.(e);
    }} />;
}

function position(button: HTMLButtonElement) {
  if (!document.hasFocus() || document.hidden || window.top !== window.self) return "";
  const end = button.closest("[data-review-actions]")!.getBoundingClientRect();
  const rect = button.getBoundingClientRect();
  const viewport = window.visualViewport;
  const left = viewport?.offsetLeft ?? 0;
  const top = viewport?.offsetTop ?? 0;
  if (end.top < top || end.left < left || end.right > left + (viewport?.width ?? innerWidth) ||
      end.bottom > top + (viewport?.height ?? innerHeight) ||
      !button.contains(document.elementFromPoint(rect.x + rect.width / 2, rect.y + rect.height / 2))) return "";
  return [window.screenX, window.screenY, window.innerWidth, window.innerHeight, end.x, end.y, end.width, end.height, rect.x, rect.y, rect.width, rect.height].join(",");
}

export function PopupDone({ message }: { message?: string }) {
  const attempted = useRef(false);
  useEffect(() => {
    if (attempted.current) return;
    attempted.current = true;
    try { window.close(); } catch { return; }
  }, []);
  return <p role="status">{message ?? t("Done. You can close this window.")}</p>;
}
