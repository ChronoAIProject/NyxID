import { createElement, lazy, useState, type ComponentType } from "react";
import { prefetchChunk } from "@/lib/chunk-recovery";

function saveData() {
  return (navigator as Navigator & { connection?: { saveData?: boolean } }).connection?.saveData;
}

function workspaceModule<T>(load: () => Promise<T>) {
  let pending: Promise<T | undefined> | undefined;
  let ready: T | undefined;
  function prefetch() {
    if (saveData() || pending) return;
    pending = prefetchChunk(load).then((module) => {
      ready = module;
      return module;
    });
  }
  function view(select: (module: T) => ComponentType) {
    const LazyView = lazy(async () => {
      pending ??= load();
      const module = (await pending) ?? await load();
      return { default: select(module) };
    });
    return function WorkspaceView() {
      // Keep the mounted type stable when a pending prefetch finishes.
      const [Component] = useState(() => ready ? select(ready) : LazyView);
      return createElement(Component);
    };
  }
  return { prefetch, view };
}

const modules = {
  approvals: workspaceModule(() => import("@/components/assistant/approvals-view")),
  learn: workspaceModule(() => import("@/pages/assistant-learn")),
  plugins: workspaceModule(() => import("@/components/assistant/plugins-view")),
  automations: workspaceModule(() => import("@/pages/automations")),
  machines: workspaceModule(() => import("@/pages/machines")),
  setup: workspaceModule(() => import("@/pages/machine-setup")),
};

export const ApprovalsView = modules.approvals.view((m) => m.ApprovalsView);
export const AssistantLearnPage = modules.learn.view((m) => m.AssistantLearnPage);
export const PluginsView = modules.plugins.view((m) => m.PluginsView);
export const AutomationsPage = modules.automations.view((m) => m.AutomationsPage);
export const MachinesPage = modules.machines.view((m) => m.MachinesPage);
export const MachineSetupPage = modules.setup.view((m) => m.MachineSetupPage);
export const MachinePairPage = modules.setup.view((m) => m.MachinePairPage);

// This page is personal and default-off. Warm its code on navigation intent only.
const workspaces = workspaceModule(() => import("@/pages/assistant_workspaces"));
export const WorkspacesPage = workspaces.view((m) => m.WorkspacesPage);
export const WorkspaceAgentPage = workspaces.view((m) => m.WorkspaceAgentPage);
export const WorkspaceSharePage = workspaces.view((m) => m.WorkspaceSharePage);

export function workspaceLinkEvents(view: keyof typeof modules | "workspaces") {
  const { prefetch } = view === "workspaces" ? workspaces : modules[view];
  return { onPointerEnter: prefetch, onFocus: prefetch };
}

let scheduled = false;
export function scheduleWorkspacePrefetch() {
  if (scheduled || saveData()) return;
  scheduled = true;
  const warm = () => {
    for (const module of Object.values(modules)) module.prefetch();
  };
  requestAnimationFrame(() => {
    if (typeof window.requestIdleCallback === "function") window.requestIdleCallback(warm);
    else window.setTimeout(warm, 0);
  });
}
