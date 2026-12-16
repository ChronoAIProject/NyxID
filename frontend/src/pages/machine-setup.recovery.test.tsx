import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import {
  createMemoryHistory,
  createRootRoute,
  createRoute,
  createRouter,
  RouterProvider,
} from "@tanstack/react-router";
import { act, cleanup, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, expect, it, vi } from "vitest";
import { selectSetupRecovery } from "@/components/machines/machine-setup-recovery";
import { ApiError, api } from "@/lib/api-client";
import { withAccountPanelSearch } from "@/lib/assistant/account-panel-search";
import { parseMachineSetupSearch } from "@/lib/machine-search";
import type { MachineChoices, MachineSetup } from "@/schemas/machines";
import { MachineSetupPage } from "./machine-setup";

vi.mock("@/hooks/use-public-config", () => ({ usePublicConfig: () => ({}) }));
vi.mock("@/hooks/use-nyxbot-agents", () => ({
  useNyxBotAgents: () => ({ data: { agents: [] } }),
}));
const ownerDraft = vi.hoisted(() => ({ dirty: false, discard: vi.fn() }));
vi.mock("@/components/shared/org-scope-select", async () => {
  const { useGroupedDraft } = await import("@/lib/grouped-drafts");
  return {
    OrgScopeSelect: ({ value }: { value: string | null }) => {
      useGroupedDraft({ dirty: ownerDraft.dirty, discard: ownerDraft.discard });
      return <span>{value ? "Test organization" : "Personal account"}</span>;
    },
  };
});

const path = "/assistant/machines/new";
const oldId = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
const newId = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb";
const issueButton = "Create my setup command";
const restartButton = "Start a new setup";
const copyCommand = "Copy Run on your machine";
const unavailable = "Setup command unavailable";
const oldQuery = { queryKey: ["machine-setup", oldId], exact: true };

const choices: MachineChoices = {
  owner_id: "cccccccc-cccc-4ccc-8ccc-cccccccccccc",
  separation: "automatic",
  legacy_warning_acknowledged: false,
  name: "existing-setup",
  where: "vm",
  capabilities: ["files"],
  grant_to: null,
  automatic_updates: true,
};

function setupRow(id: string, input: MachineChoices, status = "review"): MachineSetup {
  return {
    id,
    choices: input,
    status,
    hostname: null,
    os: null,
    ip: null,
    conversation_id: null,
    expires_at: "2099-01-01T00:00:00Z",
    machine: null,
  };
}

function releaseResponse() {
  // Use generated, inert input for the existing command format validator.
  const material = [crypto.randomUUID(), crypto.randomUUID()].join("").replaceAll("-", "");
  return { token: `nyx_nreg_${material}` };
}

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (error: Error) => void;
  const promise = new Promise<T>((done, fail) => { resolve = done; reject = fail; });
  return { promise, resolve, reject };
}

function setupApi(initial?: MachineSetup) {
  const rows = new Map(initial ? [[initial.id, initial]] : []);
  const created: string[] = [];
  const issued: string[] = [];
  const reads: { id: string; status: string }[] = [];
  const issue = vi.fn(async (row: MachineSetup) => {
    rows.set(row.id, { ...row, status: "waiting" });
    return releaseResponse();
  });
  const create = vi.fn(async (input: MachineChoices) => {
    const id = !initial && !created.length ? oldId : newId;
    const row = setupRow(id, input);
    rows.set(id, row);
    created.push(id);
    return row;
  });
  const read = vi.fn(async (id: string) => {
    const row = rows.get(id);
    if (!row) throw new Error("Unknown fixture setup");
    reads.push({ id, status: row.status });
    return row;
  });

  vi.spyOn(api, "get").mockImplementation(async (endpoint) => {
    const id = endpoint.match(/^\/machines\/setups\/([^/]+)$/)?.[1];
    if (!id) throw new Error("Unexpected GET in setup fixture");
    return await read(id) as never;
  });
  vi.spyOn(api, "post").mockImplementation(async (endpoint, body) => {
    if (endpoint === "/machines/setups") return await create(body as MachineChoices) as never;
    const id = endpoint.match(/^\/machines\/setups\/([^/]+)\/token$/)?.[1];
    const row = id && rows.get(id);
    if (!row || row.status !== "review") throw new Error("Setup already issued");
    issued.push(row.id);
    return await issue({ ...row, choices: body as MachineChoices }) as never;
  });
  return { rows, created, issued, reads, create, issue, read };
}

