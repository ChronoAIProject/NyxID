import { afterEach, expect, it, vi } from "vitest";
import { clearWorkspaceInvite, captureWorkspaceInvite, pendingWorkspaceInvite, workspaceLink } from "./workspace-invite";

const workspace = "wsp_" + "0".repeat(26);
const invitation = "inv_" + "1".repeat(26);
const token = "t".repeat(43);

afterEach(() => { vi.useRealTimers(); clearWorkspaceInvite(); history.replaceState(null, "", "/"); });

it("scrubs the fragment before sign-in and expires a tab-local handoff", () => {
  vi.useFakeTimers();
  history.replaceState(null, "", workspaceLink(workspace, invitation, token));
  captureWorkspaceInvite();
  expect(location.hash).toBe("");
  expect(location.href).not.toContain(token);
  expect(pendingWorkspaceInvite()).toEqual({workspace,invitation,token});
  vi.advanceTimersByTime(15*60*1000);
  expect(pendingWorkspaceInvite()).toBeNull();
});

it("clears an older invitation when a malformed one is opened", () => {
  history.replaceState(null, "", workspaceLink(workspace, invitation, token));
  captureWorkspaceInvite();
  history.replaceState(null, "", workspaceLink(workspace, "../other", token));
  captureWorkspaceInvite();
  expect(location.hash).toBe("");
  expect(pendingWorkspaceInvite()).toBeNull();
});
