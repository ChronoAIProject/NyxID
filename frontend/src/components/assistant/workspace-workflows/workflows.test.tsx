import { appI18n } from "@/i18n";
import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, expect, it, vi } from "vitest";
import type { WorkflowService } from "@/hooks/use-workflows";
import { approved, builtIn, entry, graph, hasProof, releaseFor, version } from "@/schemas/workspace-contracts";
import { nameOf, words } from "./words";
import { WorkflowPages } from "./index";
import { workflowExamples } from "@/test/fixtures/workflows";
import { ApproveForm, StartForm } from "./forms";
import { WorkflowGraph } from "./graph";

vi.mock("@tanstack/react-router", () => ({ Link: "a" }));

const workspace = "wsp_00000000000000000000000000";
const sample = () => workflowExamples(workspace);
const read = { manage: false, write: false };
const props = { page: {}, open: vi.fn(), workspace, access: read };
const button = (name: RegExp | string) => screen.getByRole("button", { name });
const service = (): WorkflowService => ({ retry: vi.fn(), change: vi.fn(), verify: vi.fn() });
afterEach(cleanup);

it("distinguishes loading, unavailable, failed and empty replies", () => {
  const source = service();
  const ui = (overrides: Partial<WorkflowService>) => <WorkflowPages {...props} service={{ ...source, ...overrides }} />;
  const { rerender } = render(ui({}));
  expect(screen.getByRole("status")).toHaveTextContent("Loading");
  rerender(ui({ error: "unavailable" }));
  expect(screen.getByRole("alert")).toHaveTextContent("not available here");
  fireEvent.click(button("Retry"));
  expect(source.retry).toHaveBeenCalledOnce();
  rerender(ui({ error: "error" }));
  expect(screen.getByRole("alert")).toHaveTextContent("load workflows");
  rerender(ui({ data: { contracts: [], versions: [], library: [], people: [], recent: [] } }));
  expect(screen.getByText("No workflows in this workspace yet.")).toBeVisible();
});

it("requires a built version with matching source and a complete nonempty set of proofs", () => {
  const { contracts, versions } = sample();
  const v = versions[0]!;
  expect(hasProof(v)).toBe(true);
  expect(hasProof({ ...v, promises: [v.promises[0]!, { ...v.promises[1]!, proven: false }] })).toBe(false);
  expect(approved(contracts[0]!, { ...v, contract_id: contracts[1]!.id })).toBe(false);
  expect(approved(contracts[0]!, { ...v, number: 2 })).toBe(false);
  expect(approved(contracts[0]!, { ...v, state: "submitted" })).toBe(false);
  expect(hasProof({ ...v, promises: [] })).toBe(false);
  expect(hasProof({ ...v, promises: [{ ...v.promises[0]!, proven: false }] })).toBe(false);
  expect(hasProof({ ...v, hash: "f".repeat(64) })).toBe(false);
  expect(hasProof({ ...v, state: "refused" })).toBe(false);
  expect(approved(contracts[0]!, v)).toBe(true);
  expect(approved(contracts[0]!, { ...v, hash: "e".repeat(64) })).toBe(false);
  expect(approved({ ...contracts[0]!, state: "archived" }, v)).toBe(false);
});

it("keeps viewers read-only, separates start from approval and shows unproven promises as text", () => {
  const data = { ...sample(), recent: [] };
  data.versions[0]!.proven = false;
  data.versions[0]!.promises[0]!.text = "<img src=x>";
  const page = { id: data.contracts[0]!.id };
  const ui = (access: typeof read) => <WorkflowPages {...props} page={page} access={access} service={{ ...service(), data }} />;
  const { rerender } = render(ui(read));
  expect(screen.getByText("Rules not proven")).toBeVisible();
  expect(screen.getByText("Written by the author, not checked automatically.")).toBeVisible();
  expect(screen.getByText("<img src=x>")).toBeVisible();
  expect(screen.queryByRole("img")).toBeNull();
  expect(screen.queryByText("Start workflow")).toBeNull();
  rerender(ui({ manage: false, write: true }));
  expect(button("Start workflow")).toBeVisible();
  expect(screen.queryByText("Change assignments")).toBeNull();
  expect(screen.queryByText("Revoke approval")).toBeNull();
  rerender(ui({ manage: true, write: true }));
  expect(button("Change assignments")).toBeVisible();
});

