// A browser timer may wake early or reach its maximum delay before the
// deadline. Re-arm it independently of React, even if the clock hasn't moved.
export function scheduleDeadline(deadline: number, update: (now: number) => void, tick?: number) {
  const delay = (now: number) =>
    Math.min(2_147_483_647, tick ?? Infinity, Math.max(0, deadline - now));
  function check() {
    const now = Date.now();
    if (now < deadline) timer = window.setTimeout(check, delay(now));
    if (tick || now >= deadline) update(now);
  }
  let timer = window.setTimeout(check, delay(Date.now()));
  return () => window.clearTimeout(timer);
}
