import { Suspense, useState } from "react";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";

vi.mock("@/components/assistant/approvals-view", () => ({ ApprovalsView: () => "Approvals" }));
vi.mock("@/components/assistant/plugins-view", () => ({ PluginsView: () => "Plugins" }));
vi.mock("@/pages/assistant-learn", () => ({ AssistantLearnPage: () => "Learn" }));
vi.mock("@/pages/automations", () => ({ AutomationsPage: () => "Automations" }));
vi.mock("@/pages/machines", () => ({ MachinesPage: () => "Machines" }));
vi.mock("@/pages/machine-setup", () => ({
  MachineSetupPage: () => "Setup",
  MachinePairPage: () => "Pair",
}));

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  vi.resetModules();
});

it("warms each workspace module once across intent, idle and remounts", async () => {
  const frame = vi.fn<(callback: () => void) => void>();
  const idle = vi.fn<(callback: () => void) => void>();
  vi.stubGlobal("requestAnimationFrame", frame);
  vi.stubGlobal("requestIdleCallback", idle);
  const prefetch = vi.spyOn(await import("@/lib/chunk-recovery"), "prefetchChunk");
  const views = await import("./workspace-views");
  views.scheduleWorkspacePrefetch();
  views.scheduleWorkspacePrefetch();
  expect(frame).toHaveBeenCalledOnce();
  expect(idle).not.toHaveBeenCalled();
  frame.mock.calls[0]![0]();
  expect(idle).toHaveBeenCalledOnce();
  expect(prefetch).not.toHaveBeenCalled();
  const link = views.workspaceLinkEvents("plugins");
  link.onPointerEnter();
  link.onFocus();
  expect(prefetch).toHaveBeenCalledOnce();
  idle.mock.calls[0]![0]();
  expect(prefetch).toHaveBeenCalledTimes(6);
  await Promise.all(prefetch.mock.results.map((call) => call.value));
  views.scheduleWorkspacePrefetch();
  link.onFocus();
  expect(frame).toHaveBeenCalledOnce();
  expect(prefetch).toHaveBeenCalledTimes(6);

  render(
    <Suspense fallback="Loading">
      <views.PluginsView />
      <views.MachinePairPage />
      <views.AssistantLearnPage />
    </Suspense>,
  );
  expect(screen.queryByText("Loading")).not.toBeInTheDocument();
  expect(screen.getByText("Plugins", { exact: false })).toBeVisible();
  expect(screen.getByText("Pair", { exact: false })).toBeVisible();
  expect(screen.getByText("Learn", { exact: false })).toBeVisible();
});

it.each([
  ["approvals", "ApprovalsView"],
  ["learn", "AssistantLearnPage"],
] as const)("keeps %s state across a parent rerender after mounting during prefetch", async (view, name) => {
  function Counter() {
    const [count, setCount] = useState(0);
    return <button onClick={() => setCount(count + 1)}>{count}</button>;
  }
  const select = vi.fn(() => Counter);
  const module = { get [name]() { return select(); } };
  let resolve!: (value: typeof module) => void;
  const pending = new Promise<typeof module>((done) => { resolve = done; });
  const prefetch = vi.spyOn(await import("@/lib/chunk-recovery"), "prefetchChunk").mockReturnValueOnce(pending);
  const views = await import("./workspace-views");
  const link = views.workspaceLinkEvents(view);
  link.onFocus();
  expect(prefetch).toHaveBeenCalledOnce();
  link.onPointerEnter();
  expect(prefetch).toHaveBeenCalledOnce();
  const View = views[name];
  function Parent() {
    return <Suspense fallback="Loading"><View /></Suspense>;
  }
  const { rerender } = render(<Parent />);
  expect(screen.getByText("Loading")).toBeVisible();
  await act(async () => { resolve(module); });
  fireEvent.click(screen.getByRole("button", { name: "0" }));
  expect(screen.getByRole("button", { name: "1" })).toBeVisible();
  select.mockClear();
  rerender(<Parent />);
  expect(screen.getByRole("button", { name: "1" })).toBeVisible();
  expect(select).not.toHaveBeenCalled();
});

it("skips idle and intent prefetch when Data Saver is active", async () => {
  vi.stubGlobal("navigator", { connection: { saveData: true } });
  const frame = vi.fn();
  vi.stubGlobal("requestAnimationFrame", frame);
  const prefetch = vi.spyOn(await import("@/lib/chunk-recovery"), "prefetchChunk");
  const views = await import("./workspace-views");
  views.scheduleWorkspacePrefetch();
  views.workspaceLinkEvents("approvals").onFocus();
  views.workspaceLinkEvents("learn").onFocus();
  views.workspaceLinkEvents("learn").onPointerEnter();
  expect(frame).not.toHaveBeenCalled();
  expect(prefetch).not.toHaveBeenCalled();
});

it("falls back to a timer and retries a rejected prefetch on navigation", async () => {
  vi.useFakeTimers();
  vi.stubGlobal("requestAnimationFrame", (callback: () => void) => callback());
  vi.stubGlobal("requestIdleCallback", undefined);
  const prefetch = vi.spyOn(await import("@/lib/chunk-recovery"), "prefetchChunk");
  vi.doMock("@/pages/machines", () => { throw new Error("offline"); });
  vi.doMock("@/pages/assistant-learn", () => { throw new Error("offline"); });
  const views = await import("./workspace-views");
  views.scheduleWorkspacePrefetch();
  expect(prefetch).not.toHaveBeenCalled();
  vi.runOnlyPendingTimers();
  expect(prefetch).toHaveBeenCalledTimes(6);
  const results = await Promise.all(prefetch.mock.results.map((call) => call.value));
  expect(results.filter((value) => value === undefined)).toHaveLength(2);
  vi.useRealTimers();
  vi.doMock("@/pages/machines", () => ({ MachinesPage: () => "Machines" }));
  vi.doMock("@/pages/assistant-learn", () => ({ AssistantLearnPage: () => "Learn" }));
  render(
    <Suspense fallback="Loading">
      <div><views.MachinesPage /></div>
      <div><views.AssistantLearnPage /></div>
    </Suspense>,
  );
  expect(await screen.findByText("Machines")).toBeVisible();
  expect(screen.getByText("Learn")).toBeVisible();
});
