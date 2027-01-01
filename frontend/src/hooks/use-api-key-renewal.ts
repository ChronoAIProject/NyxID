import { useEffect, useReducer } from "react";
import { useUiTranslation } from "@/i18n/use-ui-translation";
import { formatDateTime, isPastTimestamp } from "@/lib/utils";
import type { ApiKey } from "@/types/api";

export function useApiKeyRenewal(key: ApiKey | undefined) {
  const { t } = useUiTranslation();
  const app = key?.created_by_app;
  const until = key?.renewable_until;
  const expiry = key?.expires_at;
  const expired = isPastTimestamp(expiry);
  const deadline = app && expired && until && !isPastTimestamp(until) ? until : null;

  // A page can stay open across either boundary. Long windows may span
  // several browser timer intervals.
  const next = app && !expired ? expiry : deadline;
  const [tick, refresh] = useReducer((value: number) => value + 1, 0);
  useEffect(() => {
    if (!next) return;
    const delay = Date.parse(next) - Date.now();
    if (!Number.isFinite(delay)) return;
    const timer = setTimeout(refresh, Math.min(delay, 2_147_483_647));
    return () => clearTimeout(timer);
  }, [next, tick]);

  return {
    expired,
    canRotate: key?.is_active === true && (!app || !expired),
    creator: app ? t("Created by {{creator}}", { creator: app.name }) : null,
    renewal: app && deadline
      ? t("Expired. {{app}} can renew this key until {{date}} only while renewal is enabled for this app.", {
          app: app.name,
          date: formatDateTime(deadline),
        })
      : null,
  };
}
