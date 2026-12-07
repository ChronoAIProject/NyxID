import { createContext, useContext } from "react";

// Context follows portals; CSS inheritance does not.
export const OverlayLayerContext = createContext(40);
export const ASSISTANT_OVERLAY_BASE = 80;
// Credits content 130, backdrop 129, descendants 140: above raised panel grandchildren 120.
export const ASSISTANT_CREDITS_OVERLAY_BASE = 120;
export function useOverlayLayer() {
  return useContext(OverlayLayerContext) + 10;
}
