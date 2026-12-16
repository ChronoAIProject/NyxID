// Native Modals cover the window even when their React roots differ (headers,
// screen content and portals). Keep only process-local presentation identities.
const surfaces = new Set<object>();
const listeners = new Set<() => void>();
let snapshot = { covered: false };

function publish() {
  // Identity fences native reads even if an overlay opens and closes in one batch.
  snapshot = { covered: surfaces.size > 0 };
  for (const listener of listeners) listener();
}

export const launchSurfaceState = {
  getSnapshot: () => snapshot,
  subscribe(listener: () => void) {
    listeners.add(listener);
    return () => {
      listeners.delete(listener);
    };
  },
  cover() {
    const identity = {};
    surfaces.add(identity);
    publish();
    return () => {
      if (surfaces.delete(identity)) publish();
    };
  },
};
