import "@/i18n";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, render, screen, within, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, expect, it, vi } from "vitest";
import { useAdminWorkspaceDeletion } from "@/components/shared/workspace-account-deletion";
import { WorkspaceErasures } from "./workspace-erasures";

const config = vi.hoisted(() => ({ isLoading: false, data: {} as { workspace_erasure_enabled?: boolean } }));
vi.mock("@/hooks/use-public-config", () => ({ usePublicConfig: () => config }));

const id = "82d2399c-e007-43dd-9301-a88598d49f44";
const subject = "50ac8b8e-e6b2-4623-9766-aaf410c662ff";
const member = "mem_" + "0".repeat(26);
const account = "e993b006-ce79-4059-9563-ca9c1f84ff93";
const place = { workspace_id: "wsp_" + "1".repeat(26), member_id: member, needs: "new_owner", active: true };
const queue = {
  items: [{ id, subject, deadline: 30 * 86400000, state: "check_needed", waiting: false, notice_open: true, notice_due: true, choices: [] }],
  more: false, unchecked: 3, cannot_check: 1, now: 25 * 86400000, oldest: 0, notice_unchecked: id,
};
function Review() {
  const { content, blocked, body } = useAdminWorkspaceDeletion(true, subject);
  return <>{content}<button disabled={blocked}>Delete</button><output>{JSON.stringify(body)}</output></>;
}
function show(preview: unknown, deleting = false, batches: unknown[] = [], enabled = true) {
  if (enabled) config.data.workspace_erasure_enabled = true;
  else delete config.data.workspace_erasure_enabled;
  const calls: Record<string, unknown>[] = [];
  vi.stubGlobal("fetch", async (_: string, init: RequestInit) => {
    if (!init.body) return Response.json(queue);
    const body = JSON.parse(String(init.body));
    calls.push(body);
    if (body.action === "preview") return Response.json(preview);
    if (body.action === "erase") return Response.json(batches.shift() ?? { items: [], partial: false, waiting: true });
    if (body.action === "continue") return Response.json({ items: [], partial: false, closed: true });
    if (body.action === "check") return Response.json({ missing_role: "cleanup" });
    return Response.json({ ok: true });
  });
  render(<QueryClientProvider client={new QueryClient()}>
    {deleting ? <Review /> : <WorkspaceErasures actor="admin" />}
  </QueryClientProvider>);
  return calls;
}
afterEach(() => { cleanup(); config.isLoading = false; vi.unstubAllGlobals(); });

it("waits for the deployment setting before allowing confirmation", () => {
  config.isLoading = true;
  const calls = show(null, true, [], false);
  expect(screen.getByRole("button", { name: "Delete" })).toBeDisabled();
  expect(calls).toEqual([]);
});

it("omits the admin preview and body on an unconfigured or older server", () => {
  const calls = show(null, true, [], false);
  expect(screen.getByRole("button", { name: "Delete" })).toBeEnabled();
  expect(screen.getByRole("status")).toBeEmptyDOMElement();
  expect(calls).toEqual([]);
});

it("keeps admin deletion available and names a missing operator role", async () => {
  show({ items: [], partial: true, missing_role: "cleanup" }, true);
  expect(await screen.findByRole("alert")).toHaveTextContent("cleanup");
  expect(screen.getByRole("button")).toBeEnabled();
  expect(screen.getByRole("status")).toHaveTextContent('"partial":true');
});

it("accepts a named account during admin deletion without inventing a successor", async () => {
  show({ items: [place], partial: false }, true);
  const input = await screen.findByRole("textbox");
  expect(input).toHaveValue("");
  await userEvent.type(input, account);
  expect(screen.getByRole("status")).toHaveTextContent(account);
  expect(screen.getByRole("button")).toBeEnabled();
});

it("shows the backlog, missing IDs and notices without checking accounts automatically", async () => {
  const calls = show(null);
  expect(await screen.findByText("3 deleted accounts not checked yet")).toBeVisible();
  expect(screen.getByText(/oldest deletion.*25/)).toBeVisible();
  expect(screen.getByText(/cannot be checked/)).toBeVisible();
  expect(calls).toHaveLength(0);
  await userEvent.click(screen.getAllByRole("button", { name: "Mark as read" })[0]!);
  expect(calls[0]).toEqual({ action: "acknowledge", id, notice: "unchecked" });
  await userEvent.click(screen.getByRole("button", { name: "Check deleted accounts" }));
  expect(await screen.findByRole("alert")).toHaveTextContent("cleanup");
});

it("shows owner removal, sends explicit decisions and follows only outstanding operations", async () => {
  const calls = show({ partial: false, items: [place, { ...place, needs: "removal", member_id: member.slice(0, -1) + "1" },
    { ...place, needs: "whole_workspace", member_id: member.slice(0, -1) + "2" }] });
  await userEvent.click(await screen.findByRole("button", { name: "Erase in workspaces" }));
  const dialog = within(screen.getByRole("dialog"));
  expect(await dialog.findByText(/has to remove/)).toBeVisible();
  const button = dialog.getByRole("button", { name: "Erase in workspaces" });
  expect(button).toBeDisabled();
  await userEvent.type(dialog.getByRole("textbox"), account);
  await userEvent.click(dialog.getByRole("checkbox"));
  await userEvent.click(button);
  expect(calls[1]).toEqual({ action: "erase", id, owners: { [member]: account }, whole: [member.slice(0, -1) + "2"] });
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull(), { timeout: 3000 });
  expect(calls[2]).toEqual({ action: "continue", id });
});

it.each([true, false])("continues past eight records only while the review still matches, changed %s", async changed => {
  const items = Array.from({ length: 9 }, (_, i) => ({
    workspace_id: place.workspace_id.slice(0, -1) + i, member_id: member.slice(0, -1) + i, active: false,
  }));
  const last = changed ? { ...items[8], needs: "whole_workspace" } : items[8];
  const calls = show({ partial: false, items }, false, [
    { partial: false, items: [last], closed: false }, { partial: false, items: [], closed: true },
  ]);
  await userEvent.click(await screen.findByRole("button", { name: "Erase in workspaces" }));
  const dialog = within(screen.getByRole("dialog"));
  await userEvent.click(await dialog.findByRole("button", { name: "Erase in workspaces" }));
  if (changed) expect(await dialog.findByRole("checkbox")).not.toBeChecked();
  else await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(calls.filter(c => c.action === "erase")).toHaveLength(changed ? 1 : 2);
});