async function show(href: string) {
  const history = createMemoryHistory({ initialEntries: [href] });
  const root = createRootRoute();
  const route = createRoute({
    getParentRoute: () => root,
    path,
    validateSearch: withAccountPanelSearch(parseMachineSetupSearch),
    component: MachineSetupPage,
  });
  const router = createRouter({ routeTree: root.addChildren([route]), history });
  await router.load();
  const query = new QueryClient({
    defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
  });
  render(
    <QueryClientProvider client={query}>
      <RouterProvider router={router} />
    </QueryClientProvider>,
  );
  return { user: userEvent.setup(), history, router, query };
}

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  ownerDraft.dirty = false;
  ownerDraft.discard.mockClear();
});

it.each([
  { scenario: "connection reset from a linked review", linked: true, error: new Error("Could not reach NyxID. Try again.") },
  { scenario: "substituted 503 from the bare route", linked: false, error: new ApiError(503, { error: "unavailable", error_code: 0, message: "Try again later." }) },
])("recovers after a committed issuance loses its response ($scenario)", async ({ linked, error }) => {
  const fixture = setupApi(linked ? setupRow(oldId, choices) : undefined);
  fixture.issue.mockImplementationOnce(async (row) => {
    fixture.rows.set(row.id, { ...row, status: "waiting" });
    throw error;
  });
  const { user, history, query } = await show(linked
    ? `${path}?setup=${oldId}&where=vm&panel=settings&unrecognized=1`
    : `${path}?where=vm`);
  if (linked) {
    await waitFor(() => expect(screen.getByLabelText("Machine name")).toHaveValue(choices.name));
  } else {
    await user.clear(screen.getByLabelText("Machine name"));
    await user.type(screen.getByLabelText("Machine name"), choices.name);
    await user.click(screen.getByRole("checkbox", { name: /^Files/ }));
  }
  await user.click(screen.getByRole("button", { name: issueButton }));
  await screen.findByText("Waiting for the machine to connect…", {}, { timeout: 2500 });
  expect(fixture.reads.some((row) => row.id === oldId && row.status === "waiting")).toBe(true);
  expect(screen.queryByRole("button", { name: issueButton })).not.toBeInTheDocument();
  expect(screen.queryByRole("button", { name: copyCommand })).not.toBeInTheDocument();

  const lateRead = deferred<MachineSetup>();
  const oldObserver = query.getQueryCache().find(oldQuery);
  expect(oldObserver?.getObserversCount()).toBe(1);
  let pendingRead: Promise<void> | undefined;
  if (!linked) {
    fixture.read.mockImplementationOnce(() => lateRead.promise);
    await act(async () => { pendingRead = query.refetchQueries(oldQuery); });
    expect(query.isFetching(oldQuery)).toBe(1);
  }

  const restart = screen.getByRole("button", { name: restartButton });
  expect(screen.getByText(unavailable).closest('[role="status"]')).toBeTruthy();
  expect(screen.queryByText(error.message)).not.toBeInTheDocument();
  restart.focus();
  await user.keyboard("{Enter}");
  await waitFor(() => expect(screen.getByLabelText("Machine name")).toHaveFocus());
  expect(history.location.href).toBe(`${path}?where=vm`);
  expect(oldObserver?.getObserversCount()).toBe(0);
  if (pendingRead) {
    await act(async () => {
      lateRead.resolve(setupRow(oldId, { ...choices, name: "late-old-setup" }, "waiting"));
      await pendingRead;
    });
    expect(query.getQueryData<MachineSetup>(oldQuery.queryKey)?.choices.name).toBe("late-old-setup");
  }
  expect(screen.getByLabelText("Machine name")).toHaveValue("my-machine");
  expect(screen.getByText("Personal account")).toBeVisible();
  expect(screen.getByRole("checkbox", { name: /^Files/ })).not.toBeChecked();
  await user.click(screen.getByRole("checkbox", { name: /^Files/ }));
  await user.click(screen.getByRole("button", { name: issueButton }));
  expect(await screen.findByRole("button", { name: copyCommand })).toBeVisible();
  expect(fixture.created).toEqual(linked ? [newId] : [oldId, newId]);
  expect(fixture.issued).toEqual([oldId, newId]);
});

