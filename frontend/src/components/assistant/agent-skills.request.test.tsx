import { toast } from "sonner";
import { api, authored, calls, failure, fetchMock, json, pin, proposals, replies, show, signIn } from "./agent-skills.request-fixture";
import { confirmChanges } from "@/test-helpers/confirm-changes";
import { GroupedFormScope, GroupedFormBar } from "@/components/ui/grouped-form";
import { act, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { onlineManager, QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { expect, it, vi } from "vitest";
import { AgentSkills } from "./agent-skills";
import { useAuthStore } from "@/stores/auth-store";
import { FEATURE_FLAG } from "@/lib/feature-flags";
import type { User } from "@/types/api";
import { advanceAuthRevision } from "@/lib/auth-revision";

it("reads every pinned instruction file without creating a draft or changing the pin", async () => {
  const user = userEvent.setup();
  replies[`GET ${api}/skills/skill-id/files`] = [{ status: 200, body: {
    reference: pin,
    author: { id: "publisher", name: "Research publisher" },
    files: [
      { path: "SKILL.md", size_bytes: 21, content: "# Pinned instructions" },
      { path: "references/rules.md", size_bytes: 14, content: "<script>unsafe</script>" },
      { path: "assets/data.bin", size_bytes: 2, content: null },
    ],
  } }];
  await show();
  expect(calls("GET", `${api}/skills/skill-id/files`)).toHaveLength(0);
  await user.click(screen.getByRole("button", { name: "View instructions" }));
  const viewer = await screen.findByRole("region", { name: "Skill instructions" });
  expect(within(viewer).getByText("# Pinned instructions")).toBeVisible();
  expect(within(viewer).getByText("Research publisher · publisher")).toBeVisible();
  await user.selectOptions(within(viewer).getByRole("combobox", { name: "Skill file" }), "references/rules.md");
  expect(within(viewer).getByText("<script>unsafe</script>")).toBeVisible();
  expect(viewer.querySelector("script")).toBeNull();
  await user.selectOptions(within(viewer).getByRole("combobox", { name: "Skill file" }), "assets/data.bin");
  expect(within(viewer).getByText("Binary file; text preview is unavailable.")).toBeVisible();
  await user.click(screen.getByRole("button", { name: "Hide instructions" }));
  expect(screen.queryByRole("region", { name: "Skill instructions" })).not.toBeInTheDocument();
  await user.click(screen.getByRole("button", { name: "Back to Skills" }));
  expect(proposals).toEqual([]);
  expect(fetchMock.mock.calls.every(([, init]) => !init?.method || init.method === "GET")).toBe(true);
});

it("shows a read refusal without displaying previous content or creating a draft", async () => {
  replies[`GET ${api}/skills/skill-id/files`] = [
    { status: 200, body: { reference: pin, author: null, files: [{ path: "SKILL.md", size_bytes: 6, content: "Private instructions" }] } },
    failure(403, "forbidden", "Skill is not visible"),
  ];
  await show();
  const user = userEvent.setup();
  await user.click(screen.getByRole("button", { name: "View instructions" }));
  expect(await screen.findByText("Private instructions")).toBeVisible();
  await user.click(screen.getByRole("button", { name: "Hide instructions" }));
  await user.click(screen.getByRole("button", { name: "View instructions" }));
  expect(await screen.findByRole("alert")).toHaveTextContent("Skill is not visible");
  expect(screen.queryByText("Private instructions")).not.toBeInTheDocument();
  expect(calls("POST", `${api}/skills/skill-id/improve`)).toHaveLength(0);
});

it("allows read-only inspection while learning is off and rejects a changed pin", async () => {
  signIn([]);
  replies[`GET ${api}/skills/skill-id/files`] = [{ status: 200, body: {
    reference: { ...pin, version: "2.0.0" }, author: null,
    files: [{ path: "SKILL.md", size_bytes: 6, content: "Different pin" }],
  } }];
  await show(true);
  await userEvent.setup().click(screen.getByRole("button", { name: "View instructions" }));
  expect(await screen.findByRole("alert")).toHaveTextContent("The attached skill changed.");
  expect(screen.queryByText("Different pin")).not.toBeInTheDocument();
  expect(screen.queryByRole("button", { name: "Create improvement draft for research" })).not.toBeInTheDocument();
  expect(fetchMock.mock.calls.every(([, init]) => !init?.method || init.method === "GET")).toBe(true);
});

it("rechecks permission after Back before displaying a retained instruction viewer", async () => {
  replies[`GET ${api}/skills/skill-id/files`] = [
    { status: 200, body: { reference: pin, author: null, files: [{ path: "SKILL.md", size_bytes: 6, content: "Private instructions" }] } },
    failure(403, "forbidden", "Access was revoked"),
  ];
  const user = userEvent.setup();
  await show();
  await user.click(screen.getByRole("button", { name: "View instructions" }));
  expect(await screen.findByText("Private instructions")).toBeVisible();
  await user.click(screen.getByRole("button", { name: "Back to Skills" }));
  expect(screen.queryByText("Private instructions")).not.toBeInTheDocument();
  await user.click(screen.getByRole("button", { name: /^research/ }));
  expect(await screen.findByRole("alert")).toHaveTextContent("Access was revoked");
  expect(screen.queryByText("Private instructions")).not.toBeInTheDocument();
  expect(calls("GET", `${api}/skills/skill-id/files`)).toHaveLength(2);
  expect(proposals).toEqual([]);
});

it.each(["Hide", "Back"])("withholds cached instructions while an offline %s reopening waits to revalidate", async (navigation) => {
  replies[`GET ${api}/skills/skill-id/files`] = [
    { status: 200, body: { reference: pin, author: null, files: [{ path: "SKILL.md", size_bytes: 20, content: "Private instructions" }] } },
    failure(403, "forbidden", "Access was revoked"),
  ];
  const user = userEvent.setup();
  await show();
  await user.click(screen.getByRole("button", { name: "View instructions" }));
  expect(await screen.findByText("Private instructions")).toBeVisible();
  await user.click(screen.getByRole("button", { name: navigation === "Hide" ? "Hide instructions" : "Back to Skills" }));
  act(() => onlineManager.setOnline(false));
  await user.click(screen.getByRole("button", { name: navigation === "Hide" ? "View instructions" : /^research/ }));
  expect(await screen.findByRole("status")).toHaveTextContent("Waiting for a connection to verify these instructions.");
  expect(screen.queryByText("Private instructions")).not.toBeInTheDocument();
  expect(calls("GET", `${api}/skills/skill-id/files`)).toHaveLength(1);
  act(() => onlineManager.setOnline(true));
  expect(await screen.findByRole("alert")).toHaveTextContent("Access was revoked");
  expect(screen.queryByText("Private instructions")).not.toBeInTheDocument();
  expect(calls("GET", `${api}/skills/skill-id/files`)).toHaveLength(2);
  expect(proposals).toEqual([]);
});

it.each(["Hide", "Back"])("does not reuse an earlier in-flight read after %s and reopening", async (navigation) => {
  let finishRead!: (response: Response) => void;
  let firstSignal: AbortSignal | null | undefined;
  const original = fetchMock.getMockImplementation()!;
  let first = true;
  fetchMock.mockImplementation((url: string, init?: RequestInit) => {
    if (url === `${api}/skills/skill-id/files` && first) {
      first = false;
      firstSignal = init?.signal;
      return new Promise<Response>((resolve) => { finishRead = resolve; });
    }
    return original(url, init);
  });
  replies[`GET ${api}/skills/skill-id/files`] = [failure(403, "forbidden", "Access was revoked")];
  const user = userEvent.setup();
  await show();
  await user.click(screen.getByRole("button", { name: "View instructions" }));
  await waitFor(() => expect(calls("GET", `${api}/skills/skill-id/files`)).toHaveLength(1));
  await user.click(screen.getByRole("button", { name: navigation === "Hide" ? "Hide instructions" : "Back to Skills" }));
  await user.click(screen.getByRole("button", { name: navigation === "Hide" ? "View instructions" : /^research/ }));
  // A transport can still deliver a response after cancellation; it cannot
  // satisfy a later opening whose authorization has already been refused.
  await act(async () => finishRead(json({ status: 200, body: {
    reference: pin, author: null,
    files: [{ path: "SKILL.md", size_bytes: 18, content: "Old private result" }],
  } })));
  expect(await screen.findByRole("alert")).toHaveTextContent("Access was revoked");
  expect(screen.queryByText("Old private result")).not.toBeInTheDocument();
  expect(firstSignal?.aborted).toBe(true);
  expect(calls("GET", `${api}/skills/skill-id/files`)).toHaveLength(2);
  expect(proposals).toEqual([]);
});

it.each(["close", "account switch", "session change", "active"])("limits instruction 401 sign-out to the active session (%s)", async (action) => {
  let finishError!: (body: unknown) => void;
  const response = new Response(null, { status: 401 });
  const parse = vi.fn(() => new Promise<unknown>((resolve) => { finishError = resolve; }));
  response.json = parse;
  const original = fetchMock.getMockImplementation()!;
  let first = true;
  fetchMock.mockImplementation((url: string, init?: RequestInit) => {
    if (url === `${api}/skills/skill-id/files` && first) {
      first = false;
      return Promise.resolve(response);
    }
    return original(url, init);
  });
  const originalSetUser = useAuthStore.getState().setUser;
  const clearUser = vi.fn();
  useAuthStore.setState({ setUser: clearUser });
  try {
    const user = userEvent.setup();
    await show();
    await user.click(screen.getByRole("button", { name: "View instructions" }));
    await waitFor(() => expect(parse).toHaveBeenCalledOnce());
    if (action === "close") {
      await user.click(screen.getByRole("button", { name: "Hide instructions" }));
    } else if (action === "account switch") {
      act(() => useAuthStore.setState({ user: { id: "other-owner", capabilities: { enabled_features: [] } } as unknown as User }));
    } else if (action === "session change") {
      advanceAuthRevision();
    }
    await act(async () => finishError({ error: "session_dead", error_code: 1001, message: "Sign in again" }));
    if (action === "active") expect(clearUser).toHaveBeenCalledWith(null);
    else expect(clearUser).not.toHaveBeenCalled();
    expect(useAuthStore.getState().user?.id).toBe(action === "account switch" ? "other-owner" : "owner");
    expect(proposals).toEqual([]);
  } finally {
    useAuthStore.setState({ setUser: originalSetUser });
  }
});

it("saves preload files with the observed revision and displays the persisted size", async () => {
  const user = userEvent.setup();
  const metadata = {
    description: "Research guide",
    size_bytes: 1000,
    preload_paths: ["SKILL.md", "references/menu.md"],
    preload_bytes: 12901,
  };
  replies[`PUT ${api}/skills/skill-id/preload`] = [
    { status: 200, body: { revision: 5 } },
  ];
  replies[`GET ${api}/skills`] = [
    { status: 200, body: { revision: 4, skills: [pin], metadata: {} } },
    {
      status: 200,
      body: { revision: 5, skills: [pin], metadata: { "skill-id": metadata } },
    },
  ];
  await show();
  await user.click(await screen.findByText("Preload settings"));
  expect(
    screen.queryByRole("button", { name: "Save preload settings" }),
  ).not.toBeInTheDocument();
  await user.click(screen.getByRole("switch", { name: "Preload research" }));
  const files = screen.getByRole("textbox", {
    name: "Preload files for research",
  });
  await user.clear(files);
  await user.type(files, "SKILL.md\nreferences/menu.md");
  const save = screen.getByRole("button", { name: "Save preload settings" });
  expect(save).toBeEnabled();
  await user.click(save);
  await confirmChanges();
  await waitFor(() =>
    expect(calls("PUT", `${api}/skills/skill-id/preload`)).toHaveLength(1),
  );
  expect(
    JSON.parse(
      calls("PUT", `${api}/skills/skill-id/preload`)[0]![1]!.body as string,
    ),
  ).toEqual({
    expected_revision: 4,
    paths: ["SKILL.md", "references/menu.md"],
  });
  expect(await screen.findByText("Preloaded · 12,901 bytes")).toBeVisible();
  expect(
    screen.queryByRole("button", { name: "Save preload settings" }),
  ).not.toBeInTheDocument();
});

it("keeps unsaved preload files after a conflict and rejects unsafe paths locally", async () => {
  const user = userEvent.setup();
  replies[`PUT ${api}/skills/skill-id/preload`] = [
    failure(409, "conflict", "Skills changed; reload the current revision"),
  ];
  await show();
  await user.click(await screen.findByText("Preload settings"));
  await user.click(screen.getByRole("switch", { name: "Preload research" }));
  const files = screen.getByRole("textbox", {
    name: "Preload files for research",
  });
  await user.clear(files);
  await user.type(files, "SKILL.md\n../private.md");
  await user.click(
    screen.getByRole("button", { name: "Save preload settings" }),
  );
  await confirmChanges();
  expect(
    await screen.findByText(
      "Use unique relative .md or .txt paths, one per line.",
    ),
  ).toBeVisible();
  expect(calls("PUT", `${api}/skills/skill-id/preload`)).toHaveLength(0);
  await user.clear(files);
  await user.type(files, "SKILL.md\nreferences/menu.md");
  await user.click(
    screen.getByRole("button", { name: "Save preload settings" }),
  );
  await confirmChanges();
  expect(
    await screen.findByText("Skills changed; reload the current revision"),
  ).toBeVisible();
  expect(files).toHaveValue("SKILL.md\nreferences/menu.md");
});

it("turns preloading off without removing or re-pinning the skill", async () => {
  const user = userEvent.setup();
  replies[`GET ${api}/skills`] = [
    {
      status: 200,
      body: {
        revision: 4,
        skills: [pin],
        metadata: {
          "skill-id": {
            description: "Research guide",
            size_bytes: 1000,
            preload_paths: ["SKILL.md"],
            preload_bytes: 100,
          },
        },
      },
    },
  ];
  replies[`PUT ${api}/skills/skill-id/preload`] = [
    { status: 200, body: { revision: 5 } },
  ];
  await show();
  await user.click(await screen.findByText("Preloaded · 100 bytes"));
  await user.click(screen.getByRole("switch", { name: "Preload research" }));
  await user.click(
    screen.getByRole("button", { name: "Save preload settings" }),
  );
  await confirmChanges();
  await waitFor(() =>
    expect(calls("PUT", `${api}/skills/skill-id/preload`)).toHaveLength(1),
  );
  expect(
    JSON.parse(
      calls("PUT", `${api}/skills/skill-id/preload`)[0]![1]!.body as string,
    ),
  ).toEqual({ expected_revision: 4, paths: [] });
  expect(calls("PUT", `${api}/skills`)).toHaveLength(0);
});

it("labels each history event and shows per-pin disabled state", async () => {
  replies[`GET ${api}/skills/history`] = [{
    status: 200,
    body: { items: [
      { id: "h2", event_type: "assistant_skills_updated", created_at: "2026-10-02T00:00:00Z", revision: 5, proposal_id: null, skills: [{ skill_id: "skill-id", name: "research", version: "1.0.0", disabled: true }] },
      { id: "h1", event_type: "assistant_learning_proposal_edited", created_at: "2026-10-01T00:00:00Z", revision: null, proposal_id: "draft-1", skills: [] },
    ] },
  }];
  await show();
  await userEvent
    .setup()
    .click(screen.getByRole("button", { name: "Back to Skills" }));
  await userEvent
    .setup()
    .click(screen.getByRole("button", { name: "History" }));
  const history = await screen.findByRole("list", { name: "Skill history" });
  const rows = within(history).getAllByRole("listitem");
  expect(rows).toHaveLength(2);
  expect(rows[0]).toHaveTextContent("Attached skills changed");
  expect(rows[0]).toHaveTextContent("Revision 5");
  expect(rows[0]).toHaveTextContent("research 1.0.0 (disabled)");
  expect(rows[1]).toHaveTextContent("Skill draft edited");
  expect(rows[1]).not.toHaveTextContent("Revision");
});

it("edits an attached skill through an authored improve draft", async () => {
  const user = userEvent.setup();
  await show();
  await user.click(await screen.findByRole("button", { name: "Create improvement draft for research" }));
  await waitFor(() => expect(calls("POST", `${api}/skills/skill-id/improve`)).toHaveLength(1));
  expect(calls("POST", `${api}/skills/skill-id/improve`)[0]![1]).toMatchObject({ body: "{}" });
  const form = await screen.findByRole("form", { name: "Edit skill draft" });
  expect(screen.getByText("Saving updates the draft. Authored drafts are published only from their confirmation card in the conversation.")).toBeVisible();
  expect(screen.getByRole("link", { name: "Open the confirmation card" })).toHaveAttribute("href", "/assistant?c=home-thread");
  const markdown = within(form).getByRole("textbox", { name: "Skill draft" });
  await user.type(markdown, "\nStep two");
  await user.click(within(form).getByRole("button", { name: "Save draft" }));
  await waitFor(() => expect(calls("PUT", `${api}/learning/proposals/draft-1`)).toHaveLength(1));
  expect(JSON.parse(String((calls("PUT", `${api}/learning/proposals/draft-1`)[0]![1] as RequestInit).body))).toEqual({
    revision: 0,
    draft: { ...authored.draft, skill_md: "# Research\nStep two" },
  });
});

it("shows why an attached skill cannot be edited", async () => {
  const user = userEvent.setup();
  replies[`POST ${api}/skills/skill-id/improve`] = [failure(409, "conflict", "skill_files_unsupported: this skill has files that cannot be edited here")];
  await show();
  await user.click(await screen.findByRole("button", { name: "Create improvement draft for research" }));
  expect(await screen.findByText("skill_files_unsupported: this skill has files that cannot be edited here")).toBeVisible();
  expect(screen.queryByRole("form", { name: "Edit skill draft" })).not.toBeInTheDocument();
});

it("hides Edit while agent learning is off", async () => {
  signIn([]);
  await show();
  await screen.findByText("Research guide", { selector: "[data-grouped-footer] > p" });
  expect(screen.queryByRole("button", { name: "Create improvement draft for research" })).not.toBeInTheDocument();
  expect(screen.getByRole("button", { name: "Check access to research" })).toBeVisible();
});

it("surfaces a refused pin change", async () => {
  const user = userEvent.setup();
  signIn([FEATURE_FLAG.SKILL_PIN_DISABLE]);
  replies[`PUT ${api}/skills`] = [failure(403, "forbidden", "Disabling attached skills is not enabled")];
  await show();
  await user.click(await screen.findByRole("switch", { name: "Use research" }));
  expect(await screen.findByText("Disabling attached skills is not enabled")).toBeVisible();
  expect(JSON.parse(String((calls("PUT", `${api}/skills`)[0]![1] as RequestInit).body))).toEqual({
    expected_revision: 4,
    skills: [{ ...pin, disabled: true }],
  });
});

it("discards an existing preload draft through the shared bar and keeps it pristine after Back", async () => {
  const user = userEvent.setup();
  replies[`GET ${api}/skills`] = [{ status: 200, body: {
    revision: 4, skills: [pin], metadata: { "skill-id": {
      description: "Research guide", size_bytes: 1000,
      preload_paths: ["SKILL.md", "references/menu.md"], preload_bytes: 12901,
    } },
  } }];
  render(<QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false, gcTime: 0 }, mutations: { retry: false } } })}>
    <GroupedFormScope><AgentSkills agentId="agent" /><GroupedFormBar /></GroupedFormScope>
  </QueryClientProvider>);
  await user.click((await screen.findByText("research")).closest("button")!);
  const preload = screen.getByRole("switch", { name: "Preload research" });
  expect(preload).toBeChecked();
  expect(screen.queryByRole("region", { name: "Unsaved changes" })).toBeNull();
  await user.click(preload);
  expect(preload).not.toBeChecked();
  expect(screen.getByRole("region", { name: "Unsaved changes" })).toHaveTextContent("Unsaved: research preload");
  await user.click(screen.getByRole("button", { name: "Discard" }));
  await waitFor(() => expect(preload).toBeChecked());
  expect(screen.getByRole("textbox", { name: "Preload files for research" })).toHaveValue("SKILL.md\nreferences/menu.md");
  expect(screen.queryByRole("region", { name: "Unsaved changes" })).toBeNull();
  await user.click(screen.getByRole("button", { name: "Back to Skills" }));
  await user.click(screen.getByRole("button", { name: "History" }));
  expect(screen.queryByRole("region", { name: "Unsaved changes" })).toBeNull();
  expect(calls("PUT", `${api}/skills/skill-id/preload`)).toEqual([]);
});

