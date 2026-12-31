import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { useLayoutEffect, useRef, useState } from "react";
import type { QueryClient } from "@tanstack/react-query";
import { RefreshCw, X } from "lucide-react";
import { Button } from "@/components/ui/button";
import { useBuildUpdates } from "@/hooks/use-build-updates";

/** The gap under the notice (20px) and a little space above it. */
const NOTICE_MARGIN = 32;

export function BuildUpdateBanner({ ready, queryClient }: {
  readonly ready: boolean;
  readonly queryClient: QueryClient;
}) {
  useUiTranslation();
  const { buildId, available, refresh } = useBuildUpdates(ready, queryClient);
  const [dismissedBuildId, setDismissedBuildId] = useState<string>();
  const [applying, setApplying] = useState(false);
  const [failedBuildId, setFailedBuildId] = useState<string>();

  async function apply() {
    setApplying(true);
    const applied = await refresh();
    setFailedBuildId(applied ? undefined : buildId);
    setApplying(false);
  }

  const shown = available && dismissedBuildId !== buildId;
  const notice = useRef<HTMLDivElement>(null);
  // Pages that end with links people need (Terms, Privacy) keep this much
  // space free at the bottom, so the notice never covers them.
  useLayoutEffect(() => {
    const element = notice.current;
    if (!shown || !element) return;
    const root = document.documentElement.style;
    const measure = () => root.setProperty("--update-notice-space", `${Math.ceil(element.offsetHeight) + NOTICE_MARGIN}px`);
    measure();
    const observer = typeof ResizeObserver === "undefined" ? null : new ResizeObserver(measure);
    observer?.observe(element);
    return () => {
      observer?.disconnect();
      root.removeProperty("--update-notice-space");
    };
  }, [shown]);

  if (!shown) return null;
  return (
    <div className="pointer-events-none fixed inset-x-0 bottom-[calc(1.25rem+var(--sab,0px))] z-50 flex justify-center px-4">
      <div ref={notice} role="status" aria-live="polite" className="pointer-events-auto flex max-w-xl flex-wrap items-center justify-end gap-3 rounded-xl border border-border bg-popover p-3 text-14 text-popover-foreground shadow-lg">
        <RefreshCw className="size-4 shrink-0 text-primary" aria-hidden="true" />
        <div className="min-w-40 flex-1">
          <p className="font-medium">{translateUi("A new version of NyxID is ready.")}</p>
          <p className="text-13 text-muted-foreground">
            {failedBuildId === buildId ? translateUi("The update is still being deployed. Please try again shortly.") : translateUi("You can keep working. Save your changes before refreshing.")}
          </p>
        </div>
        <div className="flex shrink-0 items-center gap-1">
          <Button size="sm" variant="primary" isLoading={applying} onClick={() => void apply()}>{translateUi("Refresh")}</Button>
          <Button size="icon" variant="ghost" aria-label={translateUi("Dismiss update banner")} onClick={() => setDismissedBuildId(buildId)}>
            <X className="size-3" aria-hidden="true" />
          </Button>
        </div>
      </div>
    </div>
  );
}