it("retries a pre-commit issuance failure on the same setup", async () => {
  const fixture = setupApi();
  fixture.issue.mockRejectedValueOnce(new Error("Could not reach NyxID. Try again."));
  const { user } = await show(`${path}?where=vm`);
  await user.click(screen.getByRole("checkbox", { name: /^Files/ }));
  await user.click(screen.getByRole("button", { name: issueButton }));
  expect(await screen.findByRole("alert")).toHaveTextContent("Could not reach NyxID. Try again.");
  expect(screen.queryByText(unavailable)).not.toBeInTheDocument();
  expect(fixture.rows.get(oldId)?.status).toBe("review");
  await user.click(await screen.findByRole("button", { name: issueButton }));
  expect(await screen.findByRole("button", { name: copyCommand })).toBeVisible();
  expect(fixture.created).toEqual([oldId]);
  expect(fixture.issued).toEqual([oldId, oldId]);
});

it("keeps a failed create retryable without starting an issuance or a setup read", async () => {
  const fixture = setupApi();
  fixture.create.mockRejectedValueOnce(new Error("Could not create the setup."));
  const { user } = await show(`${path}?where=vm`);
  await user.click(screen.getByRole("checkbox", { name: /^Files/ }));
  await user.click(screen.getByRole("button", { name: issueButton }));
  expect(await screen.findByRole("alert")).toHaveTextContent("Could not create the setup.");
  expect(screen.getByRole("button", { name: issueButton })).toBeEnabled();
  expect(screen.queryByRole("button", { name: copyCommand })).not.toBeInTheDocument();
  expect(screen.queryByRole("button", { name: restartButton })).not.toBeInTheDocument();
  expect(fixture.issued).toEqual([]);
  expect(fixture.read).not.toHaveBeenCalled();
});

it("keeps a successful command through waiting polls and clears it after connection", async () => {
  const fixture = setupApi(setupRow(oldId, choices));
  const response = deferred<ReturnType<typeof releaseResponse>>();
  fixture.issue.mockImplementationOnce((row) => {
    fixture.rows.set(row.id, { ...row, status: "waiting" });
    return response.promise;
  });
  const { user, query } = await show(`${path}?setup=${oldId}&where=vm`);
  const issue = await screen.findByRole("button", { name: issueButton });
  await waitFor(() => expect(issue).toBeEnabled());
  await user.click(issue);
  await screen.findByText("Waiting for the machine to connect…", {}, { timeout: 2500 });
  expect(screen.queryByText(unavailable)).not.toBeInTheDocument();
  expect(screen.queryByRole("button", { name: restartButton })).not.toBeInTheDocument();
  expect(screen.queryByRole("button", { name: copyCommand })).not.toBeInTheDocument();
  await act(async () => { response.resolve(releaseResponse()); });
  expect(await screen.findByRole("button", { name: copyCommand })).toBeVisible();
  await act(async () => { await query.refetchQueries(oldQuery); });
  expect(screen.getByRole("button", { name: copyCommand })).toBeVisible();
  expect(screen.queryByText(unavailable)).not.toBeInTheDocument();

  fixture.rows.set(oldId, setupRow(oldId, choices, "connected"));
  await act(async () => { await query.refetchQueries(oldQuery); });
  expect(await screen.findByText("This machine has been removed or is no longer available.")).toBeVisible();
  expect(screen.queryByRole("button", { name: copyCommand })).not.toBeInTheDocument();
  expect(screen.queryByRole("button", { name: restartButton })).not.toBeInTheDocument();
  expect(fixture.issued).toEqual([oldId]);
});

it("reopens an issued setup with locked choices and surfaces current polling errors", async () => {
  const fixture = setupApi({
    ...setupRow(oldId, choices, "waiting"),
    conversation_id: "original-conversation",
  });
  const { query } = await show(`${path}?setup=${oldId}&where=vm`);
  expect(await screen.findByText(unavailable)).toBeVisible();
  expect(screen.getByText(/issued a setup command, but it is not available on this page/)).toBeVisible();
  expect(screen.getByLabelText("Machine name")).toBeDisabled();
  expect(screen.getByLabelText("Machine name")).toHaveValue(choices.name);
  expect(screen.getByRole("link", { name: "Back to NyxBot" })).toBeVisible();
  expect(screen.queryByRole("button", { name: copyCommand })).not.toBeInTheDocument();
  expect(fixture.issued).toEqual([]);

  fixture.read.mockRejectedValueOnce(new Error("Could not read this setup."));
  await act(async () => { await query.refetchQueries(oldQuery); });
  expect(await screen.findByRole("alert")).toHaveTextContent("Could not read this setup.");
  expect(screen.getByRole("button", { name: restartButton })).toBeEnabled();
});

