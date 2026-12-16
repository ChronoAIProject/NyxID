import { cleanup, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import {
  loginInventory,
  requestedRead,
} from "@/lib/__fixtures__/login-inventory";
import { emptyRequested } from "@/lib/login-permissions";
import { newApiKeyDefaults } from "@/schemas/api-keys";
import { newKeySelection } from "@/schemas/agent-key-login";
import { LoginKeyDraft } from "./login-key-draft";

afterEach(cleanup);

describe("explicit Agent Key baseline", () => {
  it("requires a scope choice and submits read-only access explicitly", async () => {
    const user = userEvent.setup();
    const onApprove = vi.fn();
    const filters = emptyRequested();
    render(
      <LoginKeyDraft
        initial={{ ...newApiKeyDefaults(), name: "Baseline", scopes: [] }}
        inventory={loginInventory()}
        requested={filters}
        initialRequested={filters}
        actor="user"
        disabled={false}
        onDraft={vi.fn()}
        onApprove={onApprove}
        onRequestedChange={vi.fn()}
        onDeny={vi.fn()}
      />,
    );
    const submit = screen.getByRole("button", {
      name: "Create key & approve device",
    });
    expect(submit).toBeDisabled();
    expect(screen.queryByRole("checkbox", { name: /^read$/ })).toBeNull();
    await user.click(screen.getByRole("button", { name: "Use your connected services" }));
    expect(screen.getByRole("checkbox", { name: "proxy" })).toBeChecked();
    expect(onApprove).not.toHaveBeenCalled();
    expect(submit).toBeEnabled();
    await user.click(screen.getByRole("checkbox", { name: "proxy" }));
    expect(submit).toBeDisabled();
    await user.click(
      screen.getByRole("button", { name: "Use built-in read only" }),
    );
    expect(onApprove).not.toHaveBeenCalled();
    await user.click(submit);
    expect(onApprove).toHaveBeenCalledWith(
      expect.objectContaining({ scopes: ["read"] }),
    );
  });
});

describe("optional access reduction", () => {
  it("resets the reviewed and retained draft without submitting it", async () => {
    const user = userEvent.setup();
    const onDraft = vi.fn();
    const onApprove = vi.fn();
    render(
      <LoginKeyDraft
        initial={{
          ...newApiKeyDefaults(),
          name: "Runner",
          scopes: ["read", "admin", "proxy"],
          allow_all_services: true,
          rate_limit_burst: 7,
        }}
        inventory={loginInventory()}
        requested={requestedRead}
        initialRequested={{
          ...requestedRead,
          permissions: ["read", "admin", "proxy"],
        }}
        actor="user"
        disabled={false}
        onDraft={onDraft}
        onApprove={onApprove}
        onRequestedChange={vi.fn()}
        onDeny={vi.fn()}
      />,
    );
    await user.click(
      screen.getByRole("button", { name: "Remove optional extras" }),
    );
    expect(onApprove).not.toHaveBeenCalled();
    expect(
      screen.getByText("Optional access removed. Review the updated grant."),
    ).toBeVisible();
    expect(
      screen.queryByRole("button", { name: "Remove optional extras" }),
    ).toBeNull();
    const expected = {
      name: "Runner",
      scopes: ["read", "proxy"],
      allow_all_services: false,
      allowed_service_ids: ["svc"],
      rate_limit_burst: 7,
    };
    expect(onDraft).toHaveBeenLastCalledWith(expect.objectContaining(expected));
    await user.click(
      screen.getByRole("button", { name: "Create key & approve device" }),
    );
    expect(onApprove).toHaveBeenCalledWith(expect.objectContaining(expected));
  });
});

describe("login key draft owner authority", () => {
  it("shows the hinted name outside Customize and blocks blank or invalid names", async () => {
    const user = userEvent.setup();
    const inventory = loginInventory();
    const onApprove = vi.fn();
    render(
      <LoginKeyDraft
        initial={{
          ...newApiKeyDefaults(),
          name: "Hinted Key",
          scopes: ["read", "proxy"],
          allowed_service_ids: ["svc"],
        }}
        inventory={inventory}
        requested={requestedRead}
        initialRequested={requestedRead}
        actor="user"
        disabled={false}
        onDraft={vi.fn()}
        onApprove={onApprove}
        onRequestedChange={vi.fn()}
        onDeny={vi.fn()}
      />,
    );
    const name = screen.getByRole("textbox", { name: "Name" });
    expect(name).toBeVisible();
    expect(name).toHaveValue("Hinted Key");
    expect(name.closest("details")).toBeNull();
    const submit = screen.getByRole("button", {
      name: "Create key & approve device",
    });
    expect(submit).toBeEnabled();
    await user.clear(name);
    expect(submit).toBeDisabled();
    await user.paste("x".repeat(65));
    expect(name).toHaveValue("x".repeat(65));
    expect(submit).toBeDisabled();
    expect(onApprove).not.toHaveBeenCalled();
  });

  it.each([
    [undefined, true],
    ["org", true],
    [undefined, false],
    ["org", false],
  ] as const)(
    "resets lifetime after changing owner from %s (nonexpiring: %s)",
    async (target_org_id, never_expires) => {
      const user = userEvent.setup();
      const inventory = loginInventory();
      inventory.options.orgs = [
        { id: "org", name: "Organization", owner_id: "org" },
      ];
      const onDraft = vi.fn();
      render(
        <LoginKeyDraft
          initial={{
            ...newApiKeyDefaults(),
            name: "Login key",
            scopes: ["proxy"],
            target_org_id,
            never_expires,
            expires_at: never_expires ? null : "2099-01-01",
            allow_all_services: true,
            allow_all_nodes: true,
          }}
          inventory={inventory}
          requested={requestedRead}
          initialRequested={requestedRead}
          actor="user"
          disabled={false}
          onDraft={onDraft}
          onApprove={vi.fn()}
          onRequestedChange={vi.fn()}
          onDeny={vi.fn()}
        />,
      );
      await user.click(screen.getByText("Customize", { exact: true }));
      expect(
        screen.getByRole("checkbox", { name: "No expiry" }),
      ).toHaveAttribute("aria-checked", String(never_expires));
      await user.click(screen.getByRole("combobox", { name: "Owner" }));
      await user.click(
        screen.getByRole("option", {
          name: target_org_id ? "Personal" : "Organization",
        }),
      );
      await waitFor(() =>
        expect(
          screen.getByRole("checkbox", { name: "No expiry" }),
        ).not.toBeChecked(),
      );
      const draft = onDraft.mock.lastCall![0];
      expect(draft).toMatchObject({
        never_expires: false,
        expires_at: newApiKeyDefaults().expires_at,
        allow_all_services: false,
        allow_all_nodes: false,
        allow_auto_connected_services: false,
        allowed_service_ids: [],
        allowed_node_ids: [],
        target_org_id: target_org_id ? undefined : "org",
      });
      const selection = newKeySelection(draft);
      expect(selection.success).toBe(true);
      if (selection.success) {
        expect(selection.data).not.toHaveProperty("never_expires");
        expect(new Date(selection.data.expires_at!).getTime()).toBeGreaterThan(
          Date.now(),
        );
      }
      // Returning to the original owner also requires a fresh lifetime choice.
      await user.click(screen.getByRole("checkbox", { name: "No expiry" }));
      await user.click(screen.getByRole("combobox", { name: "Owner" }));
      await user.click(
        screen.getByRole("option", {
          name: target_org_id ? "Organization" : "Personal",
        }),
      );
      expect(onDraft.mock.lastCall![0]).toMatchObject({
        never_expires: false,
        expires_at: newApiKeyDefaults().expires_at,
      });
    },
  );
});