it("limits a decision to people, keeps command agents out of roles and checks independent owners", async () => {
  const { versions, people } = sample();
  const v = versions[1]!;
  const submit = vi.fn();
  const user = userEvent.setup();
  const runner = people.find(p => p.supports?.includes("commands"))!;
  const candidates = [...people, { ...runner, id: runner.id.slice(0,-1) + "5", name: "Other tool", capabilities: ["command:other"] },
    { ...runner, id: runner.id.slice(0,-1) + "6", name: "No command support", supports: [] }, { ...people[0]!, id: "mem_00000000000000000000000004", name: "Inactive", eligible: false }];
  render(<ApproveForm people={candidates} version={v} submit={submit} cancel={vi.fn()} />);
  const fields = screen.getAllByRole("combobox");
  expect(within(fields[0]!).queryByText(/Test runner/)).toBeNull();
  expect(within(fields[3]!).queryByText(/Editor|Inactive|Review team/)).toBeNull();
  expect(within(fields[7]!).getAllByRole("option")).toHaveLength(2);
  async function pick(i: number, name: string) {
    const field = fields[i]!;
    await user.selectOptions(field, within(field).getByText(new RegExp("^\u2068?" + name)));
  }
  for (const [i, name] of ["Builder", "Writer", "Second reader", "Project lead", "Writer", "Builder", "Editor", "Test runner", "Test runner", "Test runner"].entries()) await pick(i, name);
  await user.click(button("Approve version"));
  expect(submit).not.toHaveBeenCalled();
  expect(screen.getByText(/Choose a different person/)).toBeVisible();
  await pick(1, "Workspace owner");
  await user.click(button("Approve version"));
  expect(submit).not.toHaveBeenCalled();
  expect(fields[1]).toHaveAttribute("aria-invalid", "true");
  await pick(1, "Editor");
  await user.click(button("Approve version"));
  expect(submit).toHaveBeenCalledWith(expect.objectContaining({ kind: "approve",
    binding: expect.objectContaining({ hash: v.hash, checks: { test: runner.id, safe: runner.id, deployed: runner.id },
      roles: Object.fromEntries(Object.entries({ builder: "Builder", reviewer: "Editor", second_reviewer: "Second reader",
        approver: "Project lead", planner: "Writer", merger: "Builder", tester: "Editor" }).map(([role, name]) => {
        const { id, type } = people.find(p => p.name === name)!;
        return [role, { id, type }];
      })) }) }));
});

it("keeps dotted inputs literal and distinguishes false and zero from missing values", async () => {
  const v = sample().versions[0]!;
  v.outline.needs[0]!.name = "text.subject";
  const submit = vi.fn();
  const user = userEvent.setup();
  render(<StartForm version={v} submit={submit} cancel={vi.fn()} />);
  await user.click(button("Start workflow"));
  expect(submit).not.toHaveBeenCalled();
  await user.type(screen.getByRole("textbox", { name: /cover/ }), "A topic");
  await user.selectOptions(screen.getAllByRole("combobox")[0]!, "Everyone");
  await user.type(screen.getByRole("spinbutton"), "0");
  await user.selectOptions(screen.getAllByRole("combobox")[1]!, "no");
  await user.click(button("Start workflow"));
  expect(submit).toHaveBeenCalledWith(expect.objectContaining({ kind: "start", needs: {
    "text.subject": "A topic", audience: "Everyone", summary: false, words: 0,
  } }));
});

