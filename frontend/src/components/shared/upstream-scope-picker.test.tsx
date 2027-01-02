import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { useState } from "react";
import { describe, expect, it, vi } from "vitest";
import { UpstreamScopePicker } from "./upstream-scope-picker";
import type { ScopeCatalogEntry } from "@/types/keys";

const CATALOG: ScopeCatalogEntry[] = [
  { scope: "tweet.read", label: "Read posts", description: "Read posts." },
  { scope: "media.write", label: "Upload media", description: "Upload media.", sensitive: true },
];

/** Controlled harness — mirrors how the dialogs own the selection state. */
function Harness({
  catalog = CATALOG,
  defaultScopes = ["tweet.read"],
  initial = ["tweet.read"],
  lockedScopes,
  grantedScopes,
  providerName,
  platformAllowlist,
  onChangeSpy,
}: {
  catalog?: ScopeCatalogEntry[];
  defaultScopes?: string[];
  initial?: string[];
  lockedScopes?: string[];
  grantedScopes?: string[];
  providerName?: string;
  platformAllowlist?: readonly string[] | null;
  onChangeSpy?: (s: readonly string[]) => void;
}) {
  const [value, setValue] = useState<readonly string[]>(initial);
  return (
    <UpstreamScopePicker
      catalog={catalog}
      defaultScopes={defaultScopes}
      value={value}
      lockedScopes={lockedScopes}
      grantedScopes={grantedScopes}
      providerName={providerName}
      platformAllowlist={platformAllowlist}
      onChange={(next) => {
        onChangeSpy?.(next);
        setValue(next);
      }}
    />
  );
}

