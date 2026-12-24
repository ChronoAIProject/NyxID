import "@testing-library/jest-dom/vitest";
import { MotionGlobalConfig } from "motion/react";
import { vi } from "vitest";

// The CI runners are shared and sometimes several times slower than a laptop.
// A test that types through a whole form must not fail there for its speed.
vi.setConfig({ testTimeout: 20_000 });

// Tests assert final states; Motion still runs exits, at zero duration.
MotionGlobalConfig.skipAnimations = true;

// React Hook Form checks the native select size to distinguish the browser's
// initial selection from an edit before mount. happy-dom omits this property.
if (typeof HTMLSelectElement !== "undefined" && !("size" in HTMLSelectElement.prototype)) {
  Object.defineProperty(HTMLSelectElement.prototype, "size", {
    configurable: true,
    get(this: HTMLSelectElement) {
      return Number(this.getAttribute("size")) || 0;
    },
    set(this: HTMLSelectElement, value: number) {
      this.setAttribute("size", String(value));
    },
  });
}

// happy-dom 20.x ships a stub `localStorage` without the Storage API
// methods (it expects a `--localstorage-file` path to enable full
// persistence). We back it with a plain in-memory map so the tests
// and state persist middleware have a real, working localStorage.
const store = new Map<string, string>();
const localStorageMock: Storage = {
  get length() {
    return store.size;
  },
  clear() {
    store.clear();
  },
  getItem(key: string) {
    return store.has(key) ? store.get(key)! : null;
  },
  key(index: number) {
    return Array.from(store.keys())[index] ?? null;
  },
  removeItem(key: string) {
    store.delete(key);
  },
  setItem(key: string, value: string) {
    store.set(key, String(value));
  },
};

Object.defineProperty(globalThis, "localStorage", {
  value: localStorageMock,
  configurable: true,
  writable: true,
});
