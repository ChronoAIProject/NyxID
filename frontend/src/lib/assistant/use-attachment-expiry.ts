import { useEffect, useState } from "react";

/** Recheck long deadlines after each browser timer interval. */
export function useAttachmentExpiry(expiresAt?: string) {
  const [expired, setExpired] = useState(() => Boolean(expiresAt && Date.parse(expiresAt) <= Date.now()));
  useEffect(() => {
    const deadline = Date.parse(expiresAt ?? "");
    let timer: ReturnType<typeof setTimeout> | undefined;
    const check = () => {
      const remaining = deadline - Date.now();
      setExpired(Number.isFinite(remaining) && remaining <= 0);
      if (remaining > 0) timer = setTimeout(check, Math.min(remaining, 2_147_483_647));
    };
    timer = setTimeout(check, 0);
    return () => clearTimeout(timer);
  }, [expiresAt]);
  return expired;
}
