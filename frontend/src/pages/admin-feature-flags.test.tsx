import "@/i18n";
import {
  act,
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { AdminFeatureFlagsPage } from "./admin-feature-flags";
import { useAuthStore } from "@/stores/auth-store";
import type { User } from "@/types/api";

const {
  mockUseFlags,
  mockUseUsers,
  mockSetFlag,
  mockClearFlag,
  mockSetMeta,
  mockCreateFlag,
} = vi.hoisted(() => ({
  mockUseFlags: vi.fn(),
  mockUseUsers: vi.fn(),
  mockSetFlag: vi.fn(),
  mockClearFlag: vi.fn(),
  mockSetMeta: vi.fn(),
  mockCreateFlag: vi.fn(),
}));

vi.mock("@/hooks/use-admin-feature-flags", () => ({
  useAdminFeatureFlags: mockUseFlags,
  useFeatureFlagHistory: () => ({
    data: undefined,
    isLoading: false,
    error: null,
  }),
  useCreateFeatureFlag: () => ({
    mutateAsync: mockCreateFlag,
    isPending: false,
  }),
  useFeatureFlagTargets: (
    _flagKey: string,
    kind: string,
    search: string | undefined,
    limit: number,
    enabled: boolean,
  ) =>
    mockUseUsers(1, limit, search, kind, ...(limit === 8 ? [{ enabled }] : [])),
  useSetAdminFeatureFlag: () => ({
    mutateAsync: mockSetFlag,
    isPending: false,
  }),
  useClearAdminFeatureFlag: () => ({
    mutateAsync: mockClearFlag,
    isPending: false,
  }),
  useUpdateAdminFeatureFlagMetadata: () => ({
    mutateAsync: mockSetMeta,
    isPending: false,
  }),
}));

vi.mock("@/hooks/use-admin", () => ({
  useAdminUsers: mockUseUsers,
}));

function flagFixture(
  overrides: Partial<{
    description: string;
    code_description: string;
    custom_description: string | null;
    owner: string | null;
    metadata_updated_at: string | null;
    global_override: boolean | null;
    org_overrides: unknown[];
    user_overrides: unknown[];
  }> = {},
) {
  return {
    key: "experimental:ai-assistant",
    description: "AI Assistant chat surface.",
    code_description: "AI Assistant chat surface.",
    custom_description: null,
    owner: null,
    metadata_updated_at: null,
    metadata_updated_by: null,
    default_enabled: false,
    global_override: null,
    org_overrides: [],
    user_overrides: [],
    ...overrides,
  };
}

/**
 * Serves the unsearched person page (per_page 8) the picker asks for on focus,
 * and an empty page for every other call.
 */
function defaultSuggestionsMock() {
  return (
    _page: number,
    perPage: number,
    search?: string,
    kind?: string,
    options?: { enabled?: boolean },
  ) => {
    const isDefaults =
      perPage === 8 && !search && kind === "person" && options?.enabled;
    return {
      data: isDefaults
        ? {
            users: Array.from({ length: 8 }, (_, index) => ({
              id: `user-${index}`,
              email: `suggested-${index}@example.com`,
            })),
            total: 200,
            page: 1,
            per_page: 8,
          }
        : { users: [], total: 0, page: 1, per_page: perPage },
      isLoading: false,
    };
  };
}

function adminUser(): User {
  return {
    id: "admin-1",
    email: "admin@example.com",
    display_name: "Admin",
    avatar_url: null,
    email_verified: true,
    mfa_enabled: false,
    is_admin: true,
    role: "admin",
    is_active: true,
    created_at: "2026-01-01T00:00:00Z",
  };
}

function operatorUser(): User {
  return {
    ...adminUser(),
    id: "operator-1",
    email: "operator@example.com",
    display_name: "Operator",
    is_admin: false,
    is_operator: true,
    role: "operator",
  };
}

beforeEach(() => {
  mockSetFlag.mockReset().mockResolvedValue(undefined);
  mockClearFlag.mockReset().mockResolvedValue(undefined);
  mockSetMeta.mockReset().mockImplementation(async ({ body }) => {
    const current = mockUseFlags().data.flags[0];
    return {
      ...current,
      custom_description:
        body.description === undefined
          ? current.custom_description
          : body.description,
      owner: body.owner === undefined ? current.owner : body.owner,
    };
  });
  mockUseUsers.mockReset().mockReturnValue({
    data: { users: [], total: 201, page: 1, per_page: 20 },
    isLoading: false,
  });
  useAuthStore.setState({
    user: adminUser(),
    isAuthenticated: true,
    isLoading: false,
  });
});

describe("AdminFeatureFlagsPage", () => {
  it("only offers a global switch for credit offers", () => {
    const key = "billing:claims-refills";
    mockUseFlags.mockReturnValue({
      data: { flags: [{ ...flagFixture(), key }] },
      isLoading: false,
      error: null,
    });
    render(<AdminFeatureFlagsPage />);
    const row = within(screen.getByTestId(`flag-${key}`));
    fireEvent.click(row.getByRole("button", { expanded: false }));
    expect(row.getByLabelText("All users (rollout / killswitch)")).toBeVisible();
    expect(row.queryByText("By organization")).toBeNull();
    expect(row.queryByText("By user")).toBeNull();
  });

  it("renders registry flags returned by the API", () => {
    mockUseFlags.mockReturnValue({
      data: { flags: [flagFixture({ global_override: true })] },
      isLoading: false,
      error: null,
    });

    render(<AdminFeatureFlagsPage />);
    expect(screen.getByText("experimental:ai-assistant")).toBeInTheDocument();
    const row = screen.getByTestId("flag-experimental:ai-assistant");
    expect(within(row).getByText("On globally")).toHaveAttribute(
      "title",
      "Global · Enabled",
    );
    expect(
      within(row).getByRole("cell", { name: "Disabled" }),
    ).toBeInTheDocument();
    expect(screen.queryByText("No feature flags")).not.toBeInTheDocument();
  });

  it("names the flag that decides the default until a global value is set", () => {
    const key = "assistant:workspaces";
    const follows = "assistant:guild";
    const show = (global_override: boolean | null) =>
      mockUseFlags.mockReturnValue({
        data: { flags: [{ ...flagFixture({ global_override }), key, follows }] },
        isLoading: false,
        error: null,
      });
    show(null);
    const { rerender } = render(<AdminFeatureFlagsPage />);
    const row = screen.getByTestId(`flag-${key}`);
    expect(within(row).getByText(`Follows ${follows}`)).toBeInTheDocument();
    expect(within(row).getByRole("cell", { name: "Inherited" })).toBeInTheDocument();
    fireEvent.click(within(row).getByRole("button", { expanded: false }));
    expect(within(row).getByText(/^Whoever has assistant:guild also has this flag\./)).toBeVisible();
    show(false);
    rerender(<AdminFeatureFlagsPage />);
    expect(within(row).getByText("Off globally")).toBeInTheDocument();
    expect(within(row).queryByText(`Follows ${follows}`)).not.toBeInTheDocument();
  });

  it("shows the empty state only for an empty registry response", () => {
    mockUseFlags.mockReturnValue({
      data: { flags: [] },
      isLoading: false,
      error: null,
    });

    render(<AdminFeatureFlagsPage />);
    expect(screen.getByText("No feature flags")).toBeInTheDocument();
  });

  it("resolves an existing override label independently of search results", () => {
    mockUseFlags.mockReturnValue({
      data: {
        flags: [
          flagFixture({
            user_overrides: [
              {
                user_id: "user-outside-page",
                user_email: "existing@example.com",
                user_display_name: null,
                enabled: true,
                updated_at: "2026-07-17T00:00:00Z",
                updated_by: "admin-1",
              },
            ],
          }),
        ],
      },
      isLoading: false,
      error: null,
    });

    render(<AdminFeatureFlagsPage />);
    expect(screen.getAllByText("existing@example.com")[0]).toBeInTheDocument();
  });

  it("renders org overrides with their display name and slug", () => {
    mockUseFlags.mockReturnValue({
      data: {
        flags: [
          flagFixture({
            org_overrides: [
              {
                org_id: "org-1",
                org_display_name: "Acme Corp",
                org_slug: "acme",
                enabled: true,
                updated_at: "2026-07-17T00:00:00Z",
                updated_by: "admin-1",
              },
            ],
          }),
        ],
      },
      isLoading: false,
      error: null,
    });

    render(<AdminFeatureFlagsPage />);
    expect(screen.getAllByText("Acme Corp (acme)")[0]).toBeInTheDocument();
  });

  it("shows loading and error states", () => {
    mockUseFlags.mockReturnValue({
      data: undefined,
      isLoading: true,
      error: null,
    });
    const { rerender } = render(<AdminFeatureFlagsPage />);
    expect(screen.getByLabelText("Loading feature flags")).toBeInTheDocument();

    mockUseFlags.mockReturnValue({
      data: undefined,
      isLoading: false,
      error: new Error("failed"),
    });
    rerender(<AdminFeatureFlagsPage />);
    expect(
      screen.getByText("Failed to load feature flags"),
    ).toBeInTheDocument();
  });

  it("finds a user beyond the unsearched first page with server search", async () => {
    mockUseFlags.mockReturnValue({
      data: { flags: [flagFixture()] },
      isLoading: false,
      error: null,
    });
    mockUseUsers.mockImplementation(
      (_page: number, _perPage: number, search?: string, kind?: string) => ({
        data:
          kind === "person" && search === "late@example.com"
            ? {
                users: [{ id: "user-201", email: "late@example.com" }],
                total: 1,
                page: 1,
                per_page: 20,
              }
            : { users: [], total: 201, page: 1, per_page: 20 },
        isLoading: false,
      }),
    );

    render(<AdminFeatureFlagsPage />);
    fireEvent.click(screen.getByText("experimental:ai-assistant"));
    fireEvent.change(screen.getByLabelText("Search users by email"), {
      target: { value: "late@example.com" },
    });

    await waitFor(() =>
      expect(mockUseUsers).toHaveBeenCalledWith(
        1,
        20,
        "late@example.com",
        "person",
      ),
    );
    expect(await screen.findByText("late@example.com")).toBeInTheDocument();
  });

  it("suggests the first accounts with a remainder hint when search is focused", async () => {
    mockUseFlags.mockReturnValue({
      data: { flags: [flagFixture()] },
      isLoading: false,
      error: null,
    });
    mockUseUsers.mockImplementation(defaultSuggestionsMock());

    render(<AdminFeatureFlagsPage />);
    fireEvent.click(screen.getByText("experimental:ai-assistant"));
    // Nothing is suggested — and no request fans out — until the admin
    // actually opens the dropdown.
    expect(
      screen.queryByText("suggested-0@example.com"),
    ).not.toBeInTheDocument();
    expect(mockUseUsers).toHaveBeenCalledWith(1, 8, undefined, "person", {
      enabled: false,
    });

    fireEvent.focusIn(screen.getByLabelText("Search users by email"));

    // Over-fetches 8 and shows 5, so exclusions can't leave the list short.
    expect(
      await screen.findByText("suggested-0@example.com"),
    ).toBeInTheDocument();
    expect(screen.getByText("suggested-4@example.com")).toBeInTheDocument();
    expect(
      screen.queryByText("suggested-5@example.com"),
    ).not.toBeInTheDocument();
    // total (200) minus the 5 shown.
    expect(
      screen.getByText("More accounts — keep typing to narrow"),
    ).toBeInTheDocument();
    expect(mockUseUsers).toHaveBeenCalledWith(1, 8, undefined, "person", {
      enabled: true,
    });
  });

  it("stages an override from a default suggestion", async () => {
    mockUseFlags.mockReturnValue({
      data: { flags: [flagFixture()] },
      isLoading: false,
      error: null,
    });
    mockUseUsers.mockImplementation(defaultSuggestionsMock());

    render(<AdminFeatureFlagsPage />);
    fireEvent.click(screen.getByText("experimental:ai-assistant"));
    fireEvent.focusIn(screen.getByLabelText("Search users by email"));
    fireEvent.click(await screen.findByText("suggested-2@example.com"));

    fireEvent.click(screen.getByText("Apply changes"));
    expect(mockSetFlag).not.toHaveBeenCalled();
    fireEvent.click(
      await screen.findByRole("button", { name: "Confirm changes" }),
    );
    await waitFor(() =>
      expect(mockSetFlag).toHaveBeenCalledWith({
        flagKey: "experimental:ai-assistant",
        body: { target_kind: "user", target_key: "user-2", enabled: true },
      }),
    );
    expect(mockSetFlag).toHaveBeenCalledTimes(1);
  });

  it("stages an org from the org search and applies an org-scoped override", async () => {
    mockUseFlags.mockReturnValue({
      data: { flags: [flagFixture()] },
      isLoading: false,
      error: null,
    });
    mockUseUsers.mockImplementation(
      (_page: number, _perPage: number, search?: string, kind?: string) => ({
        data:
          kind === "org" && search === "acme"
            ? {
                users: [
                  {
                    id: "org-9",
                    email: "org-acme@nyxid.local",
                    display_name: "Acme Corp",
                    slug: "acme",
                  },
                ],
                total: 1,
                page: 1,
                per_page: 20,
              }
            : { users: [], total: 0, page: 1, per_page: 20 },
        isLoading: false,
      }),
    );

    render(<AdminFeatureFlagsPage />);
    fireEvent.click(screen.getByText("experimental:ai-assistant"));
    fireEvent.change(screen.getByLabelText("Search organizations by name"), {
      target: { value: "acme" },
    });
    fireEvent.click(await screen.findByText("Acme Corp"));

    // The pick stages an enabled org override; applying must send an
    // org-scoped write, never a global one (regression: NyxID killswitch).
    fireEvent.click(screen.getByText("Apply changes"));
    expect(mockSetFlag).not.toHaveBeenCalled();
    fireEvent.click(
      await screen.findByRole("button", { name: "Confirm changes" }),
    );
    await waitFor(() =>
      expect(mockSetFlag).toHaveBeenCalledWith({
        flagKey: "experimental:ai-assistant",
        body: {
          target_kind: "org",
          target_key: "org-9",
          enabled: true,
        },
      }),
    );
    expect(mockSetFlag).toHaveBeenCalledTimes(1);
    expect(mockClearFlag).not.toHaveBeenCalled();
  });

  it("tolerates a backend response without org_overrides (deploy skew)", () => {
    const legacy = flagFixture() as Record<string, unknown>;
    delete legacy["org_overrides"];
    mockUseFlags.mockReturnValue({
      data: { flags: [legacy] },
      isLoading: false,
      error: null,
    });

    render(<AdminFeatureFlagsPage />);
    expect(screen.getByText("experimental:ai-assistant")).toBeInTheDocument();
  });

  it("PATCHes only the edited description and owner after review", async () => {
    mockUseFlags.mockReturnValue({
      data: { flags: [flagFixture()] },
      isLoading: false,
      error: null,
    });

    render(<AdminFeatureFlagsPage />);
    fireEvent.click(screen.getByText("experimental:ai-assistant"));

    // The editor starts empty and shows the code description as a hint, so an
    // untouched flag never silently persists a copy of it.
    const description = screen.getByLabelText(
      "Description — what this flag controls",
    );
    expect(description).toHaveValue("");
    expect(description).toHaveAttribute(
      "placeholder",
      "AI Assistant chat surface.",
    );
    expect(screen.getByText("Save details")).toBeDisabled();

    fireEvent.change(description, {
      target: { value: "  Gates the assistant sidebar entry.  " },
    });
    fireEvent.change(screen.getByLabelText("Owner — who to ask about it"), {
      target: { value: " Platform team " },
    });
    fireEvent.click(screen.getByText("Save details"));
    fireEvent.click(
      await screen.findByRole("button", { name: "Confirm changes" }),
    );

    await waitFor(() =>
      expect(mockSetMeta).toHaveBeenCalledWith({
        flagKey: "experimental:ai-assistant",
        body: {
          description: "Gates the assistant sidebar entry.",
          owner: "Platform team",
        },
      }),
    );
  });

  it("shows the admin description plus owner and can reset to the code default", async () => {
    mockUseFlags.mockReturnValue({
      data: {
        flags: [
          flagFixture({
            description: "Custom explanation.",
            custom_description: "Custom explanation.",
            owner: "Growth team",
            metadata_updated_at: "2026-08-04T00:00:00Z",
          }),
        ],
      },
      isLoading: false,
      error: null,
    });

    render(<AdminFeatureFlagsPage />);
    // The owner is visible on the collapsed card, so a flag list reads as
    // owned without expanding every row.
    expect(screen.getByText("Growth team")).toBeInTheDocument();
    expect(screen.getByText("Custom explanation.")).toBeInTheDocument();

    fireEvent.click(screen.getByText("experimental:ai-assistant"));
    expect(
      screen.getByLabelText("Description — what this flag controls"),
    ).toHaveValue("Custom explanation.");

    // Clearing the description sends null, which restores the code default.
    fireEvent.click(screen.getByText("Use default description"));
    fireEvent.click(screen.getByText("Save details"));
    fireEvent.click(
      await screen.findByRole("button", { name: "Confirm changes" }),
    );
    await waitFor(() =>
      expect(mockSetMeta).toHaveBeenCalledWith({
        flagKey: "experimental:ai-assistant",
        body: { description: null },
      }),
    );
  });

  it("matches a search against the owner", () => {
    mockUseFlags.mockReturnValue({
      data: {
        flags: [
          flagFixture({ owner: "Growth team" }),
          { ...flagFixture(), key: "experimental:billing", owner: null },
        ],
      },
      isLoading: false,
      error: null,
    });

    render(<AdminFeatureFlagsPage />);
    fireEvent.change(screen.getByLabelText("Search feature flags"), {
      target: { value: "growth" },
    });

    expect(screen.getByText("experimental:ai-assistant")).toBeInTheDocument();
    expect(screen.getByText("experimental:billing")).not.toBeVisible();
  });

  it("shows operators the flag details read-only", () => {
    useAuthStore.setState({ user: operatorUser() });
    mockUseFlags.mockReturnValue({
      data: {
        flags: [
          flagFixture({
            description: "Custom explanation.",
            custom_description: "Custom explanation.",
            owner: "Growth team",
          }),
        ],
      },
      isLoading: false,
      error: null,
    });

    render(<AdminFeatureFlagsPage />);
    fireEvent.click(screen.getByText("experimental:ai-assistant"));

    expect(
      screen.queryByLabelText("Description — what this flag controls"),
    ).not.toBeInTheDocument();
    expect(screen.queryByText("Save details")).not.toBeInTheDocument();
    expect(screen.getAllByText("Growth team").length).toBeGreaterThan(0);
  });

  it("shows operators a read-only view without pickers or apply controls", () => {
    useAuthStore.setState({ user: operatorUser() });
    mockUseFlags.mockReturnValue({
      data: {
        flags: [
          flagFixture({
            org_overrides: [
              {
                org_id: "org-1",
                org_display_name: "ChronoAI",
                org_slug: "chronoai",
                enabled: true,
                updated_at: "2026-07-17T00:00:00Z",
                updated_by: "admin-1",
              },
            ],
          }),
        ],
      },
      isLoading: false,
      error: null,
    });

    render(<AdminFeatureFlagsPage />);
    fireEvent.click(screen.getByText("experimental:ai-assistant"));

    expect(
      screen.queryByLabelText("Search organizations by name"),
    ).not.toBeInTheDocument();
    expect(
      screen.queryByLabelText("Search users by email"),
    ).not.toBeInTheDocument();
    // Scope selects are disabled, so no draft can be staged.
    expect(screen.getByLabelText("ChronoAI (chronoai)")).toBeDisabled();
    expect(
      screen.getByLabelText("All users (rollout / killswitch)"),
    ).toBeDisabled();
    expect(screen.queryByText("Apply changes")).not.toBeInTheDocument();
  });
});

it.each([false, true])(
  "hydrates pristine metadata after a refetch (previously opened: %s)",
  (opened) => {
    mockUseFlags.mockReturnValue({
      data: {
        flags: [
          flagFixture({
            owner: "Old owner",
            custom_description: "Old description",
          }),
        ],
      },
      isLoading: false,
      error: null,
    });
    const view = render(<AdminFeatureFlagsPage />);
    if (opened) fireEvent.click(screen.getByText("experimental:ai-assistant"));
    mockUseFlags.mockReturnValue({
      data: {
        flags: [
          flagFixture({
            owner: "New owner",
            custom_description: "New description",
          }),
        ],
      },
      isLoading: false,
      error: null,
    });
    view.rerender(<AdminFeatureFlagsPage />);
    if (!opened) fireEvent.click(screen.getByText("experimental:ai-assistant"));
    expect(screen.getByLabelText("Owner — who to ask about it")).toHaveValue(
      "New owner",
    );
    expect(
      screen.getByLabelText("Description — what this flag controls"),
    ).toHaveValue("New description");
    expect(screen.getByRole("button", { name: "Save details" })).toBeDisabled();
    expect(
      screen.queryByText(/Saved values changed while/),
    ).not.toBeInTheDocument();
    expect(mockSetMeta).not.toHaveBeenCalled();
  },
);

it("retains a dirty metadata draft through a changed refetch while collapsed and filtered", () => {
  mockUseFlags.mockReturnValue({
    data: {
      flags: [flagFixture({ owner: "Old owner", custom_description: "Saved" })],
    },
    isLoading: false,
    error: null,
  });
  const view = render(<AdminFeatureFlagsPage />);
  fireEvent.click(screen.getByText("experimental:ai-assistant"));
  fireEvent.change(screen.getByLabelText("Owner — who to ask about it"), {
    target: { value: "Draft owner" },
  });
  fireEvent.click(screen.getByText("experimental:ai-assistant"));
  fireEvent.change(screen.getByLabelText("Search feature flags"), {
    target: { value: "hidden" },
  });
  mockUseFlags.mockReturnValue({
    data: {
      flags: [
        flagFixture({
          owner: "Remote owner",
          custom_description: "Remote description",
        }),
      ],
    },
    isLoading: false,
    error: null,
  });
  view.rerender(<AdminFeatureFlagsPage />);
  fireEvent.change(screen.getByLabelText("Search feature flags"), {
    target: { value: "" },
  });
  fireEvent.click(screen.getByText("experimental:ai-assistant"));
  expect(screen.getByLabelText("Owner — who to ask about it")).toHaveValue(
    "Draft owner",
  );
  expect(
    screen.getByLabelText("Description — what this flag controls"),
  ).toHaveValue("Saved");
  expect(screen.getByRole("button", { name: "Save details" })).toBeDisabled();
  expect(screen.getByText(/Saved values changed while/)).toBeInTheDocument();
  expect(mockSetMeta).not.toHaveBeenCalled();
});

it("hydrates observed remote metadata when a dirty draft is manually reverted to its baseline", () => {
  mockUseFlags.mockReturnValue({
    data: {
      flags: [
        flagFixture({
          owner: "Original owner",
          custom_description: "Original description",
        }),
      ],
    },
    isLoading: false,
    error: null,
  });
  const view = render(<AdminFeatureFlagsPage />);
  fireEvent.click(screen.getByText("experimental:ai-assistant"));
  const owner = screen.getByLabelText("Owner — who to ask about it");
  const description = screen.getByLabelText(
    "Description — what this flag controls",
  );
  fireEvent.change(owner, { target: { value: "Draft owner" } });
  fireEvent.change(description, { target: { value: "Draft description" } });
  mockUseFlags.mockReturnValue({
    data: {
      flags: [
        flagFixture({
          owner: "Remote owner",
          custom_description: "Remote description",
        }),
      ],
    },
    isLoading: false,
    error: null,
  });
  view.rerender(<AdminFeatureFlagsPage />);
  expect(owner).toHaveValue("Draft owner");
  expect(description).toHaveValue("Draft description");
  fireEvent.change(owner, { target: { value: "Original owner" } });
  expect(description).toHaveValue("Draft description");
  fireEvent.change(description, { target: { value: "Original description" } });
  expect(owner).toHaveValue("Remote owner");
  expect(description).toHaveValue("Remote description");
  expect(screen.getByRole("button", { name: "Save details" })).toBeDisabled();
  expect(
    screen.queryByText(/Saved values changed while/),
  ).not.toBeInTheDocument();
  expect(mockSetMeta).not.toHaveBeenCalled();
});

it("keeps its own saved values when a deferred refetch still contains the old edited field", async () => {
  mockUseFlags.mockReturnValue({
    data: {
      flags: [
        flagFixture({
          owner: "Original owner",
          custom_description: "Original description",
        }),
      ],
    },
    isLoading: false,
    error: null,
  });
  const view = render(<AdminFeatureFlagsPage />);
  fireEvent.click(screen.getByText("experimental:ai-assistant"));
  fireEvent.change(
    screen.getByLabelText("Description — what this flag controls"),
    { target: { value: "Draft description" } },
  );
  // Refetch an unrelated owner edit while this description draft remains dirty.
  // Keep that fetched snapshot in the mock even after PATCH returns its saved values.
  mockUseFlags.mockReturnValue({
    data: {
      flags: [
        flagFixture({
          owner: "Remote owner",
          custom_description: "Original description",
        }),
      ],
    },
    isLoading: false,
    error: null,
  });
  view.rerender(<AdminFeatureFlagsPage />);
  fireEvent.click(screen.getByRole("button", { name: "Save details" }));
  fireEvent.click(
    await screen.findByRole("button", { name: "Confirm changes" }),
  );
  await waitFor(() =>
    expect(
      screen.queryByRole("dialog", { name: "Review changes" }),
    ).not.toBeInTheDocument(),
  );
  expect(mockSetMeta).toHaveBeenCalledExactlyOnceWith({
    flagKey: "experimental:ai-assistant",
    body: { description: "Draft description" },
  });
  expect(
    screen.getByLabelText("Description — what this flag controls"),
  ).toHaveValue("Draft description");
  expect(screen.getByLabelText("Owner — who to ask about it")).toHaveValue(
    "Remote owner",
  );
  expect(screen.getByRole("button", { name: "Save details" })).toBeDisabled();
  expect(
    screen.queryByText(/Saved values changed while/),
  ).not.toBeInTheDocument();
});

it("retains metadata drafts across cached errors, filtering and collapse, and patches only the edited field", async () => {
  const data = {
    flags: [
      flagFixture({ owner: "Existing owner", custom_description: "Saved" }),
    ],
  };
  mockUseFlags.mockReturnValue({ data, isLoading: false, error: null });
  const view = render(<AdminFeatureFlagsPage />);
  fireEvent.click(screen.getByText("experimental:ai-assistant"));
  fireEvent.change(
    screen.getByLabelText("Description — what this flag controls"),
    { target: { value: "Draft" } },
  );
  mockUseFlags.mockReturnValue({
    data,
    isLoading: false,
    error: new Error("Offline"),
  });
  view.rerender(<AdminFeatureFlagsPage />);
  fireEvent.change(screen.getByLabelText("Search feature flags"), {
    target: { value: "hidden" },
  });
  fireEvent.change(screen.getByLabelText("Search feature flags"), {
    target: { value: "" },
  });
  fireEvent.click(screen.getByText("experimental:ai-assistant"));
  fireEvent.click(screen.getByText("experimental:ai-assistant"));
  expect(
    screen.getByLabelText("Description — what this flag controls"),
  ).toHaveValue("Draft");
  fireEvent.click(screen.getByText("Save details"));
  fireEvent.click(
    await screen.findByRole("button", { name: "Confirm changes" }),
  );
  await waitFor(() =>
    expect(mockSetMeta).toHaveBeenCalledExactlyOnceWith({
      flagKey: "experimental:ai-assistant",
      body: { description: "Draft" },
    }),
  );
  await waitFor(() =>
    expect(
      screen.queryByRole("dialog", { name: "Review changes" }),
    ).not.toBeInTheDocument(),
  );
  expect(
    screen.queryByText(/Saved values changed while/),
  ).not.toBeInTheDocument();
  expect(
    screen.getByLabelText("Description — what this flag controls"),
  ).toHaveValue("Draft");
});

it("retains failed rollout changes and newer edits while consuming only the reviewed successes", async () => {
  let finishFirst!: () => void;
  mockSetFlag.mockImplementation(({ flagKey }) =>
    flagKey === "experimental:ai-assistant"
      ? new Promise<void>((resolve) => {
          finishFirst = resolve;
        })
      : Promise.reject(new Error("Write failed")),
  );
  const flags = [
    flagFixture(),
    { ...flagFixture(), key: "experimental:billing" },
  ];
  mockUseFlags.mockReturnValue({
    data: { flags },
    isLoading: false,
    error: null,
  });
  const view = render(<AdminFeatureFlagsPage />);
  for (const flag of flags) fireEvent.click(screen.getByText(flag.key));
  const globals = screen.getAllByLabelText("All users (rollout / killswitch)");
  // Scope buttons are deliberately exercised during the pending write as well:
  // a newer draft must survive even when input reaches the page programmatically.
  async function selectScope(index: number, name: string) {
    fireEvent.pointerDown(globals[index]!, {
      button: 0,
      ctrlKey: false,
      pointerType: "mouse",
    });
    fireEvent.click(await screen.findByRole("option", { name, hidden: true }));
  }
  await selectScope(0, "Enabled");
  await selectScope(1, "Enabled");
  fireEvent.click(screen.getByRole("button", { name: "Apply changes" }));
  expect(mockSetFlag).not.toHaveBeenCalled();
  fireEvent.click(screen.getByRole("button", { name: "Confirm changes" }));
  await waitFor(() => expect(mockSetFlag).toHaveBeenCalledTimes(2));
  fireEvent.click(screen.getByRole("button", { name: "Confirm changes" }));
  expect(mockSetFlag).toHaveBeenCalledTimes(2);
  await selectScope(0, "Disabled");
  flags[0] = flagFixture({ global_override: true });
  await act(async () => {
    finishFirst();
  });
  view.rerender(<AdminFeatureFlagsPage />);
  expect(screen.getByText("2 unsaved changes")).toBeInTheDocument();
  mockSetFlag.mockResolvedValue(undefined);
  fireEvent.click(screen.getByRole("button", { name: "Apply changes" }));
  fireEvent.click(screen.getByRole("button", { name: "Confirm changes" }));
  await waitFor(() => expect(mockSetFlag).toHaveBeenCalledTimes(4));
  expect(mockSetFlag.mock.calls[2]?.[0]).toEqual({
    flagKey: "experimental:ai-assistant",
    body: { target_kind: "global", target_key: null, enabled: false },
  });
  expect(mockSetFlag.mock.calls[3]?.[0]).toEqual({
    flagKey: "experimental:billing",
    body: { target_kind: "global", target_key: null, enabled: true },
  });
});

it("lets a regular feature flag operator create flags and edit owned flags", async () => {
  useAuthStore.setState({
    user: {
      id: "operator-user",
      is_admin: false,
      role: "user",
      capabilities: { read_feature_flags: true, create_feature_flags: true },
    } as User,
  });
  mockUseFlags.mockReturnValue({
    data: {
      flags: [
        {
          ...flagFixture(),
          key: "team:mine",
          can_edit: true,
          created_by: "operator-user",
        },
      ],
    },
    isLoading: false,
  });
  mockCreateFlag.mockResolvedValue({ key: "team:new" });
  render(<AdminFeatureFlagsPage />);
  expect(screen.queryByRole("button", { name: "Feature access" })).toBeNull();
  fireEvent.click(screen.getByText("Create feature flag"));
  fireEvent.change(screen.getByLabelText("Flag key"), {
    target: { value: "team:new" },
  });
  fireEvent.change(screen.getByLabelText("Description"), {
    target: { value: "My rollout" },
  });
  fireEvent.click(screen.getByRole("button", { name: "Create flag" }));
  await waitFor(() =>
    expect(mockCreateFlag).toHaveBeenCalledWith({
      key: "team:new",
      description: "My rollout",
      default_enabled: false,
    }),
  );
  fireEvent.click(screen.getByText("team:mine"));
  expect(screen.getByLabelText("Search users by email")).toBeInTheDocument();
});

it("uses per-flag authorization for a feature flag admin without platform admin", () => {
  useAuthStore.setState({
    user: {
      id: "flag-admin",
      is_admin: false,
      role: "user",
      capabilities: {
        read_feature_flags: true,
        create_feature_flags: true,
        manage_all_feature_flags: true,
      },
    } as User,
  });
  mockUseFlags.mockReturnValue({
    data: { flags: [{ ...flagFixture(), can_edit: true, created_by: null }] },
    isLoading: false,
  });
  render(<AdminFeatureFlagsPage />);
  fireEvent.click(screen.getByText("experimental:ai-assistant"));
  expect(screen.getByLabelText("Search users by email")).toBeInTheDocument();
});

it("keeps another creator's flags read-only when the API denies editing", () => {
  useAuthStore.setState({
    user: {
      id: "operator-user",
      is_admin: false,
      role: "operator",
      capabilities: { create_feature_flags: true },
    } as User,
  });
  mockUseFlags.mockReturnValue({
    data: {
      flags: [
        { ...flagFixture(), can_edit: false, created_by: "someone-else" },
      ],
    },
    isLoading: false,
  });
  render(<AdminFeatureFlagsPage />);
  fireEvent.click(screen.getByText("experimental:ai-assistant"));
  expect(
    screen.queryByLabelText("Search users by email"),
  ).not.toBeInTheDocument();
  expect(screen.getByText("Create feature flag")).toBeInTheDocument();
});

describe("feature flag organization", () => {
  function loadFlags() {
    mockUseFlags.mockReturnValue({
      data: {
        flags: [
          {
            ...flagFixture(),
            key: "assistant:voice",
            group: "Assistant",
            tags: ["voice"],
            sunset: false,
          },
          {
            ...flagFixture(),
            key: "nyxbot:slack",
            group: "Channels",
            tags: ["channels"],
            sunset: false,
          },
          {
            ...flagFixture(),
            key: "experimental:legacy",
            group: "Assistant",
            tags: ["legacy"],
            sunset: true,
            global_override: true,
          },
        ],
      },
      isLoading: false,
      error: null,
    });
  }
  it("hides sunset flags by default and keeps their live overrides in Sunset and All", () => {
    loadFlags();
    render(<AdminFeatureFlagsPage />);
    expect(screen.getByTestId("flag-experimental:legacy")).not.toBeVisible();
    expect(
      screen.getByText("1 sunset flag hidden", { exact: false }),
    ).toBeInTheDocument();
    fireEvent.mouseDown(screen.getByRole("tab", { name: /^Sunset/ }));
    expect(screen.getByTestId("flag-experimental:legacy")).toBeVisible();
    expect(screen.getByTestId("flag-assistant:voice")).not.toBeVisible();
    expect(
      within(screen.getByTestId("flag-experimental:legacy")).getByTitle(
        "Global · Enabled",
      ),
    ).toBeInTheDocument();
    fireEvent.mouseDown(screen.getByRole("tab", { name: /^All flags/ }));
    expect(screen.getByTestId("flag-assistant:voice")).toBeVisible();
    expect(screen.getByTestId("flag-experimental:legacy")).toBeVisible();
    expect(mockSetFlag).not.toHaveBeenCalled();
  });
  it("combines group and tag filtering and searches organization fields", () => {
    loadFlags();
    render(<AdminFeatureFlagsPage />);
    fireEvent.change(screen.getByLabelText("Filter by tag"), {
      target: { value: "voice" },
    });
    expect(screen.getByTestId("flag-assistant:voice")).toBeVisible();
    expect(screen.getByTestId("flag-nyxbot:slack")).not.toBeVisible();
    fireEvent.change(screen.getByLabelText("Filter by group"), {
      target: { value: "Channels" },
    });
    expect(screen.getByText("No matching flags")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Clear filters" }));
    fireEvent.change(screen.getByLabelText("Search feature flags"), {
      target: { value: "Channels" },
    });
    expect(screen.getByTestId("flag-nyxbot:slack")).toBeVisible();
    expect(screen.getByTestId("flag-assistant:voice")).not.toBeVisible();
  });
  it("preserves organization drafts across filtering and regrouping", () => {
    loadFlags();
    render(<AdminFeatureFlagsPage />);
    fireEvent.click(screen.getByText("assistant:voice"));
    const card = screen.getByTestId("flag-assistant:voice");
    fireEvent.change(within(card).getByLabelText("Group"), {
      target: { value: "New group" },
    });
    fireEvent.change(screen.getByLabelText("Filter by tag"), {
      target: { value: "channels" },
    });
    fireEvent.change(screen.getByLabelText("Group flags by"), {
      target: { value: "owner" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Clear filters" }));
    expect(within(card).getByLabelText("Group")).toHaveValue("New group");
    expect(
      within(card).getByRole("button", { name: "Save organization" }),
    ).toBeEnabled();
  });
  it("reviews organization changes and sends only edited fields with a tag precondition", async () => {
    loadFlags();
    render(<AdminFeatureFlagsPage />);
    fireEvent.click(screen.getByText("assistant:voice"));
    const card = screen.getByTestId("flag-assistant:voice");
    fireEvent.change(within(card).getByLabelText("Tags"), {
      target: { value: "voice, Beta, voice" },
    });
    fireEvent.click(
      within(card).getByRole("switch", { name: "Mark for sunset" }),
    );
    fireEvent.click(
      within(card).getByRole("button", { name: "Save organization" }),
    );
    expect(mockSetMeta).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole("button", { name: "Confirm changes" }));
    await waitFor(() =>
      expect(mockSetMeta).toHaveBeenCalledWith({
        flagKey: "assistant:voice",
        body: {
          tags: ["beta", "voice"],
          expected_tags: ["voice"],
          sunset: true,
        },
      }),
    );
    expect(mockSetFlag).not.toHaveBeenCalled();
  });
});
