import { getFormattingLocale } from "@/lib/formatting-locale";
import type { AssistantAgent } from "@/schemas/assistant-nyxagent";
vi.mock("@tanstack/react-router", () => ({
  useRouter: () => undefined,
  Link: ({ to, search, children }: { to: string; search?: Record<string, string>; children: React.ReactNode }) => <a href={to + (search ? "?" + new URLSearchParams(search).toString() : "")}>{children}</a>,
}));
import { appI18n } from "@/i18n";
import { translateUi } from "@/i18n/use-ui-translation";
import { confirmChanges } from "@/test-helpers/confirm-changes";
import { render, screen, fireEvent, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
vi.mock("@/components/machines/machine-context-review", () => ({ MachineContextReview: ({ receipt }: { receipt: { acknowledgement_id: string } }) => <div>Review {receipt.acknowledgement_id}</div> }));
import { MachineCapabilities, MachineCapabilityForm } from "./machine-capabilities";
import type { MachineAccess } from "@/schemas/machine-access";
const { save, contextSave, feature, query, saving } = vi.hoisted(() => ({ save: vi.fn(), contextSave: vi.fn(), feature: vi.fn(), query: vi.fn(), saving: { current: false } }));
const { loginQuery } = vi.hoisted(() => ({ loginQuery: vi.fn() }));
vi.mock("@/hooks/use-saved-logins", () => ({ useSavedLogins: loginQuery }));
vi.mock("@/hooks/use-nodes", () => ({ useNodes: () => ({ data: [] }) }));
vi.mock("@/hooks/use-feature-flag", () => ({ useFeature: feature }));
vi.mock("@/hooks/use-machine-access", () => ({ useMachineAccess: query, useSetMachineAccess: () => ({ mutateAsync: save, isPending: saving.current }), useRequestMachineContext: () => ({ mutateAsync: contextSave, isPending: false, isSuccess: false }) }));
const off = { shell: false, files: false, browser: false, computer: false, developer_browser: false };
const machine: MachineAccess = { node_id: "node", name: "Work Mac", revision: 3, protocol_v2: true, can_edit: true, capabilities: off, ceiling: { shell: true, files: true, browser: true, computer: true, developer_browser: true }, legacy: false, saved_login_ids: null, separated: { available: true, landlock_abi: 6, reason: null } };
beforeEach(() => { vi.clearAllMocks(); saving.current = false; loginQuery.mockReturnValue({ data: [{ id: "login-a", label: "Work account", allowed_origins: ["https://example.com"], username_hint: "a***" }, { id: "login-b", label: "Other account", allowed_origins: ["https://other.example.com"] }] }); feature.mockReturnValue(true); query.mockReturnValue({ data: [machine] }); save.mockImplementation(async ({selection}) => [{ ...machine, revision: selection.expected_revision + 1, capabilities: selection.capabilities, saved_login_ids: selection.saved_login_ids }]); contextSave.mockResolvedValue({ status: "pending", conversation_id: "conv-1", acknowledgement_id: "11111111-1111-4111-8111-111111111111", message: "Owner approval requested" }); });
describe("machine capability editor", () => {
  it("keeps configured headless shared work usable and separates setup diagnostics", () => {
    render(<MachineCapabilityForm machine={{ ...machine, mode: "shared_legacy", legacy: true,
      capabilities: { ...off, shell: true, files: true }, ceiling: { ...off, shell: true, files: true },
      separated: { available: false, landlock_abi: 8, reason: "separated_requires_managed_browser" },
    }} agentId="agent" contextEnabled />);
    expect(screen.getByText(/run in shared mode, as configured, even when separation is unavailable/)).toBeInTheDocument();
    expect(screen.getByRole("checkbox", { name: "Shell commands" })).toBeEnabled();
    expect(screen.getByRole("checkbox", { name: /Secure browser/ })).toBeDisabled();
    expect(screen.queryByRole("button", { name: "Separate workspace and browser for this agent" })).not.toBeInTheDocument();
    expect(screen.getByText(/Browser permissions are not required/)).toBeInTheDocument();
    expect(
      screen.queryByText("separated_requires_managed_browser"),
    ).not.toBeInTheDocument();
    expect(screen.getByLabelText("Separation support")).toHaveAttribute(
      "data-support-reason",
      "separated_requires_managed_browser",
    );
  });
  it("refuses unavailable separated work and shows the owner recovery path with the flag off", () => {
    render(<MachineCapabilityForm machine={{ ...machine, mode: "separated", separated: { available: false, landlock_abi: 8, reason: "separated_requires_managed_browser" } }} agentId="agent" />);
    expect(screen.getByText(/Execution is refused.*owner action card/)).toBeInTheDocument();
    expect(screen.queryByText(/run in shared mode, as configured/)).not.toBeInTheDocument();
    expect(screen.getByText(/To enable separate workspaces and browsers/)).toBeInTheDocument();
  });
  it("renders server mode diagnostics from the additive API fields", () => {
    render(<MachineCapabilityForm machine={{ ...machine, execution_note: "Granted commands and file tools run in shared mode, as configured.", separated: null, separated_setup_note: "Restore the managed installation before requesting separated mode." }} agentId="agent" />);
    expect(screen.getByText("Granted commands and file tools run in shared mode, as configured.")).toBeInTheDocument();
    expect(screen.getByText("Restore the managed installation before requesting separated mode.")).toBeInTheDocument();
  });
  it.each([
    [undefined, "Separation support unknown"],
    [null, "Separation support unknown"],
    [{ available: false, landlock_abi: null, reason: "separated_capabilities_not_reported" }, "Separation support unknown"],
    [{ available: false, landlock_abi: 8, reason: "separated_requires_managed_browser" }, "Separation prerequisites not met"],
    [{ available: false, landlock_abi: 8, reason: "separated_probe_timeout" }, "Separation probe timed out"],
    [{ available: true, landlock_abi: 8, reason: "future_reason" }, "Separation support unknown"],
    [{ available: true, landlock_abi: 8, reason: null }, "Separation support confirmed"],
  ] as const)("shows support separately from an existing legacy assignment (%j)", (separated, label) => {
    render(<MachineCapabilityForm machine={{ ...machine, mode: "shared_legacy", separated }} agentId="agent" contextEnabled />);
    expect(screen.getByText(label)).toBeVisible();
    expect(screen.getByText("Shared legacy")).toBeVisible();
    expect(screen.getByText(/Granted commands and file tools run in shared mode/)).toBeVisible();
    if (!separated?.available || separated.reason) expect(screen.queryByRole("button", { name: "Separate workspace and browser for this agent" })).not.toBeInTheDocument();
  });
  it("labels separated contexts without promising full isolation", () => {
    render(<MachineCapabilityForm machine={{ ...machine, mode: "separated", saved_login_ids: [] }} agentId="agent" />);
    expect(screen.getByText("Separate workspace and browser")).toBeInTheDocument();
    expect(screen.getByText(/separate machine container or VM.*containers still share their host kernel/)).toBeInTheDocument();
    expect(screen.queryByText("Shared legacy")).not.toBeInTheDocument();
  });
  it("starts denied, uses names and requires an explicit dirty change", async () => {
    render(<MachineCapabilityForm machine={machine} agentId="agent" />);
    expect(
      screen.getByRole("form", { name: "Work Mac capabilities" }),
    ).toBeInTheDocument();
    expect(screen.getByText("Shared legacy")).toBeInTheDocument();
    expect(
      screen.queryByRole("button", { name: "Save capabilities" }),
    ).not.toBeInTheDocument();
    for (const box of screen.getAllByRole("checkbox")) expect(box).not.toBeChecked();
    fireEvent.click(screen.getByRole("checkbox", { name: "File tools" }));
    fireEvent.click(screen.getByRole("button", { name: "Save capabilities" }));
  await confirmChanges();
    await waitFor(() => expect(save).toHaveBeenCalledWith({ node: "node", selection: { expected_revision: 3, capabilities: { ...off, files: true }, saved_login_ids: null } }));
  });
  it("computer and developer browser require the browser grant", () => {
    render(<MachineCapabilityForm machine={machine} agentId="agent" />);
    expect(screen.getByRole("checkbox", { name: "Full computer control" })).toBeDisabled();
    fireEvent.click(screen.getByRole("checkbox", { name: "Secure browser" }));
    fireEvent.click(screen.getByRole("checkbox", { name: "Developer browser" }));
    expect(screen.getByRole("checkbox", { name: "Developer browser" })).toBeChecked();
    fireEvent.click(screen.getByRole("checkbox", { name: "Secure browser" }));
    expect(screen.getByRole("checkbox", { name: "Developer browser" })).not.toBeChecked();
  });
  it("old nodes preserve their visible legacy grant and require upgrade", () => {
    render(<MachineCapabilityForm machine={{ ...machine, protocol_v2: false, legacy: true, capabilities: { ...off, shell: true } }} agentId="agent" />);
    expect(screen.getByText(/Update this machine before changing/)).toBeInTheDocument();
    expect(screen.getByRole("checkbox", { name: "Shell commands" })).toBeChecked();
    expect(screen.getByRole("checkbox", { name: "Shell commands" })).toBeDisabled();
  });
  it("flag off keeps effective permissions visible but disables writes", () => {
    feature.mockReturnValue(false);
    render(<MachineCapabilities agentId="agent" />);
    fireEvent.click(screen.getByRole("button", { name: /Work Mac/ }));
    expect(feature).toHaveBeenCalledWith("assistant:machine-capabilities");
    expect(screen.getByText(/Existing restrictions still apply/)).toBeInTheDocument();
    expect(screen.getByRole("checkbox", { name: "File tools" })).toBeDisabled();
  });
  it("explains legacy defaults and the offline grace without promising instant delivery", () => {
    query.mockReturnValue({ data: [{ ...machine, revocation_pending: true }] });
    render(<MachineCapabilities agentId="agent" />);
    fireEvent.click(screen.getByRole("button", { name: /Work Mac/ }));
    expect(screen.getByText(/Existing legacy access stays until edited/)).toBeInTheDocument();
    expect(screen.getByText(/Earlier commands are stopping/)).toBeInTheDocument();
    expect(screen.queryByText(/Online revocation is immediate/)).not.toBeInTheDocument();
  });
  it("shows neutral status while the recovery time is being checked", () => {
    render(<MachineCapabilityForm machine={{ ...machine, revocation_pending: true, revocation_initialization_pending: true }} agentId="agent" />);
    expect(screen.getByText(/Checking when earlier commands will stop/)).toBeInTheDocument();
    expect(screen.queryByText(/Update and reconnect/)).not.toBeInTheDocument();
    expect(screen.queryByText(/They should stop by/)).not.toBeInTheDocument();
  });
  it("shows the recovery time or upgrade action, and a separate recovery error", () => {
    const deadline = "2026-10-16T02:43:26Z";
    const { rerender } = render(<MachineCapabilityForm machine={{ ...machine, revocation_pending: true, revocation_expires_at: deadline }} agentId="agent" />);
    expect(screen.getByText(/They should stop by/)).toHaveTextContent(new Date(deadline).toLocaleString(getFormattingLocale()));
    rerender(<MachineCapabilityForm machine={{ ...machine, revocation_pending: true, revocation_diagnostic: "authority_timing_upgrade_required" }} agentId="agent" />);
    expect(screen.getByText(/Update and reconnect this machine to confirm permission changes/)).toBeInTheDocument();
    rerender(<MachineCapabilityForm machine={{ ...machine, revocation_pending: true, revocation_diagnostic: "revocation_deadline_invalid" }} agentId="agent" />);
    expect(screen.getByText(/Recovery status needs administrator attention/)).toBeInTheDocument();
  });
  it("distinguishes execution expiry from undelivered fences and quarantine", () => {
    const { rerender } = render(<MachineCapabilityForm machine={{ ...machine, revocation_pending: false, execution_revocation_pending: false, delivery_pending: true }} agentId="agent" />);
    expect(screen.getByText(/Earlier commands have stopped/)).toBeInTheDocument();
    rerender(<MachineCapabilityForm machine={{ ...machine, revocation_pending: true, execution_revocation_pending: false, delivery_pending: true, quarantine_pending: true }} agentId="agent" />);
    expect(screen.getByText(/Browser cleanup is pending/)).toBeInTheDocument();
    expect(screen.queryByText(/Earlier commands are stopping/)).not.toBeInTheDocument();
  });
  it("refreshes status explicitly without a capability write", () => {
    const refetch = vi.fn();
    query.mockReturnValue({ data: [machine], refetch });
    render(<MachineCapabilities agentId="agent" />);
    fireEvent.click(screen.getByRole("button", { name: "Refresh machine status" }));
    expect(refetch).toHaveBeenCalledOnce();
    expect(save).not.toHaveBeenCalled();
  });
  it("members can see permissions but cannot edit the machine owner's grants", () => {
    render(<MachineCapabilityForm machine={{ ...machine, can_edit: false }} agentId="agent" />);
    expect(screen.getByText(/Only the machine owner/)).toBeInTheDocument();
    for (const box of screen.getAllByRole("checkbox")) expect(box).toBeDisabled();
    expect(
      screen.queryByRole("button", { name: "Save capabilities" }),
    ).not.toBeInTheDocument();
  });
  it("local ceilings and failures stay visible", async () => {
    save.mockRejectedValue(new Error("conflict"));
    render(<MachineCapabilityForm machine={{ ...machine, ceiling: { ...machine.ceiling, shell: false } }} agentId="agent" />);
    expect(screen.getByRole("checkbox", { name: /Shell commands/ })).toBeDisabled();
    fireEvent.click(screen.getByRole("checkbox", { name: "File tools" }));
    fireEvent.click(screen.getByRole("button", { name: "Save capabilities" }));
  await confirmChanges();
    await waitFor(() => expect(screen.getByRole("alert")).toHaveTextContent("conflict"));
  });
  it("requests separated mode through the owner card with an explicit login list", async () => {
    render(<MachineCapabilities agentId="agent" />);
    fireEvent.click(screen.getByRole("button", { name: /Work Mac/ }));
    fireEvent.click(screen.getByRole("button", { name: "Separate workspace and browser for this agent" }));
    await waitFor(() => expect(contextSave).toHaveBeenCalledWith({
      node: "node",
      selection: { mode: "separated", expected_revision: 3, capabilities: off, saved_login_ids: [] },
    }));
    const review = screen.getByText("Review 11111111-1111-4111-8111-111111111111");
    expect(review).toBeInTheDocument();
    expect(review.closest("form")).toBeNull();
  });
});

it("keeps missing evidence actionable with flags off and requires affirmative legacy consent", async () => {
  feature.mockReturnValue(false);
  query.mockReturnValue({ data: [{ ...machine, mode: "selection_required", selection_required: true, selection_reason: "Old node: no capability report", separated: null }] });
  render(<MachineCapabilities agentId="agent" />);
  fireEvent.click(screen.getByRole("button", { name: /Work Mac/ }));
  expect(screen.getAllByText("Approval needed")[0]).toBeInTheDocument();
  expect(screen.getByText("Old node: no capability report")).toBeInTheDocument();
  expect(
    screen.queryByRole("button", { name: "Save capabilities" }),
  ).not.toBeInTheDocument();
  const risks = screen.getByText("Shared access risks").closest("details");
  expect(risks).not.toHaveAttribute("open");
  expect(screen.getByText(/may read node tokens, signing secrets, and stored credentials/)).toBeVisible();
  expect(screen.getByText(/Workspace roots constrain file tools/)).not.toBeVisible();
  const request = screen.getByRole("button", { name: "Request approval for shared access" });
  expect(request).toBeDisabled();
  fireEvent.click(screen.getByRole("switch", { name: "I choose shared access and understand the risk of running commands." }));
  fireEvent.click(request);
  await waitFor(() => expect(contextSave).toHaveBeenCalledWith({ node: "node", selection: { mode: "shared_legacy", expected_revision: 3, capabilities: off, saved_login_ids: [] } }));
  expect(await screen.findByRole("link", { name: "Review machine access approval" })).toBeInTheDocument();
  expect(screen.getByText("Approval requested. Review the request to continue.")).toBeInTheDocument();
});

it("keeps owner selection available with capability editing off and removes the pending review in a read-only view", async () => {
  const pending = { ...machine, mode: "selection_required" as const, selection_required: true };
  const view = render(<MachineCapabilityForm machine={pending} agentId="agent" capabilityEditing={false} />);
  const consent = screen.getByRole("switch", { name: "I choose shared access and understand the risk of running commands." });
  expect(consent).toBeEnabled();
  fireEvent.click(consent);
  fireEvent.click(screen.getByRole("button", { name: "Request approval for shared access" }));
  expect(await screen.findByText("Review 11111111-1111-4111-8111-111111111111")).toBeInTheDocument();
  expect(
    screen.queryByRole("button", { name: "Save capabilities" }),
  ).not.toBeInTheDocument();
  view.rerender(<MachineCapabilityForm machine={pending} agentId="agent" capabilityEditing={false} disabled />);
  expect(consent).toBeDisabled();
  expect(screen.queryByText("Review 11111111-1111-4111-8111-111111111111")).not.toBeInTheDocument();
  expect(screen.queryByRole("link", { name: "Review machine access approval" })).not.toBeInTheDocument();
  expect(screen.getByRole("button", { name: "Request approval for shared access" })).toBeDisabled();
});

it("renders one selection explanation before the legacy warning and support note", () => {
  render(<MachineCapabilityForm machine={{ ...machine,
    mode: "selection_required", selection_required: true,
    execution_note: "machine_selection_required: Owner separation selection is required. Open Assistant → Machines to choose a mode.",
    selection_reason: "This assignment needs an owner separation selection before execution.",
  }} agentId="agent" />);
  const note = screen.getByText("This agent needs your approval to use this machine. Choose an access option below.");
  expect(screen.queryByText(/Open Assistant → Machines/)).not.toBeInTheDocument();
  expect(screen.queryByText(/This assignment needs an owner/)).toBeNull();
  expect(screen.queryByText(/Execution is blocked until/)).toBeNull();
  expect(note.textContent).not.toContain("machine_selection_required:");
  const warning = screen.getByText(/If shell commands are allowed/);
  expect(note.compareDocumentPosition(warning) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  expect(screen.getByLabelText("Separation support")).toBeInTheDocument();
});

it("retains a nested capability draft across a new server revision and requires explicit reload", async () => {
  const view = render(<MachineCapabilities agentId="agent" />);
  fireEvent.click(screen.getByRole("button", { name: /Work Mac/ }));
  fireEvent.click(screen.getByRole("checkbox", { name: "File tools" }));
  query.mockReturnValue({ data: [{ ...machine, revision: 4, capabilities: { ...off, shell: true } }] });
  view.rerender(<MachineCapabilities agentId="agent" />);
  expect(screen.getByRole("checkbox", { name: "File tools" })).toBeChecked();
  expect(screen.getByRole("alert")).toHaveTextContent("Your edits are kept");
  expect(screen.getByRole("button", { name: "Save capabilities" })).toBeDisabled();
  fireEvent.click(screen.getByRole("button", { name: "Discard edits and reload" }));
  expect(screen.getByRole("checkbox", { name: "File tools" })).not.toBeChecked();
  expect(screen.getByRole("checkbox", { name: "Shell commands" })).toBeChecked();
  fireEvent.click(screen.getByRole("checkbox", { name: "File tools" }));
  fireEvent.click(screen.getByRole("button", { name: "Save capabilities" }));
  await confirmChanges();
  await waitFor(() => expect(save).toHaveBeenCalledWith({ node: "node", selection: { expected_revision: 4, capabilities: { ...off, shell: true, files: true }, saved_login_ids: null } }));
});

it("updates pristine capability controls after a revision change", () => {
  const view = render(<MachineCapabilityForm machine={machine} agentId="agent" />);
  view.rerender(<MachineCapabilityForm machine={{ ...machine, revision: 4, capabilities: { ...off, files: true } }} agentId="agent" />);
  expect(screen.getByRole("checkbox", { name: "File tools" })).toBeChecked();
  expect(screen.queryByRole("button", { name: "Save capabilities" })).toBeNull();
});

it("keeps capability edits visible on a refresh error and blocks writes until recovery", () => {
  const view = render(<MachineCapabilities agentId="agent" />);
  fireEvent.click(screen.getByRole("button", { name: /Work Mac/ }));
  fireEvent.click(screen.getByRole("checkbox", { name: "File tools" }));
  query.mockReturnValue({ data: [machine], error: new Error("Unavailable") });
  view.rerender(<MachineCapabilities agentId="agent" />);
  expect(screen.getByRole("checkbox", { name: "File tools" })).toBeChecked();
  expect(screen.getByRole("button", { name: "Save capabilities" })).toBeDisabled();
  query.mockReturnValue({ data: [machine] });
  view.rerender(<MachineCapabilities agentId="agent" />);
  expect(screen.getByRole("button", { name: "Save capabilities" })).toBeEnabled();
});

it("explains browser dependencies and separates workspace requests from unsaved capability edits", () => {
  render(<MachineCapabilityForm machine={machine} agentId="agent" contextEnabled />);
  expect(screen.getAllByText(/Enable Secure browser first/)).toHaveLength(2);
  fireEvent.click(screen.getByRole("checkbox", { name: "File tools" }));
  expect(screen.getByRole("button", { name: "Separate workspace and browser for this agent" })).toBeDisabled();
  expect(screen.getByText(/Save or discard capability edits/)).toBeInTheDocument();
  expect(contextSave).not.toHaveBeenCalled();
});

afterEach(async () => { await appI18n.changeLanguage("en"); });
it.each(["zh-CN", "zh-TW"])("localizes machine controls and review in %s", async (language) => {
  await appI18n.changeLanguage(language);
  render(<MachineCapabilityForm machine={machine} agentId="agent" />);
  expect(screen.getByRole("checkbox", { name: translateUi("File tools") })).toBeInTheDocument();
  expect(screen.getAllByText(new RegExp(translateUi(" · Enable Secure browser first").trim()))).toHaveLength(2);
  fireEvent.click(screen.getByRole("checkbox", { name: translateUi("File tools") }));
  fireEvent.click(screen.getByRole("button", { name: translateUi("Save capabilities") }));
  expect(await screen.findByRole("dialog", { name: translateUi("Review changes") })).toHaveTextContent(translateUi("File tools"));
});

const personalAgent = { id: "agent", kind: "specialist", owner_kind: "person", logins: ["login-a"], machines: ["node"] } as AssistantAgent;
it("uses the confirmed save revision for a second edit without a false conflict", async () => {
  const view = render(<MachineCapabilityForm machine={machine} agentId="agent" />);
  fireEvent.click(screen.getByRole("checkbox", { name: "File tools" }));
  fireEvent.click(screen.getByRole("button", { name: "Save capabilities" }));
  await confirmChanges();
  fireEvent.click(screen.getByRole("checkbox", { name: "Shell commands" }));
  view.rerender(<MachineCapabilityForm machine={{ ...machine, revision: 4, capabilities: { ...off, files: true } }} agentId="agent" />);
  expect(screen.queryByText(/Machine access changed while you were editing/)).toBeNull();
  fireEvent.click(screen.getByRole("button", { name: "Save capabilities" }));
  await confirmChanges();
  expect(save).toHaveBeenLastCalledWith({ node: "node", selection: { expected_revision: 4, capabilities: { ...off, files: true, shell: true }, saved_login_ids: null } });
});
it("shows the machine-local login scope, eligible labels and browser-profile consequence", async () => {
  render(<MachineCapabilityForm machine={{ ...machine, mode: "separated", saved_login_ids: [], capabilities: { ...off, browser: true } }} agent={personalAgent} agentId="agent" />);
  expect(screen.getByText("None allowed on this machine")).toBeVisible();
  expect(screen.getByText(/resets its browser profile and signs out/)).toBeVisible();
  expect(screen.queryByRole("checkbox", { name: /Other account/ })).toBeNull();
  fireEvent.click(screen.getByRole("checkbox", { name: /Work account/ }));
  fireEvent.click(screen.getByRole("button", { name: "Save capabilities" }));
  expect(await screen.findByRole("dialog", { name: "Review changes" })).toHaveTextContent("Work account");
  await confirmChanges();
  expect(save).toHaveBeenCalledWith(expect.objectContaining({ selection: expect.objectContaining({ saved_login_ids: ["login-a"] }) }));
});
it("lets NyxBot choose account logins and preserves an explicit empty selection", () => {
  render(<MachineCapabilityForm machine={{ ...machine, mode: "separated", saved_login_ids: [], capabilities: { ...off, browser: true } }} agent={{ ...personalAgent, kind: "nyxbot", logins: [] }} agentId="agent" />);
  expect(screen.getByRole("checkbox", { name: /Other account/ })).toBeEnabled();
  expect(screen.queryByRole("switch", { name: "Limit to specific saved logins" })).toBeNull();
});
it("explains organization login policy without fetching personal inventory", () => {
  render(<MachineCapabilityForm machine={{ ...machine, mode: "separated", saved_login_ids: [] }} agent={{ ...personalAgent, owner_kind: "org" }} agentId="agent" />);
  expect(screen.getByText("Organization agents cannot use personal saved logins.")).toBeVisible();
  expect(loginQuery).toHaveBeenCalledWith("all", false);
  expect(screen.queryByRole("checkbox", { name: /Work account/ })).toBeNull();
});
it("keeps healthy separated access calm and the legacy request explicit", () => {
  render(<MachineCapabilityForm machine={{ ...machine, mode: "separated", saved_login_ids: [] }} agentId="agent" />);
  const advanced = screen.getByRole("button", { name: "Switch to shared legacy access (advanced)" });
  expect(advanced).toHaveAttribute("aria-expanded", "false");
  fireEvent.click(screen.getByText("Switch to shared legacy access (advanced)"));
  const request = screen.getByRole("button", { name: "Request approval for shared access" });
  expect(request).toBeDisabled();
  fireEvent.click(screen.getByRole("switch", { name: "I choose shared access and understand the risk of running commands." }));
  expect(request).toBeEnabled();
});
it("reveals a linked machine and makes assignment and permission state visible", () => {
  render(<MachineCapabilities agentId="agent" agent={{ ...personalAgent, machines: [] }} initialMachineId="node" />);
  expect(screen.getByRole("form", { name: "Work Mac capabilities" })).toBeVisible();
  expect(screen.getByText("Saving capabilities also assigns this machine to the specialist.")).toBeVisible();
});

it("lets owners remove a revoked login while Secure browser is off", async () => {
  render(<MachineCapabilityForm machine={{ ...machine, mode: "separated", saved_login_ids: ["revoked-login"], ceiling: off }} agent={personalAgent} agentId="agent" />);
  const obsolete = screen.getByRole("checkbox", { name: /revoked-login.*No longer granted/ });
  expect(obsolete).toBeEnabled();
  expect(screen.getByText("Saved logins require Secure browser.")).toBeVisible();
  fireEvent.click(obsolete);
  fireEvent.click(screen.getByRole("button", { name: "Save capabilities" }));
  await confirmChanges();
  expect(save).toHaveBeenCalledWith(expect.objectContaining({ selection: expect.objectContaining({ saved_login_ids: [] }) }));
});
it("removes stale owner-card feedback after a new revision", async () => {
  const view = render(<MachineCapabilityForm machine={machine} agentId="agent" contextEnabled />);
  fireEvent.click(screen.getByRole("button", { name: "Separate workspace and browser for this agent" }));
  expect(await screen.findByRole("link", { name: "Review machine access approval" })).toHaveAttribute("href", "/assistant?c=conv-1&card=11111111-1111-4111-8111-111111111111");
  view.rerender(<MachineCapabilityForm machine={{ ...machine, mode: "separated", revision: 4, saved_login_ids: [] }} agentId="agent" contextEnabled />);
  expect(screen.queryByRole("link", { name: "Review machine access approval" })).toBeNull();
  expect(screen.queryByText("Owner approval requested in the NyxBot Assistant thread.")).toBeNull();
});
it("keeps flags-off empty accounts clear while preserving recovery for existing machines", () => {
  feature.mockReturnValue(false);
  query.mockReturnValue({ data: [] });
  const view = render(<MachineCapabilities agentId="agent" />);
  expect(screen.queryByRole("region", { name: "Machine capabilities" })).toBeNull();
  query.mockReturnValue({ data: [machine] });
  view.rerender(<MachineCapabilities agentId="agent" />);
  expect(screen.getByRole("region", { name: "Machine capabilities" })).toBeVisible();
});

it("keeps a dirty capability draft through a revision-only change and saves with the new fence", async () => {
  const view = render(<MachineCapabilityForm machine={machine} agentId="agent" />);
  fireEvent.click(screen.getByRole("checkbox", { name: "File tools" }));
  view.rerender(<MachineCapabilityForm machine={{ ...machine, revision: 4 }} agentId="agent" />);
  expect(screen.getByRole("checkbox", { name: "File tools" })).toBeChecked();
  expect(screen.queryByText(/Machine access changed while you were editing/)).toBeNull();
  expect(screen.getByRole("button", { name: "Save capabilities" })).toBeEnabled();
  fireEvent.click(screen.getByRole("button", { name: "Save capabilities" }));
  await confirmChanges();
  expect(save).toHaveBeenCalledWith({ node: "node", selection: { expected_revision: 4, capabilities: { ...off, files: true }, saved_login_ids: null } });
});
it.each([
  { mode: "separated" as const, saved_login_ids: [] },
  { saved_login_ids: ["new-login"] },
  { ceiling: { ...machine.ceiling, files: false } },
])("keeps the conflict lock when a newer revision changes the machine policy (%j)", changed => {
  const view = render(<MachineCapabilityForm machine={machine} agentId="agent" />);
  fireEvent.click(screen.getByRole("checkbox", { name: "File tools" }));
  view.rerender(<MachineCapabilityForm machine={{ ...machine, ...changed, revision: 4 }} agentId="agent" />);
  expect(screen.getByText(/Machine access changed while you were editing/)).toBeVisible();
  expect(screen.getByRole("button", { name: "Save capabilities" })).toBeDisabled();
  expect(screen.getByRole("checkbox", { name: "File tools" })).toBeChecked();
});
it("does not announce a conflict while its own accepted save awaits readback", () => {
  const view = render(<MachineCapabilityForm machine={machine} agentId="agent" />);
  fireEvent.click(screen.getByRole("checkbox", { name: "File tools" }));
  saving.current = true;
  view.rerender(<MachineCapabilityForm machine={{ ...machine, revision: 4, capabilities: { ...off, files: true } }} agentId="agent" />);
  expect(screen.queryByText(/Machine access changed while you were editing/)).toBeNull();
});

it("labels revoked machine logins and blocks unrelated saves until they are removed", async () => {
  render(<MachineCapabilityForm machine={{ ...machine, mode: "separated", saved_login_ids: ["login-b"] }} agent={personalAgent} agentId="agent" />);
  const revoked = screen.getByRole("checkbox", { name: /Other account.*No longer granted to this agent/ });
  expect(revoked).toBeEnabled();
  expect(revoked).toBeChecked();
  fireEvent.click(screen.getByRole("checkbox", { name: "File tools" }));
  expect(screen.getByRole("button", { name: "Save capabilities" })).toBeDisabled();
  expect(screen.getByText("Remove saved logins that are no longer granted to this agent before saving machine changes.")).toBeVisible();
  fireEvent.click(revoked);
  expect(screen.getByRole("button", { name: "Save capabilities" })).toBeEnabled();
  fireEvent.click(screen.getByRole("button", { name: "Save capabilities" }));
  await confirmChanges();
  expect(save).toHaveBeenCalledWith(expect.objectContaining({ selection: expect.objectContaining({ saved_login_ids: [], capabilities: { ...off, files: true } }) }));
});
it("explains that approving an unassigned machine grants membership and available tools", () => {
  render(<MachineCapabilityForm machine={{ ...machine, mode: "selection_required", selection_required: true }} agent={{ ...personalAgent, machines: [] }} agentId="agent" capabilityEditing={false} />);
  expect(screen.getByText("Approving a workspace request also assigns this machine to the specialist.")).toBeVisible();
  expect(screen.getByText("Approving this request grants the capabilities currently available on this machine.")).toBeVisible();
});
