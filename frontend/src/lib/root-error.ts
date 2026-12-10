import { appI18n } from "@/i18n/instance";
import { exceptionClasses } from "../../../shared/crash-report";
import { isAssetLoadError, recoverFromAssetError, retryAfterAssetError } from "./chunk-recovery";

export function describeRootError(error: unknown) {
  // Compare a single snapshot of the name. A custom getter can throw or
  // return a different value on each read.
  try {
    const name: unknown = error instanceof Error ? error.name : "NonError";
    return {
      errorClass: exceptionClasses.find((known) => known === name) ?? "Other",
      asset: isAssetLoadError(error),
    };
  } catch {
    return { errorClass: "Unknown", asset: false };
  }
}

export function rootErrorMessage(asset: boolean) {
  return asset
    ? "NyxID couldn't load part of this page."
    : "NyxID hit an error and stopped showing this page.";
}

export function reloadPage(asset: boolean) {
  if (asset) retryAfterAssetError();
  else window.location.reload();
}

// A failed page can include a broken translation component. The static notice
// reads only eagerly bundled strings and always has the English key to display.
function staticCopy(key: string): string {
  try {
    return appI18n.getResource(document.documentElement.lang, "common", key, { keySeparator: false }) ?? key;
  } catch {
    return key;
  }
}

export function showEmptyRootNotice(error: unknown) {
  const root = document.getElementById("root");
  if (!root || root.hasChildNodes()) return;
  const { asset, errorClass } = describeRootError(error);
  const notice = document.createElement("main");
  notice.className = "min-h-dvh space-y-4 p-8";
  notice.style.backgroundColor = "var(--color-background, Canvas)";
  notice.style.color = "var(--color-foreground, CanvasText)";
  notice.setAttribute("role", "alert");
  const reason = document.createElement("p");
  reason.textContent = staticCopy(rootErrorMessage(asset));
  const detail = document.createElement("p");
  detail.className = "font-mono text-13 text-muted-foreground";
  detail.textContent = errorClass;
  const button = document.createElement("button");
  button.type = "button";
  button.className = "rounded-md border border-input px-3 py-2";
  button.textContent = staticCopy("Reload");
  button.onclick = () => reloadPage(asset);
  notice.append(reason, detail, button);
  root.append(notice);
  if (asset) recoverFromAssetError();
}