it("requires full lowercase commits and absolute HTTPS URLs without credentials or spaces", async () => {
  const v = sample().versions[1]!;
  const submit = vi.fn();
  const user = userEvent.setup();
  render(<StartForm version={v} submit={submit} cancel={vi.fn()} />);
  const [, url, commit, text] = screen.getAllByRole("textbox");
  fireEvent.change(text!, { target: { value: "Change" } });
  fireEvent.change(commit!, { target: { value: "A".repeat(40) } });
  for (const value of ["http://example.org", "https://u:p@example.org", "https:///path", "https://example.org/a b",
    "https://example.org/" + "a".repeat(2048)]) {
    fireEvent.change(url!, { target: { value } });
    await user.click(button("Start workflow"));
    expect(screen.getAllByRole("alert")).toHaveLength(2);
    expect(submit).not.toHaveBeenCalled();
  }
  fireEvent.change(url!, { target: { value: "  https://example.org/path  " } });
  for (const length of [40, 64]) {
    fireEvent.change(commit!, { target: { value: "  " + "a".repeat(length) + " " } });
    await user.click(button("Start workflow"));
  }
  expect(submit).toHaveBeenCalledTimes(2);
  expect(submit.mock.lastCall![0].needs).toEqual({ repository: "https://example.org/path", base: "a".repeat(64), change: "Change" });
});

it("exposes the same superseded review by keyboard and in wave order in the text list", async () => {
  const { runs, people } = sample();
  const g = runs[0]!.graph;
  const user = userEvent.setup();
  render(<WorkflowGraph graph={{ ...g, nodes: [...g.nodes].reverse(), partial: true }} people={people} />);
  expect(screen.getByText(/map is incomplete/)).toBeVisible();
  button(/Review the draft.*Superseded/).focus();
  await user.keyboard("{Enter}");
  expect(within(screen.getByRole("dialog")).getByText("Add the opening hours.")).toBeVisible();
  await user.keyboard("{Escape}");
  await user.click(button("Step list"));
  expect(screen.getAllByRole("listitem")[0]).toHaveTextContent("Write a draft");
  expect(screen.getByText("Add the opening hours.")).toBeVisible();
  expect(screen.getByText("Waiting for a decision")).toBeVisible();
  expect(graph.safeParse({ ...g, nodes: [g.nodes[0], g.nodes[0]] }).success).toBe(false);
});

it("uses the erased flag for missing history and refuses verification for a changed head", async () => {
  const rows = sample();
  const current = rows.runs[0]!;
  const source = { ...service(), data: { ...rows, current, recent: [] }, verify: vi.fn()
    .mockResolvedValueOnce(current.verification).mockResolvedValueOnce({ ...current.verification, ok: true,
      head: { ...current.info.head, hash: "0".repeat(64) } }) };
  const page = { run: current.info.work_item_id };
  const ui = () => <WorkflowPages {...props} page={page} service={source} />;
  const { rerender } = render(ui());
  expect(screen.getAllByText(/Details removed/)).toHaveLength(1);
  expect(screen.queryByText("null")).toBeNull();
  fireEvent.click(button("Verify history"));
  expect(await screen.findByText("The history does not match.")).toBeVisible();
  fireEvent.click(button("Verify history"));
  expect(await screen.findByText("The run changed. Verify it again.")).toBeVisible();
  current.graph.run!.head++;
  rerender(ui());
  expect(screen.getByRole("alert")).toHaveTextContent("Reload");
  expect(screen.queryByText("Verify history")).toBeNull();
});

it("marks each promise separately when the version mixes proof and author statements", () => {
  const data = { ...sample(), recent: [] };
  const v = data.versions[0]!;
  v.proven = false;
  v.promises[1]!.proven = false;
  render(<WorkflowPages {...props} page={{ id: v.contract_id }} service={{ ...service(), data }} />);
  expect(screen.getByRole("heading", { name: "2 of 3 promises proven" })).toBeVisible();
  expect(screen.queryByRole("heading", { name: "Proven" })).toBeNull();
  expect(screen.getAllByText("Proven")).toHaveLength(2);
  expect(screen.getByText("Not proven")).toBeVisible();
  expect(screen.queryByRole("alert")).toBeNull();
});