it("names the files dropped by a successful web re-pin", async () => {
  const notify = vi.spyOn(toast, "info").mockReturnValue("notice");
  const user = userEvent.setup();
  const next = { ...pin, version: "2.0", sha256: "b".repeat(64) };
  const catalog = "/api/v1/assistant/nyxagent/skills/catalog?skill=skill-id";
  replies[`GET ${catalog}&page=1`] = Array(3).fill({
    status: 200, body: { items: [{ version: next.version, sha256: next.sha256, deprecated: false }] },
  });
  replies[`GET ${catalog}&version=2.0`] = [{ status: 200, body: { reference: next, description: "Updated", size_bytes: 900 } }];
  replies[`PUT ${api}/skills`] = [{ status: 200, body: {
    revision: 5, skills: [next], metadata: {},
    preload_drops: [{ skill_id: pin.skill_id, paths: ["references/shop.txt"], reason: "missing_file" }],
  } }];
  try {
    await show();
    await user.click(await screen.findByRole("button", { name: "Newer version available: 2.0" }));
    await user.click(screen.getByRole("combobox", { name: "Skill version" }));
    await user.click(screen.getByRole("option", { name: "2.0" }));
    const save = screen.getByRole("button", { name: "Re-pin skill" });
    await waitFor(() => expect(save).toBeEnabled());
    await user.click(save);
    await waitFor(() => expect(notify).toHaveBeenCalledWith(
      expect.stringContaining("missing from the new version"),
      expect.objectContaining({ description: "references/shop.txt" }),
    ));
    expect(calls("PUT", `${api}/skills`)).toHaveLength(1);
  } finally {
    notify.mockRestore();
  }
});
