import assert from "node:assert/strict";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { hookHarness } from "./assistantHookTestHarness";
import type { useTranscriptPageAnchor } from "./useTranscriptPageAnchor";

function setupAnchor() {
  let firstKey = "current-page";
  let y = 215;
  const offset = { current: 0 };
  const commands: number[] = [];
  const list = { current: {
    scrollToOffset: ({ offset: next }: { offset: number }) => {
      commands.push(next);
      y += offset.current - next;
      offset.current = next;
    },
  } };
  const frames = new Map<number, () => void>();
  let frameId = 0;
  const h = hookHarness<ReturnType<typeof useTranscriptPageAnchor>>({}, {
    requestAnimationFrame: (callback: () => void) => {
      frames.set(++frameId, callback);
      return frameId;
    },
    cancelAnimationFrame: (id: number) => frames.delete(id),
  });
  const hook = h.load(fileURLToPath(new URL("./useTranscriptPageAnchor.ts", import.meta.url)))
    .useTranscriptPageAnchor as typeof useTranscriptPageAnchor;
  h.mount(() => hook(list as unknown as Parameters<typeof hook>[0], offset, "thread", firstKey, true));
  h.value().register(firstKey, {
    measureInWindow: (receive: (x: number, y: number, width: number, height: number) => void) =>
      receive(0, y, 350, 50),
  } as unknown as Parameters<ReturnType<typeof hook>["register"]>[1]);
  return {
    h, commands, frames,
    changeFirstKey() {
      firstKey = "earlier-page";
      // Native anchoring moved too far after the header and estimated cells changed.
      offset.current = 3145;
      y = -54;
      h.render();
    },
    flushFrames() {
      for (let count = 0; count < 5; count += 1) {
        const current = [...frames.values()];
        frames.clear();
        for (const callback of current) callback();
      }
    },
    get position() { return y; },
  };
}

test("corrects the first message's measured position after native prepend anchoring", (context) => {
  const x = setupAnchor();
  context.after(() => x.h.unmount());
  x.h.value().load(async () => {
    x.changeFirstKey();
    return true;
  });
  x.flushFrames();
  assert.deepEqual(x.commands, [2876]);
  assert.equal(x.position, 215);
  assert.equal(x.frames.size, 0);
});

test("a page with no prepend cannot correct a later unrelated first-row change", async (context) => {
  const x = setupAnchor();
  context.after(() => x.h.unmount());
  x.h.value().load(async () => false);
  await x.h.settle();
  x.changeFirstKey();
  x.flushFrames();
  assert.deepEqual(x.commands, []);
  assert.equal(x.frames.size, 0);
});