it("shows a release only for the exact unambiguous step in the matching version", () => {
  const { versions, runs } = sample();
  const v = versions[0]!;
  const g = runs[0]!.graph;
  const node = g.nodes.at(-1)!;
  expect(releaseFor(g, node, v)).toBe("Approve");
  expect(releaseFor(g, node, { ...v, hash: "0".repeat(64) })).toBeUndefined();
  expect(releaseFor(g, { ...node, ordered_in: 999 }, v)).toBeUndefined();
  expect(releaseFor(g, { ...node, options: ["Other"] }, v)).toBeUndefined();
  expect(releaseFor(g, { ...node, options: ["Stop", "Stop"] }, v)).toBeUndefined();
  const decide = v.outline.steps.find(s => s.release)!;
  v.outline.steps.push({ ...decide, number: 99 });
  v.outline.states.find(s => s.number === node.ordered_in)!.steps.push(99);
  expect(releaseFor(g, node, v)).toBeUndefined();
});

it("copies the entire ending commit while showing a short ID", async () => {
  const { runs, people } = sample();
  const user = userEvent.setup();
  render(<WorkflowGraph graph={runs[3]!.graph} people={people} />);
  await user.click(button(/Run tests/));
  const dlg = within(screen.getByRole("dialog"));
  expect(dlg.getByText("0123456789")).toBeVisible();
  await user.click(dlg.getByRole("button", { name: "Copy full commit ID" }));
  expect(await navigator.clipboard.readText()).toBe("0123456789abcdef0123456789abcdef01234567");
});

it("checks the key, one-based versions, nonempty options and explicit history erasure", () => {
  const { library, runs } = sample();
  const first = library[0]!;
  expect(builtIn.safeParse({ ...first, key: "Upper" }).success).toBe(false);
  expect(builtIn.safeParse({ ...first, key: "a".repeat(65) }).success).toBe(false);
  expect(version.safeParse({ ...first.version, number: 0 }).success).toBe(false);
  const g = runs[0]!.graph;
  expect(graph.safeParse({ ...g, nodes: [{ ...g.nodes[0], options: [""] }] }).success).toBe(false);
  const row = runs[0]!.history[0]!;
  expect(entry.safeParse({ ...row, number: 0 }).success).toBe(false);
  expect(entry.safeParse({ ...row, body: null }).success).toBe(false);
  expect(entry.safeParse({ ...row, body: undefined }).success).toBe(false);
  expect(entry.safeParse({ ...row, body: undefined, erased: true }).success).toBe(true);
  expect(entry.safeParse({ ...row, erased: true }).success).toBe(false);
});

it("never labels an archived workflow or a mismatched version approved on the list or detail", () => {
  const data = { ...sample(), recent: [] };
  const c = data.contracts[0]!;
  c.state = "archived";
  const ui = (page: { id?: string }) => <WorkflowPages {...props} page={page} access={{ write: true, manage: true }}
    service={{ ...service(), data }} />;
  const { rerender } = render(ui({}));
  expect(button(/Write a text.*Archived/)).toBeVisible();
  expect(screen.queryByText("Version 1 approved")).toBeNull();
  rerender(ui({ id: c.id }));
  expect(screen.getByText(/Archived/)).toBeVisible();
  expect(screen.queryByText("Ready for approval")).toBeNull();
  expect(screen.queryByText("Start workflow")).toBeNull();
  c.state = "active";
  data.versions[0]!.approval!.hash = "f".repeat(64);
  rerender(ui({}));
  expect(screen.queryByText("Version 1 approved")).toBeNull();
});