describe("UpstreamScopePicker", () => {
  it("retains locked grants in emitted selections even when omitted from value", async () => {
    const onChange = vi.fn();
    render(<Harness initial={[]} defaultScopes={[]} lockedScopes={["repo"]} grantedScopes={["repo"]} onChangeSpy={onChange} />);
    expect(screen.getByRole("button", { name: /repo/ })).toHaveAttribute("aria-pressed", "true");
    expect(screen.queryByText(/Removing:/)).not.toBeInTheDocument();
    await userEvent.click(screen.getByRole("button", { name: /Read posts/ }));
    expect(onChange).toHaveBeenLastCalledWith(["tweet.read", "repo"]);
  });

  it("shows a blocked requested scope without silently removing it", async () => {
    const onChange = vi.fn();
    render(<Harness initial={["tweet.read", "future:scope"]} platformAllowlist={["tweet.read"]} onChangeSpy={onChange} />);
    expect(screen.getByRole("alert")).toHaveTextContent("future:scope");
    expect(screen.getByRole("alert")).toHaveTextContent("own OAuth app");
    expect(onChange).not.toHaveBeenCalled();
    await userEvent.click(screen.getByRole("button", { name: "Remove requested permission: future:scope" }));
    expect(onChange).toHaveBeenLastCalledWith(["tweet.read"]);
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  });

  it("locks required permissions and retains them when other scopes change", async () => {
    const user = userEvent.setup();
    const onChange = vi.fn();
    render(
      <Harness
        catalog={[
          ...CATALOG,
          {
            scope: "required.action",
            label: "Required action",
            description: "Use this service.",
            required: true,
          },
        ]}
        onChangeSpy={onChange}
      />,
    );
    const send = screen.getByRole("button", { name: /Required action/ });
    expect(send).toHaveAttribute("aria-pressed", "true");
    expect(send).toBeDisabled();
    expect(send).toHaveTextContent("required");
    await user.click(send);
    expect(onChange).not.toHaveBeenCalled();
    await user.click(screen.getByRole("button", { name: /Read posts/ }));
    expect(onChange).toHaveBeenLastCalledWith(["required.action"]);
    await user.type(
      screen.getByPlaceholderText(/custom.scope/),
      "another.scope",
    );
    await user.click(screen.getByRole("button", { name: /^Add$/ }));
    expect(onChange).toHaveBeenLastCalledWith(["required.action", "another.scope"]);
  });

  it("renders catalog scopes as pills, defaults marked and pre-selected", () => {
    render(<Harness />);
    const readPosts = screen.getByRole("button", { name: /Read posts/i });
    const uploadMedia = screen.getByRole("button", { name: /Upload media/i });
    // Default scope is pre-selected (aria-pressed); non-default is not.
    expect(readPosts).toHaveAttribute("aria-pressed", "true");
    expect(uploadMedia).toHaveAttribute("aria-pressed", "false");
    // Default marker is shown on the default pill.
    expect(readPosts).toHaveTextContent(/default/i);
  });

  it("toggling a pill on adds it to the selection", async () => {
    const onChange = vi.fn();
    const user = userEvent.setup();
    render(<Harness onChangeSpy={onChange} />);
    await user.click(screen.getByRole("button", { name: /Upload media/i }));
    expect(onChange).toHaveBeenLastCalledWith(
      expect.arrayContaining(["tweet.read", "media.write"]),
    );
  });

  it("toggling a default pill off removes it (defaults are removable)", async () => {
    const onChange = vi.fn();
    const user = userEvent.setup();
    render(<Harness onChangeSpy={onChange} />);
    await user.click(screen.getByRole("button", { name: /Read posts/i }));
    expect(onChange).toHaveBeenLastCalledWith([]);
  });

  it("adds a custom scope via the Add button, deduped", async () => {
    const onChange = vi.fn();
    const user = userEvent.setup();
    render(<Harness onChangeSpy={onChange} />);
    const input = screen.getByPlaceholderText(/custom\.scope/i);
    await user.type(input, "dm.read, dm.read");
    await user.click(screen.getByRole("button", { name: /^Add$/i }));
    expect(onChange).toHaveBeenLastCalledWith(["tweet.read", "dm.read"]);
  });

  it("custom-added scope renders as a removable selected pill", async () => {
    const user = userEvent.setup();
    render(<Harness />);
    const input = screen.getByPlaceholderText(/custom\.scope/i);
    await user.type(input, "dm.read");
    await user.click(screen.getByRole("button", { name: /^Add$/i }));
    const customPill = await screen.findByRole("button", { name: /dm\.read/i });
    expect(customPill).toHaveAttribute("aria-pressed", "true");
  });

  it("Add is disabled for empty/whitespace input", async () => {
    const user = userEvent.setup();
    render(<Harness />);
    const add = screen.getByRole("button", { name: /^Add$/i });
    expect(add).toBeDisabled();
    await user.type(screen.getByPlaceholderText(/custom\.scope/i), "   ");
    expect(add).toBeDisabled();
  });

  it("renders a legend and sr-only text for sensitive scopes (not color-only)", () => {
    render(<Harness />);
    // Legend explaining the warning dot is present because media.write is sensitive.
    expect(screen.getByText(/write or admin-level scope/i)).toBeInTheDocument();
    // The sensitive pill carries non-visual meaning for screen readers.
    const uploadMedia = screen.getByRole("button", { name: /Upload media/i });
    expect(uploadMedia).toHaveTextContent(/write or admin access/i);
  });

  it("omits the sensitive legend when no scope is sensitive", () => {
    render(
      <Harness
        catalog={[{ scope: "read", label: "Read", description: "Read." }]}
        defaultScopes={["read"]}
        initial={["read"]}
      />,
    );
    expect(screen.queryByText(/write or admin-level scope/i)).not.toBeInTheDocument();
  });

  // Append-only edit mode (NyxID#917 follow-up): granted scopes are locked.
  it("renders locked scopes as selected, non-removable, tagged 'granted'", () => {
    render(
      <Harness
        defaultScopes={[]}
        initial={["tweet.read"]}
        lockedScopes={["tweet.read"]}
      />,
    );
    const granted = screen.getByRole("button", { name: /Read posts/i });
    expect(granted).toHaveAttribute("aria-pressed", "true");
    expect(granted).toBeDisabled();
    expect(granted).toHaveTextContent(/granted/i);
  });

  it("does not remove a locked scope when clicked", async () => {
    const onChange = vi.fn();
    const user = userEvent.setup();
    render(
      <Harness
        defaultScopes={[]}
        initial={["tweet.read"]}
        lockedScopes={["tweet.read"]}
        onChangeSpy={onChange}
      />,
    );
    await user.click(screen.getByRole("button", { name: /Read posts/i }));
    expect(onChange).not.toHaveBeenCalled();
  });

  it("allows adding a scope alongside locked ones (append-only)", async () => {
    const onChange = vi.fn();
    const user = userEvent.setup();
    render(
      <Harness
        defaultScopes={[]}
        initial={["tweet.read"]}
        lockedScopes={["tweet.read"]}
        onChangeSpy={onChange}
      />,
    );
    await user.click(screen.getByRole("button", { name: /Upload media/i }));
    expect(onChange).toHaveBeenLastCalledWith(
      expect.arrayContaining(["tweet.read", "media.write"]),
    );
  });

  it("shows the locked helper note when scopes can't be removed", () => {
    render(
      <Harness defaultScopes={[]} initial={["tweet.read"]} lockedScopes={["tweet.read"]} />,
    );
    expect(screen.getByText(/already authorized and locked/i)).toBeInTheDocument();
    expect(
      screen.getByText(/removing older access requires managing the grant at the provider/i),
    ).toBeInTheDocument();
    expect(screen.getByTitle(/can.t be removed here/i)).toBeInTheDocument();
  });

  // Declarative edit mode (NyxID#917 follow-up): grantedScopes drives a
  // change summary; removing a granted scope shows a warning.
  it("shows a change summary when adding a scope in edit mode", async () => {
    const user = userEvent.setup();
    render(
      <Harness
        defaultScopes={[]}
        initial={["tweet.read"]}
        grantedScopes={["tweet.read"]}
      />,
    );
    // Nothing changed yet → no summary.
    expect(screen.queryByText(/Adding:/i)).not.toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: /Upload media/i }));
    const addingLine = screen.getByText(/Adding:/i).closest("p");
    expect(addingLine).toHaveTextContent(/Upload media/);
  });

  it("shows a removal warning when a granted scope is deselected in edit mode", async () => {
    const user = userEvent.setup();
    render(
      <Harness
        defaultScopes={[]}
        initial={["tweet.read", "media.write"]}
        grantedScopes={["tweet.read", "media.write"]}
        providerName="Twitter / X"
      />,
    );
    await user.click(screen.getByRole("button", { name: /Upload media/i }));
    expect(screen.getByText(/Removing:/i)).toBeInTheDocument();
    expect(screen.getByText(/may stop apps that rely on it/i)).toBeInTheDocument();
  });

  it("shows one selected media permission for X and preserves its recorded spelling on edits", async () => {
    const onChange = vi.fn();
    const props = {
      catalogSlug: "api-twitter", catalog: CATALOG, defaultScopes: ["media.write"],
      grantedScopes: ["media.write"], value: ["media"], onChange,
    };
    const view = render(<UpstreamScopePicker {...props} />);
    const media = screen.getByRole("button", { name: /Upload media/i });
    expect(media).toHaveAttribute("aria-pressed", "true");
    expect(screen.queryByRole("button", { name: /^media$/ })).toBeNull();
    expect(screen.queryByText(/Removing:/i)).toBeNull();
    await userEvent.click(screen.getByRole("button", { name: /Read posts/i }));
    expect(onChange).toHaveBeenLastCalledWith(["tweet.read", "media"]);
    await userEvent.click(media);
    expect(onChange).toHaveBeenLastCalledWith([]);
    view.rerender(<UpstreamScopePicker {...props} lockedScopes={["media"]} />);
    expect(screen.getByRole("button", { name: /Upload media/i })).toBeDisabled();
    view.rerender(<UpstreamScopePicker {...{ ...props, catalogSlug: "other" }} />);
    expect(screen.getByRole("button", { name: /Upload media/i })).toHaveAttribute("aria-pressed", "false");
  });

  it("allows deselecting a granted scope when it is not locked", async () => {
    const onChange = vi.fn();
    const user = userEvent.setup();
    render(
      <Harness
        defaultScopes={[]}
        initial={["tweet.read", "media.write"]}
        grantedScopes={["tweet.read", "media.write"]}
        onChangeSpy={onChange}
      />,
    );
    await user.click(screen.getByRole("button", { name: /Upload media/i }));
    expect(onChange).toHaveBeenLastCalledWith(["tweet.read"]);
  });

  it("shows default scopes as pills even when absent from the catalog", () => {
    render(
      <Harness catalog={[]} defaultScopes={["offline_access"]} initial={["offline_access"]} />,
    );
    const pill = screen.getByRole("button", { name: /offline_access/i });
    expect(pill).toHaveAttribute("aria-pressed", "true");
    expect(pill).toHaveTextContent(/default/i);
  });

  // ── Platform-app allowlist gating (one-click connectors) ────────

  it("disables scopes outside the platform allowlist with an own-app marker", () => {
    render(
      <Harness
        platformAllowlist={["tweet.read"]}
        providerName="Twitter / X"
      />,
    );
    const allowed = screen.getByRole("button", { name: /Read posts/i });
    const gated = screen.getByRole("button", { name: /Upload media/i });
    expect(allowed).toBeEnabled();
    expect(gated).toBeDisabled();
    expect(gated).toHaveTextContent(/own app/i);
    // Legend explains the marker + points at the BYO path.
    expect(
      screen.getByText(/aren.t offered on NyxID.s shared/i),
    ).toBeInTheDocument();
  });

  it("does not gate anything when platformAllowlist is absent (BYO path)", () => {
    render(<Harness platformAllowlist={null} />);
    expect(screen.getByRole("button", { name: /Upload media/i })).toBeEnabled();
    expect(screen.queryByText(/own app/i)).not.toBeInTheDocument();
  });

  it("rejects custom scopes outside the platform allowlist instead of adding them", async () => {
    const onChange = vi.fn();
    const user = userEvent.setup();
    render(
      <Harness platformAllowlist={["tweet.read"]} onChangeSpy={onChange} />,
    );
    await user.type(
      screen.getByPlaceholderText(/custom.scope/i),
      "admin.sneaky",
    );
    await user.click(screen.getByRole("button", { name: /^Add$/i }));
    expect(onChange).not.toHaveBeenCalled();
    expect(
      screen.getByText(/not available on NyxID.s shared app/i),
    ).toBeInTheDocument();
  });
});
