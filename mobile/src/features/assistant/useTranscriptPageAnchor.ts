import { useCallback, useEffect, useRef, type RefObject } from "react";
import type { FlatList, View } from "react-native";
import type { TranscriptMessage } from "./AssistantTranscriptRow";

type PageAnchor = {
  list: FlatList<TranscriptMessage>;
  key: string;
  y: number;
};

export function useTranscriptPageAnchor(
  list: RefObject<FlatList<TranscriptMessage> | null>,
  offset: RefObject<number>,
  scope: string | undefined,
  firstKey: string | undefined,
  focused: boolean,
) {
  const cells = useRef(new Map<string, View>());
  const anchor = useRef<PageAnchor | undefined>(undefined);
  const revision = useRef(0);
  const register = useCallback((key: string, view: View | null) => {
    if (view) cells.current.set(key, view);
    else cells.current.delete(key);
  }, []);
  const cancel = useCallback(() => {
    revision.current += 1;
    anchor.current = undefined;
  }, []);

  useEffect(() => cancel, [cancel, scope, focused]);

  useEffect(() => {
    const reading = anchor.current;
    if (!focused || !reading || !firstKey || firstKey === reading.key) return;
    let frame: number;
    let stopped = false;
    let attempts = 0;
    let previousOffset: number | undefined;

    function correct() {
      if (stopped || !reading || anchor.current !== reading || list.current !== reading.list) return;
      if (attempts++ === 10) {
        cancel();
        return;
      }
      const view = cells.current.get(reading.key);
      if (!view) {
        frame = requestAnimationFrame(correct);
        return;
      }
      view.measureInWindow((_x, y, _width, height) => {
        if (stopped || anchor.current !== reading || list.current !== reading.list) return;
        const currentOffset = offset.current;
        // Wait for the native anchoring scroll event before adjusting the rest.
        if (height > 0 && currentOffset === previousOffset) {
          const delta = y - reading.y;
          if (Math.abs(delta) <= 1) {
            cancel();
            return;
          }
          reading.list.scrollToOffset({ offset: Math.max(0, currentOffset + delta), animated: false });
        }
        previousOffset = currentOffset;
        frame = requestAnimationFrame(correct);
      });
    }
    frame = requestAnimationFrame(correct);
    return () => {
      stopped = true;
      cancelAnimationFrame(frame);
    };
  }, [cancel, firstKey, focused, list, offset]);

  function load(loadOlder: () => Promise<boolean>) {
    cancel();
    const currentList = list.current;
    const view = firstKey && cells.current.get(firstKey);
    if (!currentList || !firstKey || !view) return void loadOlder();
    const request = revision.current;
    view.measureInWindow((_x, y, _width, height) => {
      if (revision.current !== request || list.current !== currentList) return;
      if (height > 0) anchor.current = { list: currentList, key: firstKey, y };
      void loadOlder().then((prepended) => {
        if (!prepended && revision.current === request) cancel();
      });
    });
  }
  return { register, load, cancel };
}