it.each([["zh-CN","证据"],["zh-TW","證據"]])("labels review evidence separately from proof in %s", async (language, heading) => {
  const { runs, people } = sample();
  await appI18n.changeLanguage(language);
  try {
    render(<WorkflowGraph graph={runs[0]!.graph} people={people} />);
    const review = runs[0]!.graph.nodes.findIndex(n => n.kind === "review");
    fireEvent.click(within(screen.getByRole("region")).getAllByRole("button")[review]!);
    expect(within(screen.getByRole("dialog")).getByRole("heading", { name: heading })).toBeVisible();
  } finally { await appI18n.changeLanguage("en"); }
});

it("marks only a known successful outcome green on finished steps", () => {
  const { runs, people } = sample();
  const g = runs[3]!.graph;
  const check = g.nodes.find(n => n.kind === "check")!;
  const ui = () => <WorkflowGraph graph={g} people={people} />;
  const { rerender } = render(ui());
  for (const outcome of ["failed", "changes", "canceled", "later", undefined, "passed", "approved", "chosen", "done"]) {
    check.outcome = outcome;
    rerender(ui());
    const green = button(/Run tests/).querySelector(".text-done");
    expect(!!green, outcome).toBe(["passed", "approved", "chosen", "done"].includes(outcome ?? ""));
  }
});

it("requires verification coverage from entry one through the current head, without gaps or duplicates", async () => {
  const rows = sample();
  const current = rows.runs[1]!;
  let numbers: number[] = [];
  const source = { ...service(), data: { ...rows, current, recent: [] },
    verify: vi.fn(async () => ({ ok: true, head: current.info.head, entries: numbers.map(number => ({ number, result: "follows" })) })) };
  render(<WorkflowPages {...props} page={{ run: current.info.work_item_id }} service={source} />);
  for (const list of [[], [1, 2], [1, 1, 3], [1, 2, 4], [1, 2, 3]]) {
    numbers = list;
    await userEvent.click(button("Verify history"));
    expect(!!screen.queryByText("The history matches.")).toBe(list.length === 3 && list.join() === "1,2,3");
  }
});

it("opens the approved version, explains replacement and lists unproven promises before approval", async () => {
  const rows = sample();
  const c = rows.contracts[0]!;
  const current = rows.versions[0]!;
  c.newest_version = 2;
  const newer = { ...current, number: 2, proven: false, approval: undefined,
    promises: current.promises.map((p, i) => ({ ...p, proven: i !== 0 })) };
  const data = { ...rows, versions: [newer, ...rows.versions], recent: [] };
  const open = vi.fn();
  const ui = (page: typeof props.page) => <WorkflowPages {...props} page={page} access={{ write: true, manage: true }}
    open={open} service={{ ...service(), data }} />;
  const { rerender } = render(ui({}));
  await userEvent.click(button(/Version 1 approved, version 2 waits for approval/));
  expect(open).toHaveBeenCalledWith({ id: c.id, version: 1 });
  rerender(ui({ id: c.id }));
  expect(button("Start workflow")).toBeVisible();
  rerender(ui({ id: c.id, version: 2 }));
  expect(screen.queryByText("Start workflow")).toBeNull();
  expect(screen.getByText("What should the text cover?")).toBeVisible();
  await userEvent.click(button("Approve"));
  const dialog = within(screen.getByRole("dialog"));
  expect(dialog.getByText(/New runs will use version 2/)).toBeVisible();
  expect(dialog.getByText("Promises not proven · 1")).toBeVisible();
  expect(dialog.getByText(newer.promises[0]!.text)).toBeVisible();
  expect(dialog.queryByText(newer.promises[1]!.text)).toBeNull();
  expect(dialog.getByRole("button", { name: "Approve version" })).toBeEnabled();
});

