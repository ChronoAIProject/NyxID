import { useEffect, useReducer, useState, type ReactNode } from "react";
import { Link } from "@tanstack/react-router";
import { X } from "lucide-react";
import { useAccountPanel } from "@/hooks/use-account-panel";
import type { CreditStatus } from "@/hooks/use-credit-notice";
import { translateUi, useUiTranslation } from "@/i18n/use-ui-translation";
import { formatExactCredits } from "@/lib/credits";
import { BANNER_DESTRUCTIVE, BANNER_FRAME, BANNER_NEUTRAL } from "@/lib/assistant/banner";
import { cn } from "@/lib/utils";

export function CreditActions({ ownKey }: { ownKey: boolean }) {
  useUiTranslation();
  const panel = useAccountPanel();
  return <div className="flex flex-wrap items-center gap-x-3 type-action-link">
    <button type="button" className="min-h-6 underline" onClick={() => void panel.open("billing", {
      panelTab: "billing", panelSection: "billing/topup",
    })}>{translateUi("Add credits")}</button>
    {ownKey && <Link className="inline-flex min-h-6 items-center underline" to="/assistant"
      search={{ agent: "nyxbot", details: "overview" }}>{translateUi("Use your own model key")}</Link>}
  </div>;
}

const day = 86_400_000;
const fallback = new Map<string, string>();

function dismissal(key: string) {
  try {
    const stored = JSON.parse(fallback.get(key) ?? localStorage.getItem(key) ?? "null");
    if (typeof stored?.until === "number") return stored as { level: string; until: number };
  } catch {
    return JSON.parse(fallback.get(key) ?? "null") as { level: string; until: number } | null;
  }
}

export function CreditNotice({ person, status, children }: {
  person?: string;
  status?: CreditStatus | null;
  children?: ReactNode;
}) {
  useUiTranslation();
  const key = `nyxbot-credit-dismissal:${person}`;
  const [now, setNow] = useState(Date.now);
  const [, refresh] = useReducer((count) => count + 1, 0);
  const level = status?.level;
  const saved = dismissal(key);
  const until = saved && saved.level === level ? saved.until : 0;
  useEffect(() => {
    if (level && saved && saved.level !== level) {
      fallback.delete(key);
      try { localStorage.removeItem(key); } catch { /* Optional storage. */ }
    }
    const remaining = until - Date.now();
    if (until <= now) return;
    const timer = window.setTimeout(() => setNow(Date.now()), remaining);
    return () => window.clearTimeout(timer);
  }, [key, level, saved, now, until]);

  if (!person || !status || !level || level === "sufficient" || until > now) return children ?? null;
  if (level === "low" && (!status.available || !(Number(status.available) > 0))) return children ?? null;
  return <div role="status" className={cn("mb-2 flex items-start gap-2", BANNER_FRAME,
    level === "exhausted" ? BANNER_DESTRUCTIVE : BANNER_NEUTRAL)}>
    <div className="flex min-w-0 flex-1 flex-wrap items-center gap-x-3">
      <span>{level === "exhausted" ? translateUi("You're out of credits")
        : translateUi("Your credits are running low ({{amount}} left)", { amount: formatExactCredits(status.available!) })}</span>
      <CreditActions ownKey={status.own_key} />
    </div>
    <button type="button" aria-label={translateUi("Dismiss")} className="grid size-6 shrink-0 place-items-center rounded hover:bg-muted"
      onClick={() => {
        // Store only the fixed level name and expiry; never the observed amount.
        const value = JSON.stringify({ level: level === "exhausted" ? "exhausted" : "low", until: Date.now() + day });
        try { localStorage.setItem(key, value); fallback.delete(key); } catch { fallback.set(key, value); }
        refresh();
      }}><X aria-hidden className="size-4" /></button>
  </div>;
}