it.each([
  ["expired", "Setup expired. Start a new setup to get a fresh command."],
  ["failed", "Setup failed. Start a new setup and check the machine's local status."],
])("keeps %s progress and opens a fresh review by keyboard", async (status, message) => {
  const fixture = setupApi(setupRow(oldId, choices, status));
  const { user, history } = await show(`${path}?setup=${oldId}&where=vm`);
  expect(await screen.findByText(message)).toBeVisible();
  expect(screen.queryByText(unavailable)).not.toBeInTheDocument();
  const restart = screen.getByRole("button", { name: restartButton });
  restart.focus();
  await user.keyboard(" ");
  await waitFor(() => expect(screen.getByLabelText("Machine name")).toHaveFocus());
  expect(history.location.href).toBe(`${path}?where=vm`);
  expect(fixture.created).toEqual([]);
  expect(fixture.issued).toEqual([]);
});

it("keeps the old review after rejected navigation and allows another attempt", async () => {
  setupApi(setupRow(oldId, choices, "waiting"));
  const { user, history, router } = await show(`${path}?setup=${oldId}&where=vm`);
  const pending = deferred<void>();
  const navigate = vi.spyOn(router, "navigate").mockReturnValueOnce(pending.promise);
  const restart = await screen.findByRole("button", { name: restartButton });
  await user.dblClick(restart);
  expect(navigate).toHaveBeenCalledTimes(1);
  expect(restart).toBeDisabled();
  await act(async () => { pending.reject(new Error("Fixture navigation error")); });
  expect(await screen.findByRole("alert")).toHaveTextContent("Could not open a new setup. Try again.");
  expect(history.location.href).toBe(`${path}?setup=${oldId}&where=vm`);
  expect(screen.getByLabelText("Machine name")).toHaveValue(choices.name);
  expect(restart).toBeEnabled();
  await user.click(restart);
  await waitFor(() => expect(screen.getByLabelText("Machine name")).toHaveFocus());
  expect(history.location.href).toBe(`${path}?where=vm`);
});

it("keeps the old setup when the owner cancels discarding a draft", async () => {
  ownerDraft.dirty = true;
  setupApi(setupRow(oldId, choices, "waiting"));
  const href = `${path}?setup=${oldId}&where=vm`;
  const { user, history, router } = await show(href);
  const navigate = vi.spyOn(router, "navigate");
  const restart = await screen.findByRole("button", { name: restartButton });
  await user.click(restart);
  await user.click(await screen.findByRole("button", { name: "Keep editing" }));
  expect(navigate).not.toHaveBeenCalled();
  expect(ownerDraft.discard).not.toHaveBeenCalled();
  expect(history.location.href).toBe(href);
  expect(screen.getByLabelText("Machine name")).toHaveValue(choices.name);
  expect(restart).toBeEnabled();

  await user.click(restart);
  await user.click(await screen.findByRole("button", { name: "Discard" }));
  await waitFor(() => expect(screen.getByLabelText("Machine name")).toHaveFocus());
  expect(ownerDraft.discard).toHaveBeenCalledTimes(1);
  expect(history.location.href).toBe(`${path}?where=vm`);
});

it("shows recovery only for matching, confirmed setup metadata", () => {
  const input = { activeId: oldId, hasCommand: false, issuing: false };
  for (const status of ["review", "issuing", "pending", "approved", "declined", "connected", "offline",
    "permissions_missing", "selection_required", "future_status"]) {
    expect(selectSetupRecovery({ ...input, setup: setupRow(oldId, choices, status) })).toEqual({ kind: "none" });
  }
  expect(selectSetupRecovery({ ...input, setup: undefined })).toEqual({ kind: "none" });
  expect(selectSetupRecovery({ ...input, setup: setupRow(newId, choices, "waiting") })).toEqual({ kind: "none" });
  const machine: NonNullable<MachineSetup["machine"]> = {
    version: 1, shell: false, files: true, computer: false, os: "linux", arch: "arm64", roots: [],
    computer_mode: "standard", cua_version: null, computer_tools: [], computer_ready: false,
    browser_isolated: false, saved_login_ready: false,
  };
  expect(selectSetupRecovery({
    ...input, setup: { ...setupRow(oldId, choices, "waiting"), machine },
  })).toEqual({ kind: "none" });
});