it("keeps unknown kinds readable while withholding actions", async () => {
  const data = { ...sample(), recent: [] };
  const v = data.versions[0]!;
  v.outline.needs[0]!.type = "later_input";
  v.outline.steps[0]!.kind = "later_step";
  const g = v.examples[0]!.graph;
  const step = g.nodes[0]!;
  Object.assign(step, { kind: "later_step", state: "later_state", waits_for: "later_wait",
    evidence: { kind: "later_evidence", values: { hidden: "omitted" } } });
  const parsed = graph.parse(g);
  v.examples[0]!.graph = parsed;
  const { rerender } = render(<WorkflowPages {...props} page={{ id: v.contract_id }} access={{ manage: true, write: true }}
    service={{ ...service(), data }} />);
  expect(screen.getByText(/later_input/)).toBeVisible();
  expect(screen.queryByRole("button", { name: "Start workflow" })).toBeNull();
  expect(screen.queryByRole("button", { name: "Change assignments" })).toBeNull();
  rerender(<WorkflowGraph graph={{ ...parsed, run: data.runs[0]!.graph.run }} people={data.people} />);
  await userEvent.click(button("Step list"));
  for (const value of ["later_step", "later_state", "later_wait", "later_evidence"]) {
    expect(screen.getByText(new RegExp("Another kind.*" + value))).toBeVisible();
  }
  expect(screen.queryByText("omitted")).toBeNull();
});

it("isolates step names and choices without changing the original answer", async () => {
  const { versions, runs, people } = sample();
  const v = versions[0]!;
  const g = runs[0]!.graph;
  const node = g.nodes.at(-1)!;
  const decision = v.outline.steps.find(s => s.release)!;
  const choice = "نعم\u202e";
  node.options = decision.options = [choice, "Stop"];
  decision.release = choice;
  g.nodes[0]!.name = "מבחן\u2069";
  g.edges = [{ from: g.nodes[0]!.id, to: node.id, kind: "after" }];
  render(<WorkflowGraph graph={g} version={v} people={people} />);
  await userEvent.click(button("Step list"));
  expect(screen.getByText(/^After /).textContent).toBe("After \u20681. מבחן\u2069");
  expect(screen.getByText(/^Continues with /).textContent).toBe("Continues with \u2068نعم\u2069");
  expect(releaseFor(g, node, v)).toBe(choice);
});

it("distinguishes each incoming connection and bounds the card for a large fan-out", async () => {
  const { runs, people } = sample();
  const g = runs[0]!.graph;
  const first = g.nodes[0]!;
  const rest = Array.from({ length: 20 }, (_, i) => ({ ...first, number: i + 2, wave: i + 2, id: "x" + i, name: "Next " + i }));
  g.nodes = [first, ...rest];
  g.edges = rest.map((n, i) => ({ from: first.id, to: n.id, kind: ["after", "order", "result"][i] ?? "result" }));
  render(<WorkflowGraph graph={g} people={people} />);
  expect(screen.getByText(/and 14 more/)).toBeVisible();
  await userEvent.click(button("Step list"));
  expect(screen.getByText(/Next · .*Next 19/)).toBeVisible();
  expect(screen.getByText(/^After /)).toBeVisible();
  expect(screen.getByText(/^Ordered by /)).toBeVisible();
  expect(screen.getAllByText(/^Uses the result of /)).toHaveLength(18);
});

it("clears a missing assignment and invalid input immediately on correction", async () => {
  const { people, versions } = sample();
  const user = userEvent.setup();
  const form = { submit: vi.fn(), cancel: vi.fn() };
  const { unmount } = render(<ApproveForm {...form} people={people} version={versions[1]!} />);
  const check = screen.getAllByRole("combobox").at(-1)!;
  await user.click(button("Approve version"));
  expect(check).toHaveAttribute("aria-invalid", "true");
  await user.selectOptions(check, people.find(p => p.supports?.includes("commands"))!.id);
  expect(check).toHaveAttribute("aria-invalid", "false");
  expect(screen.queryByText(/independent/)).toBeNull();
  unmount();
  render(<StartForm {...form} version={versions[0]!} />);
  await user.click(button("Start workflow"));
  const input = screen.getByRole("textbox", { name: /cover/ });
  expect(input).toHaveAttribute("aria-invalid", "true");
  await user.type(input, "Topic");
  expect(input).toHaveAttribute("aria-invalid", "false");
});

