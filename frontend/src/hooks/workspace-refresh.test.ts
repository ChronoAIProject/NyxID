import { QueryClient } from "@tanstack/react-query";
import { expect, it, vi } from "vitest";
import { changes, workspaceRefresh } from "./workspace-refresh";

it("refreshes versions on contract changes and run details on the corresponding item update", () => {
  vi.useFakeTimers();
  const client = new QueryClient();
  const account = ["assistant-workspaces", "person", 2];
  const refresh = workspaceRefresh(client, account, "workspace", () => false);
  const item = "wrk_00000000000000000000000001";
  const other = "wrk_00000000000000000000000002";
  const key = (view: string, id?: string) => [...account, "workspace", view, id];
  const list = ["contracts", "contract", "contract_versions", "contract_version"];
  const run = ["contract_run", "contract_graph", "contract_history"];
  try {
    for (const view of [...list, "built_in_contracts"]) client.setQueryData(key(view), {});
    for (const view of run) for (const id of [item, other]) client.setQueryData(key(view, id), {});
    expect(changes('[{"kind":"contract.changed","item":"bad"}]')).toBeUndefined();
    refresh.request(changes('[{"kind":"contract.changed"}]'));
    vi.advanceTimersByTime(200);
    for (const view of list) expect(client.getQueryState(key(view))?.isInvalidated).toBe(true);
    expect(client.getQueryState(key("built_in_contracts"))?.isInvalidated).toBe(false);
    for (const view of run) expect(client.getQueryState(key(view, item))?.isInvalidated).toBe(false);
    refresh.request(changes(JSON.stringify([{ kind: "work_item.updated", item, status: "working" }])));
    vi.advanceTimersByTime(200);
    for (const view of run) {
      expect(client.getQueryState(key(view, item))?.isInvalidated).toBe(true);
      expect(client.getQueryState(key(view, other))?.isInvalidated).toBe(false);
    }
  } finally {
    refresh.clear();
    client.clear();
    vi.useRealTimers();
  }
});
