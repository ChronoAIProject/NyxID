import type { AnyRouter } from "@tanstack/react-router";
import { useConsentStore } from "@/stores/consent-store";
import { capturePageview, isTelemetryActive, isSensitivePath, isWebPageviewOffered } from "./telemetry";
import type { WebPageviewRoute } from "./web-pageview-routes";

interface Visit {
  pathname: string;
  accountId: string;
  epoch: string | undefined;
  pageviewGeneration: number;
}

interface PageviewOptions {
  ready: () => boolean;
  resolve: (pathname: string, fullPath: string) => WebPageviewRoute | undefined;
  initiallyLoaded?: boolean;
}

function normalizedPath(pathname: string): string {
  return pathname.replace(/\/$/, "") || "/";
}

/** One observer per browser entry, including entries hydrated from static HTML. */
export function observeWebPageviews(router: AnyRouter, options: PageviewOptions): () => void {
  let visit: Visit | undefined;
  let resolved = options.initiallyLoaded ? router.state.location : undefined;

  function observe() {
    if (!resolved || router.state.isLoading || router.state.location !== resolved) return;
    const browserPath = window.location.pathname;
    const pathname = normalizedPath(browserPath);
    if (pathname !== normalizedPath(router.history.location.pathname)) return;
    const matches = router.state.matches;
    const blocked = matches.find((match) => match.status !== "success" || match._notFound);
    if (blocked) {
      if (blocked.status === "error" || blocked.status === "notFound" || blocked._notFound) {
        visit = undefined;
      }
      return;
    }

    // A redirect can leave its status code on the router after the target
    // succeeds. The completed leaf must belong to this location.
    const leaf = matches.at(-1);
    if (!leaf) return;
    const matchedPath = normalizedPath(leaf.pathname);
    if (matchedPath !== pathname && matchedPath !== normalizedPath(resolved.pathname)) return;
    if (pathname !== visit?.pathname) visit = undefined;

    const eligible = !isSensitivePath(pathname) ? options.resolve(browserPath, leaf.fullPath) : undefined;
    const { accountId, epoch, pendingWebPageviewChoice, webPageviewGeneration } = useConsentStore.getState();
    if (!eligible || !options.ready() || !isTelemetryActive() || !isWebPageviewOffered() || pendingWebPageviewChoice !== null) {
      visit = undefined;
      return;
    }

    if (!accountId || (visit?.accountId === accountId && visit.epoch === epoch
        && visit.pageviewGeneration === webPageviewGeneration)) return;
    visit = { pathname, accountId, epoch, pageviewGeneration: webPageviewGeneration };
    void capturePageview(eligible);
  }

  const refresh = () => queueMicrotask(observe);
  router.subscribe("onResolved", ({ toLocation }) => {
    resolved = toLocation;
    observe();
  });
  window.addEventListener("pageshow", (event) => {
    if (event.persisted) {
      visit = undefined;
      refresh();
    }
  });
  return refresh;
}