it.each([["zh-CN","规划","系统"],["zh-TW","規劃","系統"]])("uses workflow planning and system meanings in %s", async (locale, plan, system) => {
  await appI18n.changeLanguage(locale);
  try {
    expect(words("Plan")).toBe(plan);
    expect(nameOf([], { type: "system" })).toBe(system);
  } finally { await appI18n.changeLanguage("en"); }
});

it("shows parallel work, check kind and repeats in both the list and the dialog", async () => {
  const { versions } = sample();
  const g = versions[1]!.examples[1]!.graph;
  render(<WorkflowGraph graph={g} people={[]} />);
  const test = g.nodes.filter(n => n.kind === "check" && n.name === "Run tests").at(-1)!;
  const cards = within(screen.getByRole("region")).getAllByRole("button");
  await userEvent.click(cards[g.nodes.indexOf(test)]!);
  const dialog = within(screen.getByRole("dialog"));
  expect(dialog.getByText("Repeat of step 3")).toBeVisible();
  expect(dialog.getByText("Automated check")).toBeVisible();
  expect(dialog.getByText(/In parallel with/)).toBeVisible();
  await userEvent.keyboard("{Escape}");
  await userEvent.click(button("Step list"));
  expect(screen.getByText("Repeat of step 3")).toBeVisible();
  expect(screen.getAllByText(/In parallel with/).length).toBeGreaterThan(1);
});

it("separates accessible labels from help and disables approval without eligible agents", () => {
  const { people, versions } = sample();
  render(<ApproveForm submit={vi.fn()} cancel={vi.fn()} people={people.filter(p => !p.supports)} version={versions[1]!} />);
  expect(button("Approve version")).toBeDisabled();
  const field = screen.getByRole("combobox", { name: "Automated check (test)" });
  expect(field).toHaveAccessibleDescription(/No shared agent in this workspace can run test/);
  expect(field).toHaveAttribute("aria-invalid", "true");
});

it("locks verification against two presses in one event", () => {
  const rows = sample();
  const current = rows.runs[0]!;
  const verify = vi.fn(() => new Promise<never>(() => {}));
  render(<WorkflowPages {...props} service={{ ...service(), verify, data: { ...rows, recent: [], current } }}
    page={{ run: current.info.work_item_id }} />);
  const action = button(/^Verify/);
  act(() => { action.click(); action.click(); });
  expect(verify).toHaveBeenCalledTimes(1);
});

it("locks a second confirmation before React renders the pending state", async () => {
  const data = { ...sample(), recent: [] };
  const change = vi.fn(() => new Promise<never>(() => {}));
  render(<WorkflowPages {...props} service={{ ...service(), change, data }} access={{ write: true, manage: true }}
    page={{ builtin: data.library[0]!.key }} />);
  await userEvent.click(button("Add to workspace"));
  const dialog = within(screen.getByRole("dialog"));
  const action = dialog.getByRole("button", { name: "Add to workspace" });
  act(() => { action.click(); action.click(); });
  expect(change).toHaveBeenCalledTimes(1);
});

it("lets the server validate an unfamiliar input type as plain text", async () => {
  const data = { ...sample(), recent: [] };
  const v = data.versions[0]!;
  v.outline.needs = [{ name: "extra", type: "later", required: true, about: "Extra" }];
  const change = vi.fn();
  render(<WorkflowPages {...props} page={{ id: v.contract_id }} access={{ manage: false, write: true }}
    service={{ ...service(), change, data }} />);
  await userEvent.click(button("Start workflow"));
  const dialog = within(screen.getByRole("dialog"));
  await userEvent.type(dialog.getByRole("textbox", { name: "Extra" }), "01");
  await userEvent.click(dialog.getByRole("button", { name: "Start workflow" }));
  expect(change).toHaveBeenCalledWith(expect.objectContaining({ needs: { extra: "01" } }));
});
