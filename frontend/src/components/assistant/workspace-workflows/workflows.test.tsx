import { appI18n } from "@/i18n";
import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, expect, it, vi } from "vitest";
import type { WorkflowService } from "@/hooks/use-workflows";
import { approved, builtIn, entry, graph, hasProof, releaseFor, version } from "@/schemas/workspace-contracts";
import { nameOf, words } from "./words";
import { WorkflowPages } from "./index";
import { copyId, templateChains } from "./catalog";
import { harness, reviewedHarness, writing } from "@/test/fixtures/workflow-library";
import { workflowExamples } from "@/test/fixtures/workflows";
import { ApproveForm, StartForm } from "./forms";
import { MapViewport } from "../workspace-map/canvas";
import { WorkflowGraph } from "./graph";

vi.mock("@tanstack/react-router", () => ({ Link: "a" }));

const workspace = "wsp_00000000000000000000000000";
const sample = () => workflowExamples(workspace);
const read = { manage: false, write: false };
const props = { live: "live" as const, page: {}, open: vi.fn(), workspace, access: read };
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
  fireEvent.click(button("Change assignments"));
  expect(screen.getByText("Promises not proven · 3")).toBeVisible();
});

it.each(["unchanged", "another field", "another department", "prepared link"])(
  "keeps a department role only with its original assignment (%s)", async edit => {
    const data = { ...sample(), recent: [] };
    const v = data.versions[0]!;
    const team = data.people.find(p => p.type === "department")!;
    const other = { ...team, id: "dep_00000000000000000000000002", name: "Editorial" };
    data.people = [...data.people, other];
    const writer = { type: "department", id: team.id, role: "Author" };
    const roles = { ...v.approval!.roles, writer };
    data.versions[0] = version.parse({ ...v, approval: { ...v.approval, roles } });
    const assign = edit === "prepared link" ? Object.entries(roles).map(([name, p]) => name + "." + p.id).join(",") : undefined;
    const change = vi.fn();
    const user = userEvent.setup();
    render(<WorkflowPages {...props} access={{ manage: true, write: true }}
      page={{ id: v.contract_id, version: v.number, assign }} service={{ ...service(), data, change }} />);
    const description = /Department .*Review team.*, role .*Author/;
    if (!assign) {
      expect.soft(screen.queryByText(description)).toBeVisible();
      await user.click(button("Change assignments"));
    }
    const [field, , approver] = within(screen.getByRole("dialog")).getAllByRole("combobox");
    expect(field).toHaveValue(team.id);
    if (edit === "another field") await user.selectOptions(approver!, data.people[1]!.id);
    if (edit === "another department") await user.selectOptions(field!, other.id);
    const keep = edit === "unchanged" || edit === "another field";
    if (keep) expect.soft(field).toHaveAccessibleDescription(description);
    else expect(field).not.toHaveAccessibleDescription(/Author/);
    await user.click(button("Approve version"));
    expect(change).toHaveBeenCalledExactlyOnceWith({ kind: "approve", id: v.contract_id, number: v.number,
      binding: { hash: v.hash, checks: {}, roles: {
        ...roles, writer: keep ? writer : { type: "department", id: assign ? team.id : other.id },
        approver: edit === "another field" ? { type: "member", id: data.people[1]!.id } : v.approval!.roles.approver,
      } } });
  },
);

it("limits decisions to people, allows command support and checks independent owners", async () => {
  const { versions, people } = sample();
  const v = versions[1]!;
  const submit = vi.fn();
  const user = userEvent.setup();
  const runner = people.find(p => p.supports?.includes("commands"))!;
  const candidates = [...people, { ...runner, id: runner.id.slice(0,-1) + "5", name: "Other tool", capabilities: ["command:other"] },
    { ...runner, id: runner.id.slice(0,-1) + "6", name: "No command support", supports: [] }, { ...people[0]!, id: "mem_00000000000000000000000004", name: "Inactive", eligible: false }];
  render(<ApproveForm people={candidates} version={v} submit={submit} cancel={vi.fn()} />);
  const fields = screen.getAllByRole("combobox");
  expect(within(fields[0]!).getByText(/Test runner/)).toBeVisible();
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
  await user.type(screen.getByRole("textbox", { name: /Target word count/ }), "0");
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
  const problem = screen.getByText("Hash differs");
  expect(problem.closest("details")).toHaveAttribute("open");
  expect(problem).toBeVisible();
  fireEvent.click(button("Verify history"));
  expect(await screen.findByText("The run changed. Verify it again.")).toBeVisible();
  current.graph.run!.head++;
  rerender(ui());
  expect(screen.getByRole("alert")).toHaveTextContent("Reload");
  expect(screen.queryByText("Verify history")).toBeNull();
});

it("summarizes a matching history and lets the reader expand the checked entries", async () => {
  const rows = sample();
  const current = rows.runs[1]!;
  current.info.head.number = current.graph.run!.head = 18;
  const entries = Array.from({ length: 18 }, (_, i) => ({ number: i + 1, result: "follows" }));
  const source = { ...service(), data: { ...rows, current, recent: [] },
    verify: async () => ({ ok: true, head: current.info.head, entries }) };
  render(<WorkflowPages {...props} page={{ run: current.info.work_item_id }} service={source} />);
  await userEvent.click(button("Verify history"));
  const summary = screen.getByText("The history matches. 18 entries checked.");
  expect(screen.getByText("#18 · Matches")).not.toBeVisible();
  await userEvent.click(summary);
  expect(screen.getByText("#18 · Matches")).toBeVisible();
});

it.each([
  ["en", "1 order · 1 awaiting an answer"],
  ["zh-CN", "已执行 1 条指令 · 1 条等待答复"],
  ["zh-TW", "已執行 1 道指令 · 1 道等待答覆"],
] as const)("counts a single order in %s", async (locale, line) => {
  await appI18n.changeLanguage(locale);
  try {
    const rows = sample();
    const current = rows.runs[0]!;
    current.info.steps.ordered = 1;
    render(<WorkflowPages {...props} page={{ run: current.info.work_item_id }}
      service={{ ...service(), data: { ...rows, current, recent: [] } }} />);
    expect(screen.getByText(line, { exact: false })).toBeVisible();
  } finally { await appI18n.changeLanguage("en"); }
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
    expect(!!screen.queryByText(/^The history matches\./)).toBe(list.length === 3 && list.join() === "1,2,3");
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
  await userEvent.click(button(/Version 1 approved · Latest version 2/));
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
  expect(screen.queryByText(/^Continues with /)).toBeNull();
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
  render(<ApproveForm submit={vi.fn()} cancel={vi.fn()} people={people.filter(p => !p.supports?.includes("commands"))} version={versions[1]!} />);
  expect(button("Approve version")).toBeDisabled();
  const field = screen.getByRole("combobox", { name: "Automated check (test)" });
  expect(field).toHaveAccessibleDescription(/No connected agent can run test/);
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

it("requires an optional number to be blank or a safe whole number", async () => {
  const v = sample().versions[0]!;
  v.outline.needs = v.outline.needs.filter(n => n.type === "number");
  const submit = vi.fn();
  render(<StartForm version={v} submit={submit} cancel={vi.fn()} />);
  const input = screen.getByLabelText(/Target word count/);
  for (const value of ["1,000", "1..2", "1e", "1e3", "0.1", "-9007199254740992", "9007199254740992"]) {
    fireEvent.change(input, { target: { value } });
    await userEvent.click(button("Start workflow"));
    expect(submit, value).not.toHaveBeenCalled();
    expect(input).toHaveAccessibleDescription("Enter a valid value.");
  }
  expect(input).toHaveAttribute("inputmode", "decimal");
  for (const value of ["  -9007199254740991 ", "9007199254740991", " 0 ", "  "]) {
    fireEvent.change(input, { target: { value } });
    await userEvent.click(button("Start workflow"));
    expect(submit.mock.lastCall![0].needs).toEqual(value.trim() ? { words: Number(value) } : {});
  }
});

it.each([
  ["check", false, 1, "passed"], ["check", true, 1, "passed"], ["check", false, 0, "done"],
  ["review", false, 0, "approved"], ["review", false, 0, "done"],
] as const)("withholds success when %s evidence (%s, %i) contradicts %s", async (kind, success, exit, outcome) => {
  const { runs, people } = sample();
  const g = runs[3]!.graph;
  const step = g.nodes.find(n => n.kind === kind)!;
  step.outcome = outcome;
  Object.assign(step.evidence!, kind === "review" ? { approved: success } : { passed: success, exit_code: exit });
  render(<WorkflowGraph graph={{ ...g, nodes: [step], edges: [] }} people={people} />);
  const card = button(new RegExp(step.name));
  expect(card.querySelector(".text-done")).toBeNull();
  expect(card).not.toHaveTextContent(/Passed|Approved/);
  await userEvent.click(card);
  const dialog = screen.getByRole("dialog");
  expect(dialog).not.toHaveTextContent(/Passed|Approved/);
  expect(dialog).toHaveTextContent(kind === "check" ? "Failed" : "Changes requested");
});

it("keeps start and assignment drafts per version until success or leaving the workflow", async () => {
  const data = { ...sample(), recent: [] };
  const c = data.contracts[0]!;
  const change = vi.fn();
  const ui = (version?: number) => <WorkflowPages {...props} page={version ? { id: c.id, version } : {}}
    access={{ manage: true, write: true }} service={{ ...service(), data, change }} />;
  const { rerender } = render(ui(1));
  const user = userEvent.setup();
  await user.click(button("Start workflow"));
  await user.type(screen.getByLabelText(/Run title/), "Guide");
  await user.type(screen.getByRole("textbox", { name: /cover/ }), "Draft text");
  await user.selectOptions(screen.getByLabelText(/Who will read/), "Everyone");
  c.revision++;
  c.newest_version = 2;
  data.versions.push({ ...data.versions[0]!, approval: undefined, number: 2, examples: [] });
  rerender(ui(1));
  expect(screen.getByLabelText(/Run title/)).toHaveValue("Guide");
  await user.keyboard("{Escape}");
  await user.click(button("Change assignments"));
  const reviewer = () => within(screen.getByRole("dialog")).getAllByRole("combobox")[1]!;
  const team = data.people.find(p => p.type === "department")!.id;
  await user.selectOptions(reviewer(), team);
  await user.click(button("Back"));
  rerender(ui(2));
  await user.click(button("Approve"));
  expect(reviewer()).toHaveValue("");
  await user.click(button("Back"));
  rerender(ui(1));
  await user.click(button("Change assignments"));
  expect(reviewer()).toHaveValue(team);
  await user.click(button("Back"));
  await user.click(button("Start workflow"));
  expect(screen.getByLabelText(/Run title/)).toHaveValue("Guide");
  expect(screen.getByRole("textbox", { name: /cover/ })).toHaveValue("Draft text");
  expect(screen.getByLabelText(/Who will read/)).toHaveValue("Everyone");
  await user.click(within(screen.getByRole("dialog")).getByRole("button", { name: "Start workflow" }));
  expect(change).toHaveBeenCalledOnce();
  await user.click(button("Start workflow"));
  expect(screen.getByLabelText(/Run title/)).toHaveValue("");
  await user.keyboard("{Escape}");
  rerender(ui());
  rerender(ui(1));
  await user.click(button("Change assignments"));
  expect(reviewer()).not.toHaveValue(team);
});

it("keeps the open approval on its version if a newer one is published on a direct link", async () => {
  const data = { ...sample(), recent: [] };
  const c = data.contracts[1]!;
  const ui = () => <WorkflowPages {...props} page={{ id: c.id }} access={{ manage: true, write: true }}
    service={{ ...service(), data }} />;
  const { rerender } = render(ui());
  await userEvent.click(button("Approve"));
  const builder = within(screen.getByRole("dialog")).getAllByRole("combobox")[0]!;
  await userEvent.selectOptions(builder, data.people[0]!.id);
  c.newest_version = 2;
  c.revision++;
  data.versions.unshift({ ...data.versions[1]!, number: 2, examples: [] });
  rerender(ui());
  expect(screen.getByRole("dialog")).toHaveTextContent("Version 1");
  expect(builder).toHaveValue(data.people[0]!.id);
});

it("keeps Fit and manual zoom at or above 20 percent on a long map", async () => {
  render(<MapViewport size={{ width: 320, height: 25600 }} outline={false}>Steps</MapViewport>);
  await userEvent.click(button("Fit"));
  expect(screen.getByRole("status")).toHaveTextContent("20%");
  expect(button("Zoom out")).toBeDisabled();
  await userEvent.click(button("Zoom in"));
  expect(screen.getByRole("status")).toHaveTextContent("30%");
});

it("labels planned steps with the state and role on run cards", () => {
  const { runs, people } = sample();
  render(<WorkflowGraph graph={runs[1]!.graph} people={people} />);
  expect(button(/Review the draft/)).toHaveTextContent(/Planned.*reviewer/i);
});

it.each(["zh-CN", "zh-TW"])("localizes built-in choices and releases but keeps custom ones in %s", async language => {
  const data = { ...sample(), recent: [] };
  const c = data.contracts[0]!;
  const v = data.versions[0]!;
  await appI18n.changeLanguage(language);
  try {
    const ui = (step?: string) => <WorkflowPages {...props} page={{ id: c.id, step }} service={{ ...service(), data }} />;
    const { rerender } = render(ui());
    const check = (approve: string, stop: string) => {
      expect(screen.getAllByRole("region").at(-1)).toHaveTextContent(approve);
      expect(screen.getByText(new RegExp(approve + ".*" + stop + ".*" + approve))).toBeVisible();
      rerender(ui(v.examples[0]!.graph.nodes.at(-1)!.id));
      expect(screen.getByRole("dialog")).toHaveTextContent(new RegExp(approve + ".*" + stop + ".*" + approve));
    };
    check(words("Approve"), words("Stop"));
    rerender(ui());
    c.built_in = undefined;
    v.hash = "9".repeat(64);
    v.examples[0]!.graph.contract.hash = v.hash;
    rerender(ui());
    check("Approve", "Stop");
  } finally { await appI18n.changeLanguage("en"); }
});

it("identifies orders by outline step and version even when names repeat or change", () => {
  const v = harness.version;
  const g = v.examples[0]!.graph;
  const decision = g.nodes.find(n => n.kind === "decide")!;
  expect(decision.number).toBe(6);
  expect(decision.step).toBe(7);
  expect(releaseFor(g, { ...decision, name: "Earlier name" }, v)).toBe("Yes");
  expect(releaseFor(g, { ...decision, step: 11 }, v)).toBeUndefined();
  expect(releaseFor(g, { ...decision, version: 2 }, v)).toBeUndefined();
  const review = g.nodes[4]!;
  const both = g.nodes.filter(n => n.step === review.step);
  const later = { ...review, wave: 9, number: 20, id: "20" };
  render(<WorkflowGraph graph={{ ...g, nodes: [...both, { ...later, name: "Another label" },
    { ...later, number: 21, id: "21", version: 2 }, { ...later, number: 22, id: "22", step: 10 }] }} people={[]} />);
  expect(screen.getAllByText("Repeat of step 4")).toHaveLength(1);
  expect(button(/Another label/)).toHaveTextContent("Repeat of step 4");
});

it("distinguishes explicit timeouts from exit 124 and keeps stale outcomes and replacements", async () => {
  const { runs, people } = sample();
  const g = runs[3]!.graph;
  const check = g.nodes.find(n => n.kind === "check")!;
  const timed = { ...check, id: "3", number: 3, step: 3, version: 2, state: "stale", replaced_by: "9",
    evidence: { ...check.evidence, timed_out: true, argv_sha256: "b".repeat(64), output_bytes: 0 } };
  const failed = { ...check, id: "9", number: 9, evidence: { ...check.evidence, exit_code: 124 } };
  const mismatch = { ...check, id: "10", number: 10, evidence: { ...check.evidence, commit: "f".repeat(40) } };
  render(<WorkflowGraph graph={graph.parse({ ...g, nodes: [timed, failed, mismatch] })} people={people} />);
  const card = button(/3\. .*Run tests/);
  expect(card).toHaveTextContent(/Superseded.*Stopped at the time limit.*Replaced by.*9/);
  expect(button(/^9\. .*Run tests/)).toHaveTextContent("Failed");
  expect(button(/^9\. .*Run tests/)).not.toHaveTextContent("time limit");
  expect(button(/10\. .*Run tests/)).toHaveTextContent("Failed");
  await userEvent.click(card);
  const dialog = screen.getByRole("dialog");
  expect(dialog).toHaveTextContent("Outline step 3 · Version 2");
  expect(dialog).toHaveTextContent("b".repeat(64));
  expect(dialog).toHaveTextContent("0 bytes");
});

it.each(["done", "stopped"])("explains a contract end in state %s", state => {
  const rows = sample();
  const current = rows.runs[0]!;
  current.info.ended = { reason: "contract" };
  current.info.state = current.graph.run!.state = state;
  render(<WorkflowPages {...props} page={{ run: current.info.work_item_id }}
    service={{ ...service(), data: { ...rows, current, recent: [] } }} />);
  expect(screen.getByText(state === "done" ? "The workflow ended with a result."
    : "The workflow stopped without a result.")).toBeVisible();
  expect(!!screen.queryByText("The steps below show where it stopped.")).toBe(state === "stopped");
});

it("does not point to erased steps when only Start remains on a stopped run", () => {
  const rows = sample();
  const current = rows.runs[0]!;
  current.info.ended = { reason: "contract" };
  current.info.state = current.graph.run!.state = "stopped";
  current.info.steps.open = 0;
  current.graph = { ...current.graph, partial: true, edges: [],
    nodes: [{ id: "0", number: 0, kind: "start", name: "Start", wave: 0, state: "done" }] };
  current.history = current.history.map(row => ({ ...row, erased: true, body: undefined }));
  render(<WorkflowPages {...props} page={{ run: current.info.work_item_id }}
    service={{ ...service(), data: { ...rows, current, recent: [] } }} />);
  expect(screen.getByText("The workflow stopped without a result.")).toBeVisible();
  expect(screen.queryByText("The steps below show where it stopped.")).toBeNull();
});

it.each(["member", "agent", "runtime"])("explains lost access for starter type %s", type => {
  const rows = sample();
  const current = rows.runs[1]!;
  const starter = rows.people.find(p => p.type === type);
  current.info.started_by = { type, id: starter?.id ?? "rtm_00000000000000000000000001" };
  const ui = (reason: string) => {
    current.info.ended = { reason };
    return <WorkflowPages {...props} page={{ run: current.info.work_item_id }}
      service={{ ...service(), data: { ...rows, current, recent: [] } }} />;
  };
  const { rerender } = render(ui("order_refused"));
  expect(screen.getByText("The next step could not be assigned.")).toBeVisible();
  rerender(ui("access_lost"));
  expect(screen.getByText("The run’s starter can no longer assign work here.")).toBeVisible();
});

it("uses the work limit only for a failed run", () => {
  const rows = sample();
  const current = rows.runs[0]!;
  current.info.ended = { reason: "work_limit", limit: "children" };
  const ui = (state: string) => {
    current.info.state = current.graph.run!.state = state;
    return <WorkflowPages {...props} page={{ run: current.info.work_item_id }}
      service={{ ...service(), data: { ...rows, current, recent: [] } }} />;
  };
  const { rerender } = render(ui("failed"));
  expect(screen.getByText(/direct children/)).toBeVisible();
  current.info.ended = { reason: "work_limit" };
  rerender(ui("failed"));
  expect(screen.getByText(/exceed a limit on work items/)).toBeVisible();
  rerender(ui("canceled"));
  expect(screen.getByText("Someone closed the run item.")).toBeVisible();
  expect(screen.queryByText(/exceed a limit on work items/)).toBeNull();
});

it("names the answered order in history and the turn that processed it", () => {
  const rows = sample();
  const current = rows.runs[0]!;
  const review = current.graph.nodes[1]!;
  const answer = current.history[1]!;
  answer.erased = false;
  answer.body = { order: review.number };
  const ui = () => <WorkflowPages {...props} page={{ run: current.info.work_item_id }}
    service={{ ...service(), data: { ...rows, current, recent: [] } }} />;
  const { rerender } = render(ui());
  const summaries = () => Array.from(screen.getByText("History").parentElement!.querySelectorAll("summary"), s => s.textContent);
  expect(summaries()[1]).toMatch(/Review the draft.*Changes requested/);
  expect(summaries()[2]).toMatch(/processed.*Review the draft/);
  answer.body.order = 99;
  rerender(ui());
  expect(summaries()[1]).toContain("Step answered · Order 99");
  expect(summaries()[2]).not.toContain(review.name);
});

it("names the initial orders and adopted result without borrowing erased history", () => {
  const rows = sample();
  const current = rows.runs[0]!;
  const first = current.graph.nodes[0]!;
  current.graph.nodes.forEach(n => n.wave++);
  const [start, , turn] = current.history;
  current.history = [start!, { ...turn!, number: 2 },
    { ...turn!, kind: "ended", body: { outcome: "done", result_of: first.number } }];
  const ui = () => <WorkflowPages {...props} page={{ run: current.info.work_item_id }}
    service={{ ...service(), data: { ...rows, current, recent: [] } }} />;
  const { rerender } = render(ui());
  const summaries = screen.getByText("History").parentElement!.querySelectorAll("summary");
  expect(summaries[1]).toHaveTextContent(/First steps ordered.*Write a draft/);
  expect(summaries[2]).toHaveTextContent(/Done.*Write a draft/);
  current.history[1] = { ...turn!, number: 2, erased: true, body: undefined };
  rerender(ui());
  expect(summaries[1]).toHaveTextContent("Details removed");
  expect(summaries[1]).not.toHaveTextContent(first.name);
});

it("separates workspace stops, terminal results, and unknown history names", () => {
  const rows = sample();
  const current = rows.runs[0]!;
  current.history.forEach((h, i) => { h.kind = ["stopped", "continued", "a.future.kind"][i]!; });
  const ui = () => <WorkflowPages {...props} page={{ run: current.info.work_item_id }}
    service={{ ...service(), data: { ...rows, current, recent: [] } }} />;
  const { rerender } = render(ui());
  expect(screen.getByText(/orders · 1 awaiting an answer/)).toBeVisible();
  expect(screen.getByText(/remains open/)).toBeVisible();
  expect(screen.getByText(/Workspace stopped/)).toBeVisible();
  expect(screen.getByText(/Workspace resumed/)).toBeVisible();
  expect(screen.getByText("a.future.kind")).toBeVisible();
  current.info.steps.open = 0;
  current.graph.run!.state = current.info.state = "stopped";
  rerender(ui());
  expect(screen.getByText(/without a result/)).toBeVisible();
  current.graph.run!.state = current.info.state = "canceled";
  rerender(ui());
  expect(screen.getByText("Someone closed the run item.")).toBeVisible();
});

it.each(["en", "zh-CN", "zh-TW"])("covers the exact library words and all proven headings in %s", async language => {
  await appI18n.changeLanguage(language);
  try {
    for (const b of [writing, harness, reviewedHarness]) {
      const v = b.version, o = v.outline;
      const labels = [o.name, ...o.needs.map(n => n.about!), ...o.roles.flatMap(r => [r.name, r.about]),
        ...o.steps.flatMap(s => [s.name, ...s.options ?? [], ...s.gives?.map(g => g.description || g.name) ?? []]),
        ...o.states.flatMap(s => [s.name, ...s.next.flatMap(n => n.when ?? [])])];
      for (const label of labels) expect(words(label) === label, label).toBe(language === "en");
      const { container, unmount } = render(<WorkflowPages {...props} page={{ builtin: b.key }}
        service={{ ...service(), data: { ...sample(), library: [b], recent: [] } }} />);
      for (const p of v.promises) {
        const exact = screen.getByText(p.text);
        const heading = exact.closest("li")?.querySelector("h4")?.textContent;
        expect(heading).toBeTruthy();
        expect(heading).not.toBe(p.text);
        expect(exact.closest("details")?.querySelector("summary")?.textContent === "What exactly is proven").toBe(language === "en");
        expect(/\p{Script=Han}/u.test(heading!)).toBe(language !== "en");
      }
      expect(container).toHaveTextContent(words(o.roles[0]!.about));
      unmount();
    }
  } finally { await appI18n.changeLanguage("en"); }
});

it("keeps custom versions, changed guarantees and author promises literal", async () => {
  const data = { ...sample(), library: [writing], recent: [] };
  const c = data.contracts[0]!;
  const v = structuredClone(writing.version);
  v.contract_id = c.id;
  v.hash = v.build!.source_sha256 = "e".repeat(64);
  v.examples[0]!.graph.contract.hash = v.hash;
  v.proven = false;
  v.promises[0]!.proven = false;
  v.promises[1]!.text = "Read the draft";
  data.versions[0] = v;
  await appI18n.changeLanguage("zh-TW");
  try {
    render(<WorkflowPages {...props} page={{ id: c.id }} service={{ ...service(), data }} />);
    expect(screen.getByRole("heading", { name: "Write a text" })).toBeVisible();
    expect(screen.getByText("Writes and revises the text")).toBeVisible();
    expect(button(/Read the draft/)).toBeVisible();
    expect(screen.getByText(v.promises[0]!.text).closest("li")!.querySelector("details")).toBeNull();
    expect(screen.getByText("Read the draft").closest("li")!.querySelector("details")).toBeNull();
  } finally { await appI18n.changeLanguage("en"); }
});

it("keeps earlier orders in their own language after the run changes version", async () => {
  const g = structuredClone(harness.version.examples[0]!.graph);
  const node = g.nodes.find(n => n.kind === "decide")!;
  node.version = 1;
  g.contract.version = 2;
  await appI18n.changeLanguage("zh-CN");
  try {
    render(<WorkflowGraph graph={g} template version={{ ...harness.version, number: 2 }} people={[]} />);
    expect(button(/Merge this change/)).not.toHaveTextContent(/选择.*是.*后继续/);
    expect(button(/规划/)).toBeVisible();
    fireEvent.click(button(/Merge this change/));
    const dialog = screen.getByRole("dialog");
    expect(dialog).toHaveTextContent(/No.*Yes/);
    expect(dialog).toHaveTextContent("大纲步骤 7 · 版本 1");
  } finally { await appI18n.changeLanguage("en"); }
});

it("keeps the state name separate from its library phase and accepts optional outputs", () => {
  const v = structuredClone(writing.version);
  const state = v.outline.states[0]!;
  expect([state.name, state.phase]).toEqual(["Writing", "Building"]);
  const output = v.outline.steps[0]!.gives![0]!;
  const parsed = version.parse({ ...v, outline: { ...v.outline,
    steps: [{ ...v.outline.steps[0], gives: [{ ...output, required: undefined }] }] } });
  expect(parsed.outline.steps[0]!.gives![0]!.required).toBe(false);
});

it("never presents positive evidence for failed checks or reviews", async () => {
  const { runs, people } = sample();
  const g = runs[3]!.graph;
  const check = g.nodes.find(n => n.kind === "check")!;
  const review = g.nodes.find(n => n.kind === "review")!;
  const nodes = [{ ...check, state: "failed" }, { ...review, state: "failed" },
    { ...check, id: "failed-check", outcome: "failed" }, { ...review, id: "failed-review", outcome: "failed" }];
  render(<WorkflowGraph graph={{ ...g, nodes }} people={people} />);
  await userEvent.click(button("Step list"));
  for (const row of screen.getAllByRole("listitem")) {
    const evidence = within(row).getByText("Step evidence").closest("section")!;
    expect(evidence).toHaveTextContent("Failed");
    expect(row).not.toHaveTextContent(/Passed|Approved/);
  }
});

it("uses only the recorded verdict for check and review evidence", async () => {
  const { runs, people } = sample();
  const g = runs[3]!.graph;
  const check = g.nodes.find(n => n.kind === "check")!;
  const review = g.nodes.find(n => n.kind === "review")!;
  const nodes = [
    { ...review, outcome: "changes" },
    ...[check, review].flatMap(step => [
      { ...step, outcome: undefined },
      { ...step, state: "canceled", outcome: "canceled" },
      { ...step, state: "working", outcome: undefined },
      { ...step, state: "waiting" },
    ]),
  ].map((n, i) => ({ ...n, id: String(i), number: i, wave: i }));
  render(<WorkflowGraph graph={{ ...g, nodes, edges: [] }} people={people} />);
  await userEvent.click(button("Step list"));
  const sections = screen.getAllByText("Step evidence").map(h => h.closest("section")!);
  expect(sections).toHaveLength(nodes.length);
  expect(sections[0]).toHaveTextContent("Changes requested");
  for (const [i, section] of sections.entries()) {
    expect(section).not.toHaveTextContent(/Approved|Passed/);
    if (i > 0) expect(section).not.toHaveTextContent(/Failed|Changes requested/);
    expect(section).toHaveTextContent(nodes[i]!.kind === "check" ? "test" : "The details are clear.");
  }
});

it("uses the same time limit label on the card, in the dialog and in the step list", async () => {
  const { runs, people } = sample();
  const g = runs[3]!.graph;
  const check = g.nodes.find(n => n.kind === "check")!;
  Object.assign(check, { state: "failed", outcome: "failed" });
  Object.assign(check.evidence!, { passed: false, timed_out: true, exit_code: 124 });
  render(<WorkflowGraph graph={{ ...g, nodes: [check], edges: [] }} people={people} />);
  const timeout = "Stopped at the time limit";
  const card = button(/Run tests/);
  expect(card).toHaveTextContent(timeout);
  await userEvent.click(card);
  const dialog = screen.getByRole("dialog");
  expect(dialog).toHaveTextContent(timeout);
  expect(dialog).not.toHaveTextContent("Failed");
  await userEvent.keyboard("{Escape}");
  await userEvent.click(button("Step list"));
  expect(screen.getByRole("listitem")).toHaveTextContent(timeout);
  expect(screen.getByRole("listitem")).not.toHaveTextContent("Failed");
});

it("keeps a custom run name in the header and back button even for a library hash", async () => {
  const data = sample();
  const current = data.runs[0]!;
  const page = { id: current.info.contract_id, run: current.info.work_item_id };
  const ui = () => <WorkflowPages {...props} page={page} service={{ ...service(), data: { ...data, current, recent: [] } }} />;
  await appI18n.changeLanguage("zh-CN");
  try {
    const { rerender } = render(ui());
    expect(screen.getAllByText(words("Write a text"))).toHaveLength(2);
    current.graph.contract.name = "Plan";
    rerender(ui());
    expect(screen.getAllByText("Plan")).toHaveLength(2);
    expect(button("Plan")).toBeVisible();
    expect(button(/起草文本/)).toBeVisible();
  } finally { await appI18n.changeLanguage("en"); }
});

function preparedVersion() {
  const data = { ...sample(), recent: [] };
  const id = data.contracts[1]!.id;
  data.versions[1] = { ...harness.version, contract_id: id };
  const [, lead, writer, editor, runner, builder, , team] = data.people;
  const roles = { planner: writer!, builder: builder!, reviewer: team!, approver: lead!, merger: builder!, tester: editor! };
  const checks = { test: runner!.id, safe: runner!.id, deployed: runner!.id };
  const assign = [...Object.entries(roles).map(([name, p]) => name + "." + p.id),
    ...Object.entries(checks).map(([name, id]) => "check-" + name + "." + id)].join(",");
  const source = { ...service(), data };
  const open = vi.fn();
  const page = { id, version: harness.version.number };
  const ui = (link?: string, manage = true) => <WorkflowPages {...props} open={open} service={source}
    page={{ ...page, assign: link }} access={{ manage, write: true }} />;
  return { page, source, open, ui, roles, checks, assign };
}

it("waits for the last check agents and submits all nine prepared choices only on approval", async () => {
  const { source, open, ui, roles, checks, assign, page } = preparedVersion();
  const people = source.data.people;
  source.data.people = people.filter(p => !p.supports?.includes("commands"));
  const retry = vi.fn();
  source.roster = { loading: true, error: "error", retry };
  const { rerender } = render(ui(assign));
  const dialog = within(screen.getByRole("dialog"));
  expect(dialog.getByText(/prepared these choices/)).toBeVisible();
  const check = dialog.getByRole("combobox", { name: "Automated check (test)" });
  expect(check).toHaveAccessibleDescription(/Loading/);
  const approve = button("Approve version");
  expect(approve).toBeDisabled();
  expect(dialog.queryByText(/No connected agent/)).toBeNull();
  source.roster = { loading: false, error: "incomplete", retry };
  rerender(ui(assign));
  expect(dialog.getByRole("alert")).toHaveTextContent(/incomplete/);
  expect(dialog.queryByText(/No connected agent/)).toBeNull();
  expect(approve).toBeDisabled();
  fireEvent.submit(approve.closest("form")!);
  await userEvent.click(dialog.getByRole("button", { name: "Retry" }));
  expect(retry).toHaveBeenCalledOnce();
  source.data.people = people;
  source.roster = undefined;
  rerender(ui(assign));
  expect(check).toHaveValue(checks.test);
  expect(approve).toBeEnabled();
  expect(source.change).not.toHaveBeenCalled();
  await userEvent.click(approve);
  expect(source.change).toHaveBeenCalledExactlyOnceWith({ kind: "approve", id: page.id, number: page.version,
    binding: { hash: harness.version.hash, checks,
      roles: Object.fromEntries(Object.entries(roles).map(([key, { type, id }]) => [key, { type, id }])) } });
  expect(open).toHaveBeenCalledWith({ ...page, assign: undefined });
});

it("marks unknown, ineligible and conflicting choices, and ignores links without permission", async () => {
  const { source, ui, roles, assign } = preparedVersion();
  const { rerender } = render(ui(assign, false));
  expect(screen.queryByRole("dialog")).toBeNull();
  for (const bad of [assign + ",bad", assign + ",planner." + roles.builder.id, assign + ",unknown." + roles.builder.id,
    assign + ",check-unknown." + roles.builder.id, assign + " ".repeat(2000)]) {
    rerender(ui(bad));
    expect(screen.queryByRole("dialog")).toBeNull();
  }
  rerender(ui(assign.replace(roles.planner.id, "agt_00000000000000000000000099")
    .replace(roles.approver.id, roles.builder.id).replace(roles.reviewer.id, roles.builder.id)));
  const fields = within(screen.getByRole("dialog")).getAllByRole("combobox");
  for (const index of [0, 3]) {
    expect(fields[index]).toHaveValue("");
    expect(fields[index]).toHaveAttribute("aria-invalid", "true");
  }
  expect(fields[2]).toHaveAccessibleDescription(/Cannot be the same person or agent/);
  await userEvent.click(button("Approve version"));
  expect(source.change).not.toHaveBeenCalled();
  // This reviewer excludes only the builder by name, but cannot do any work.
  rerender(ui(assign.replace(roles.reviewer.id, roles.planner.id)));
  expect(screen.getByRole("combobox", { name: "reviewer" })).toHaveAccessibleDescription(/same person or agent as .*planner/);
  await userEvent.click(button("Approve version"));
  expect(source.change).not.toHaveBeenCalled();
});

it("keeps a whole edited draft only for the same link and removes assign on close", async () => {
  const { ui, open, page, roles, assign } = preparedVersion();
  const { rerender } = render(ui());
  const planner = () => within(screen.getByRole("dialog")).getAllByRole("combobox")[0]!;
  await userEvent.click(button("Approve"));
  await userEvent.selectOptions(planner(), roles.builder.id);
  await userEvent.click(button("Back"));
  rerender(ui(assign));
  expect(planner()).toHaveValue(roles.planner.id);
  await userEvent.selectOptions(planner(), roles.tester.id);
  await userEvent.keyboard("{Escape}");
  expect(open).toHaveBeenCalledWith({ ...page, assign: undefined });
  rerender(ui());
  rerender(ui(assign));
  expect(planner()).toHaveValue(roles.tester.id);
  rerender(ui("builder." + roles.builder.id));
  expect(planner()).toHaveValue("");
});

it("groups each agent once and describes the agent, department and person as text", async () => {
  const { ui, source, roles, assign } = preparedVersion();
  const department = { id: roles.reviewer.id, name: roles.reviewer.name };
  const description = "<img src=x> Writes the plan";
  const agent = (id: string) => ({ type: "agent" as const, id });
  source.data.people = source.data.people.map(p => {
    if (p === roles.planner) return { ...p, description, departments: [department, { id: "other", name: "Editorial" }] };
    if (p === roles.approver) return { ...p, role: "Administrator" };
    if (p === roles.reviewer) return { ...p, leader: agent(roles.builder.id), members: [agent(roles.planner.id), agent(roles.tester.id)] };
    return p;
  });
  render(ui(assign));
  const dialog = within(screen.getByRole("dialog"));
  const fields = dialog.getAllByRole("combobox");
  expect(within(fields[0]!).getAllByRole("group").map(el => el.getAttribute("label"))).toEqual([
    "People", department.name, "Agents without a department", "Departments", "Agents that run checks",
  ]);
  expect(within(fields[0]!).getAllByRole("option", { name: /Writer/ })).toHaveLength(1);
  expect(within(fields[0]!).getByRole("group", { name: department.name })).toHaveTextContent("Writer");
  expect(fields[0]).toHaveAccessibleDescription(/Review team.*Editorial/);
  expect(dialog.getByText(description)).toHaveClass("line-clamp-2");
  expect(dialog.queryByRole("img")).toBeNull();
  expect(fields[2]).toHaveAccessibleDescription(/Lead.*Builder.*Members.*Writer.*Editor/);
  expect(fields[3]).toHaveAccessibleDescription(/Administrator/);
});

it("groups and explains command agents only for ordinary roles", async () => {
  const { ui, assign, roles, checks } = preparedVersion();
  render(ui(assign));
  const dialog = within(screen.getByRole("dialog"));
  const planner = dialog.getAllByRole("combobox")[0]!;
  const check = dialog.getByRole("combobox", { name: "Automated check (test)" });
  const group = { name: "Agents that run checks" };
  expect(within(planner).getByRole("group", group)).toHaveTextContent("Test runner");
  expect(within(check).queryByRole("group", group)).toBeNull();
  expect(check).toHaveValue(checks.test);
  await userEvent.selectOptions(planner, checks.test);
  expect(planner).toHaveValue(checks.test);
  expect(planner).toHaveAccessibleDescription(/only if it also works with a model/);
  expect(check).not.toHaveAccessibleDescription(/model/);
  await userEvent.selectOptions(planner, roles.planner.id);
  expect(planner).not.toHaveAccessibleDescription(/model/);
});

it.each([false, true])("never restores a prepared draft by hand (approved %s)", async approved => {
  const { source, ui, roles, assign } = preparedVersion();
  const v = source.data.versions[1]!;
  if (approved) {
    source.data.contracts[1]!.approved_version = v.number;
    v.approval = { ...source.data.versions[0]!.approval!, hash: v.hash,
      roles: { planner: { type: "agent", id: roles.builder.id } } };
  }
  const { rerender } = render(ui(assign));
  const fields = () => within(screen.getByRole("dialog")).getAllByRole("combobox");
  await userEvent.selectOptions(fields()[0]!, roles.tester.id);
  await userEvent.click(button("Back"));
  rerender(ui());
  await userEvent.click(button(approved ? "Change assignments" : "Approve"));
  expect(fields()[0]).toHaveValue(approved ? roles.builder.id : "");
  expect(fields()[1]).toHaveValue("");
  expect(fields().at(-1)).toHaveValue("");
});

function holdChange(source: WorkflowService) {
  let finish!: (target?: string) => void;
  let fail!: (error: Error) => void;
  const pending = new Promise<string | undefined>((resolve, reject) => { finish = resolve; fail = reject; });
  source.change = vi.fn(() => pending);
  return { finish, fail };
}

it.each(["success", "failure"])("keeps one approval busy through a live revision and delivers its %s", async outcome => {
  const { source, ui, assign, open, page } = preparedVersion();
  const { finish, fail } = holdChange(source);
  const { rerender } = render(ui(assign));
  await userEvent.click(button("Approve version"));
  const v = source.data.versions[1]!;
  v.approval = { ...source.data.versions[0]!.approval!, hash: v.hash };
  source.data.contracts[1]!.approved_version = v.number;
  rerender(ui(assign));
  const approve = button("Approve version");
  expect(approve).toBeDisabled();
  expect(button("Back")).toBeDisabled();
  await act(async () => { fireEvent.submit(approve.closest("form")!); });
  expect(source.change).toHaveBeenCalledOnce();
  if (outcome === "failure") {
    await act(async () => fail(new Error()));
    expect(screen.getByRole("alert")).toHaveTextContent(/Couldn’t save/);
    expect(button("Approve version")).toBeEnabled();
    expect(open).not.toHaveBeenCalled();
  } else {
    await act(async () => finish());
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(open).toHaveBeenCalledWith({ ...page, assign: undefined });
  }
});

it.each(["workspace", "workflow", "version", "link"])("ignores a late approval after changing the %s", async change => {
  const { source, ui, assign, open, page, roles } = preparedVersion();
  const { finish } = holdChange(source);
  const { rerender } = render(ui(assign));
  await userEvent.click(button("Approve version"));
  expect(source.change).toHaveBeenCalledOnce();
  const next = { ...page, assign };
  if (change === "workflow") next.id = source.data.contracts[0]!.id;
  if (change === "link") next.assign = assign.replace(roles.planner.id, roles.tester.id);
  if (change === "version") {
    next.version++;
    source.data.versions.push({ ...source.data.versions[1]!, number: next.version });
  }
  rerender(<WorkflowPages {...props} workspace={change === "workspace" ? "other" : workspace}
    service={source} page={next} open={open} access={{ manage: true, write: true }} />);
  await act(async () => finish());
  expect(open).not.toHaveBeenCalled();
});

it("keeps an approval locked after a visit to the list", async () => {
  const { source, ui, assign, open } = preparedVersion();
  const { finish } = holdChange(source);
  const { rerender } = render(ui(assign));
  await userEvent.click(button("Approve version"));
  rerender(<WorkflowPages {...props} service={source} open={open} page={{}} access={{ manage: true, write: true }} />);
  rerender(ui());
  await userEvent.click(button("Approve"));
  expect(button("Approve version")).toBeDisabled();
  await act(async () => { fireEvent.submit(button("Approve version").closest("form")!); });
  rerender(ui(assign));
  expect(button("Approve version")).toBeDisabled();
  expect(source.change).toHaveBeenCalledOnce();
  await act(async () => finish());
  expect(screen.queryByRole("dialog")).toBeNull();
});

it("closes a start form once its version is no longer approved", async () => {
  const { source, open } = preparedVersion();
  const v = source.data.versions[0]!;
  v.outline.needs = [];
  const { fail } = holdChange(source);
  const ui = () => <WorkflowPages {...props} open={open} service={source}
    page={{ id: v.contract_id, version: v.number }} access={{ manage: true, write: true }} />;
  const { rerender } = render(ui());
  await userEvent.click(button("Start workflow"));
  await userEvent.click(within(screen.getByRole("dialog")).getByRole("button", { name: "Start workflow" }));
  source.data.contracts[0]!.approved_version = v.number + 1;
  rerender(ui());
  expect(screen.getByRole("dialog")).toBeVisible();
  await act(async () => fail(new Error()));
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(screen.queryByRole("button", { name: "Start workflow" })).toBeNull();
});

it("forgets what was sent after the person opened another version", async () => {
  const { source, open } = preparedVersion();
  const v = source.data.versions[0]!;
  v.outline.needs = [{ name: "goal", type: "text", required: true }];
  source.data.versions.push({ ...v, number: v.number + 1 });
  const { finish } = holdChange(source);
  const ui = (version: number) => <WorkflowPages {...props} open={open} service={source}
    page={{ id: v.contract_id, version }} access={{ manage: true, write: true }} />;
  const field = () => within(screen.getByRole("dialog")).getByRole("textbox", { name: "goal" });
  const { rerender } = render(ui(v.number));
  await userEvent.click(button("Start workflow"));
  await userEvent.type(field(), "Sent once");
  await userEvent.click(within(screen.getByRole("dialog")).getByRole("button", { name: "Start workflow" }));
  expect(source.change).toHaveBeenCalledOnce();
  rerender(ui(v.number + 1));
  await act(async () => finish(source.data.runs[0]!.info.work_item_id));
  expect(open).not.toHaveBeenCalled();
  rerender(ui(v.number));
  await userEvent.click(button("Start workflow"));
  expect(field()).toHaveValue("");
});

it.each(["add", "start"])("only opens the %s result on the page that sent the request", async action => {
  const { source, open } = preparedVersion();
  const v = source.data.versions[0]!;
  v.outline.needs = [];
  const start = action === "start";
  const page = start ? { id: v.contract_id, version: v.number } : { builtin: source.data.library[0]!.key };
  const ui = (workspace: string) => <WorkflowPages {...props} workspace={workspace} open={open}
    service={source} page={page} access={{ manage: true, write: true }} />;
  const name = start ? "Start workflow" : "Add to workspace";
  const target = start ? source.data.runs[0]!.info.work_item_id : source.data.contracts[1]!.id;
  for (const leave of [true, false]) {
    const { finish } = holdChange(source);
    const { rerender, unmount } = render(ui(workspace));
    await userEvent.click(button(name));
    await userEvent.click(within(screen.getByRole("dialog")).getByRole("button", { name }));
    expect(source.change).toHaveBeenCalledOnce();
    if (leave) rerender(ui("other"));
    await act(async () => finish(target));
    if (leave) expect(open).not.toHaveBeenCalled();
    else expect(open).toHaveBeenCalledExactlyOnceWith(start ? { ...page, run: target } : { id: target });
    unmount();
  }
});

it("keeps edits made after submitting a start even across versions", async () => {
  const { source } = preparedVersion();
  const v = source.data.versions[0]!;
  v.outline.needs = [];
  source.data.versions.push({ ...v, number: 2 });
  const { finish } = holdChange(source);
  const ui = (version: number) => <WorkflowPages {...props} service={source} page={{ id: v.contract_id, version }}
    access={{ manage: true, write: true }} />;
  const { rerender } = render(ui(1));
  await userEvent.click(button("Start workflow"));
  const form = within(screen.getByRole("dialog"));
  await userEvent.type(form.getByRole("textbox"), "First");
  await userEvent.click(form.getByRole("button", { name: "Start workflow" }));
  await userEvent.type(form.getByRole("textbox"), " edited");
  rerender(ui(2));
  await act(async () => finish(source.data.runs[0]!.info.work_item_id));
  rerender(ui(1));
  await userEvent.click(button("Start workflow"));
  expect(screen.getByRole("textbox")).toHaveValue("First edited");
});

it.each([false, true])("keeps a manual draft when a different assignment link succeeds (edited %s)", async edited => {
  const { ui, roles, assign, source } = preparedVersion();
  const { finish } = holdChange(source);
  const { rerender } = render(ui());
  const planner = () => within(screen.getByRole("dialog")).getAllByRole("combobox")[0]!;
  await userEvent.click(button("Approve"));
  await userEvent.selectOptions(planner(), roles.builder.id);
  await userEvent.click(button("Back"));
  rerender(ui(assign));
  if (edited) await userEvent.selectOptions(planner(), roles.approver.id);
  await userEvent.click(button("Approve version"));
  expect(source.change).toHaveBeenCalledOnce();
  await act(async () => finish());
  rerender(ui());
  await userEvent.click(button("Approve"));
  expect(planner()).toHaveValue(roles.builder.id);
});

it.each(["write access", "approval"])("isolates a failed start after losing %s", async loss => {
  const { source } = preparedVersion();
  const v = source.data.versions[0]!;
  v.outline.needs = [];
  const { fail } = holdChange(source);
  const ui = (write: boolean) => <WorkflowPages {...props} service={source}
    page={{ id: v.contract_id, version: v.number }} access={{ manage: true, write }} />;
  const { rerender } = render(ui(true));
  await userEvent.click(button("Start workflow"));
  await userEvent.click(within(screen.getByRole("dialog")).getByRole("button", { name: "Start workflow" }));
  if (loss === "approval") source.data.contracts[0]!.approved_version = 2;
  rerender(ui(loss !== "write access"));
  await act(async () => fail(new Error()));
  expect(screen.queryByRole("dialog")).toBeNull();
  await userEvent.click(button(loss === "approval" ? "Approve" : "Change assignments"));
  expect(screen.queryByText(/Couldn’t save this change/)).toBeNull();
});

it("shows stopped results before the graph and links commits only within the run's repository", async () => {
  const rows = sample();
  const commit = "a".repeat(40);
  const current = { ...rows.runs[0]!, result: { summary: "Stopped", partial: true, omitted: 2,
    open_points: [{ key: "R-2", work_item_id: rows.runs[1]!.info.work_item_id, step: "Read", order: 3,
      reason: "Changes requested", findings: "First\nSecond", cut: true, report: "<b>failure</b>", commit }, {}],
    merges: [{ step: "First merge", commit: "b".repeat(40) }] } };
  current.info.state = current.graph.run!.state = "stopped";
  current.info.ended = { reason: "contract", detail: "<small>Stopped</small>" };
  const values = { link: "https://user@github.com/sample/project/pull/1" };
  current.graph.nodes[0]!.evidence = { kind: "work", values };
  const ui = () => <WorkflowPages {...props} page={{ run: current.info.work_item_id }}
    service={{ ...service(), data: { ...rows, current, recent: [] } }} />;
  const { rerender } = render(ui());
  expect(screen.queryByText("The steps below show where it stopped.")).toBeNull();
  for (const text of [/<small>Stopped/, /Only part of this result/, /left out: 2/, "Open points",
    "Changes requested", "First Second", /Only part of the finding/, "<b>failure</b>", "Earlier merges", "First merge"]) {
    expect(screen.getByText(text)).toBeVisible();
  }
  expect(screen.getByText("R-2").closest("a")).toBeTruthy();
  expect(screen.getByText("aaaaaaaaaa").closest("a")).toBeNull();
  expect(screen.getAllByText("Copy full commit ID")).toHaveLength(2);
  values.link = "https://github.com/sample/project/pull/1";
  rerender(ui());
  expect(screen.getByText("aaaaaaaaaa").closest("a")).toHaveAttribute("href", "https://github.com/sample/project/commit/" + commit);
  current.graph.nodes[2]!.evidence = { kind: "work", values: { link: "https://github.com/another/project/pull/2" } };
  rerender(ui());
  expect(screen.getByText("aaaaaaaaaa").closest("a")).toBeNull();
});

it.each([
  ["fragment", { link: "https://github.com/team/two/pull/4#issuecomment-1" }],
  ["query", { link: "https://github.com/team/two/pull/4?view=1" }],
  ["unrecognized change", { link: "https://example.org/changes/4" }],
  ["partial graph", {}],
  ["unrelated field", { notes: "https://github.com/team/two/pull/4" }],
] as const)("uses only unambiguous change links for stopped commits (%s)", (scenario, values) => {
  const rows = sample();
  const commit = "a".repeat(40);
  const current = { ...rows.runs[0]!, result: { summary: "Stopped", open_points: [{ commit }] } };
  current.info.state = current.graph.run!.state = "stopped";
  current.graph.nodes[0]!.evidence = { kind: "work", values: { link: "https://github.com/team/one/pull/3" } };
  const ui = () => <WorkflowPages {...props} page={{ run: current.info.work_item_id }}
    service={{ ...service(), data: { ...rows, current, recent: [] } }} />;
  const { rerender } = render(ui());
  const link = () => screen.getByText("aaaaaaaaaa").closest("a");
  expect(link()).toHaveAttribute("href", "https://github.com/team/one/commit/" + commit);
  if (scenario === "partial graph") current.graph.partial = true;
  else current.graph.nodes[2]!.evidence = { kind: "work", values };
  rerender(ui());
  expect(!!link()).toBe(scenario === "unrelated field");
  expect(button("Copy full commit ID")).toBeVisible();
});

it("shows a failed check report as text and labels work values from the matching outline", async () => {
  const { runs, people } = sample();
  const g = runs[3]!.graph;
  const check = g.nodes.find(n => n.kind === "check")!;
  const build = g.nodes.find(n => n.kind === "work")!;
  const v = { ...reviewedHarness.version, hash: g.contract.hash, number: g.contract.version };
  build.step = 3;
  build.evidence = { kind: "work", values: { evidence: "a".repeat(501), link: "https://example.org/change" } };
  check.outcome = "failed";
  if (check.evidence?.kind !== "check") throw new Error();
  check.evidence.report = "**failed**\n<hr>";
  const ui = () => <WorkflowGraph graph={g} people={people} version={v} />;
  const { rerender } = render(ui());
  await userEvent.click(button("Step list"));
  expect(screen.getByText("**failed** <hr>")).toHaveClass("whitespace-pre-wrap");
  expect(screen.getByText(/What is now proven/)).toBeVisible();
  expect(screen.getByText("Show full text").closest("details")).not.toHaveAttribute("open");
  expect(screen.getByText("https://example.org/change")).toHaveAttribute("href");
  check.evidence.report = undefined;
  check.evidence.reason = "no report";
  build.evidence.values.link = "https://user@example.org/review";
  rerender(ui());
  expect(screen.getByText("This check gave no report.")).toBeVisible();
  check.evidence.report = "  \n ";
  rerender(ui());
  expect(screen.getByText("This check gave no report.")).toBeVisible();
  expect(screen.getByText("https://user@example.org/review").closest("a")).toBeNull();
});

it("shows the recorded decision on the card, in the dialog and in the step list", async () => {
  const { runs, people, versions } = sample();
  const graph = runs[0]!.graph;
  const node = graph.nodes.at(-1)!;
  node.evidence = { kind: "decide", choice: "Plan again", at: runs[0]!.info.started_at };
  node.state = "done";
  node.outcome = "chosen";
  node.waits_for = undefined;
  render(<WorkflowGraph graph={graph} people={people} version={versions[0]} />);
  expect(screen.queryByText(/Continues with/)).toBeNull();
  await userEvent.click(button(/Decided: .*Plan again/));
  expect(within(screen.getByRole("dialog")).getByText(/Decided: .*Plan again/)).toBeVisible();
  await userEvent.keyboard("{Escape}");
  await userEvent.click(button("Step list"));
  expect(screen.queryByText(/Continues with/)).toBeNull();
  expect(screen.getByText(/Decided: .*Plan again/)).toBeVisible();
});

it("offers only eligible judges and check agents and flags a linked conflict at the judge", async () => {
  const { people } = sample();
  const runner = people[4]!;
  const agent = { ...people[2]!, name: "No values", supports: [], id: "agt_" + "6".repeat(26) };
  const command = { ...runner, capabilities: ["command:prove"], supports: ["commands", "expected_values", "check_reports"] };
  const noReport = { ...command, supports: ["expected_values", "commands"], name: "No report", id: "agt_" + "5".repeat(26) };
  const noValues = { ...command, supports: ["commands", "check_reports"], name: "No values", id: "agt_" + "4".repeat(26) };
  const actors = [...people.filter(p => p !== runner), agent, command, noReport, noValues];
  const link = new Map([["judge", command.id], ["check-prove", command.id]]);
  render(<ApproveForm people={actors} version={reviewedHarness.version} submit={vi.fn()} cancel={vi.fn()} prepared={link} />);
  const field = (name: string) => screen.getByRole("combobox", { name });
  const judge = field("judge");
  expect(judge).toHaveAccessibleDescription(/judge cannot run any/);
  expect(within(judge).queryByText(/No values|Review team|Workspace owner$|Project lead$/)).toBeNull();
  expect(within(judge).getByText(/No report/)).toBeVisible();
  expect(judge).toHaveValue(command.id);
  expect(within(judge).getByText(/Editor/)).toBeVisible();
  expect(within(field("reader")).queryByText(/No values/)).toBeNull();
  expect(within(field("builder")).queryByText(/No values/)).toBeNull();
  expect(within(field("Automated check (prove)")).queryByText(/No report|No values/)).toBeNull();
  expect(field("Automated check (prove)")).toHaveValue(command.id);
  await userEvent.selectOptions(judge, people[3]!.id);
  expect(judge).toHaveValue(people[3]!.id);
});

it("approves Guild’s four-agent team and separates actual check runners from work", async () => {
  const rows = sample();
  const v = { ...reviewedHarness.version, contract_id: rows.contracts[1]!.id };
  const [person, , work, breaker, runner, judge] = rows.people;
  const people = [person!, ...[work!, runner!, breaker!, judge!].map(p => ({
    ...p, ownerId: person!.id, supports: ["commands", "expected_values", ...(p === runner ? ["check_reports"] : [])],
    capabilities: p === runner ? v.outline.commands.map(c => "command:" + c)
      : p === work ? ["command:test", "command:safe", "command:deployed"] : ["command:validate"],
  }))];
  const roles = { planner: work!, builder: work!, merger: work!, challenger: runner!, reader: runner!,
    breaker: breaker!, tester: runner!, judge: judge!, approver: person! };
  const checks = Object.fromEntries(v.outline.commands.map(c => [c, runner!.id]));
  const prepared = new Map(Object.entries(roles).map(([role, p]) => [role, p.id]));
  for (const cmd of v.outline.commands) prepared.set("check-" + cmd, runner!.id);
  const submit = vi.fn();
  render(<ApproveForm people={people} version={v} submit={submit} cancel={vi.fn()} prepared={prepared} />);
  expect(screen.queryAllByRole("alert")).toHaveLength(0);
  const check = screen.getByRole("combobox", { name: "Automated check (test)" });
  await userEvent.selectOptions(check, work!.id);
  await userEvent.click(button("Approve version"));
  expect(submit).not.toHaveBeenCalled();
  expect(check).toHaveAttribute("aria-invalid", "true");
  await userEvent.selectOptions(check, runner!.id);
  await userEvent.click(button("Approve version"));
  expect(submit).toHaveBeenCalledExactlyOnceWith({ kind: "approve", id: v.contract_id, number: v.number,
    binding: { hash: v.hash, checks, roles: Object.fromEntries(Object.entries(roles).map(([role, { id, type }]) => [role, { id, type }])) } });
});

it("accepts a shared department for independent roles but rejects the same fixed reviewer", async () => {
  const { people, contracts } = sample();
  const [person, , worker, reviewer, runner, judge, , team] = people;
  const v = { ...reviewedHarness.version, contract_id: contracts[1]!.id };
  const actors = people.map(p => p !== runner ? p : { ...p, supports: ["commands", "expected_values", "check_reports"],
    capabilities: v.outline.commands.map(c => "command:" + c) });
  const roles = { planner: team!, builder: worker!, merger: worker!, challenger: reviewer!, reader: team!,
    breaker: team!, tester: reviewer!, judge: judge!, approver: person! };
  const prepared = new Map(Object.entries(roles).map(([role, p]) => [role, p.id]));
  for (const cmd of v.outline.commands) prepared.set("check-" + cmd, runner!.id);
  const submit = vi.fn();
  render(<ApproveForm people={actors} version={v} submit={submit} cancel={vi.fn()} prepared={prepared} />);
  await userEvent.click(button("Approve version"));
  expect(submit).toHaveBeenCalledOnce();
  const reader = screen.getByRole("combobox", { name: "reader" });
  const breaker = screen.getByRole("combobox", { name: "breaker" });
  for (const fixed of [reviewer!, person!]) {
    await userEvent.selectOptions(reader, fixed.id);
    await userEvent.selectOptions(breaker, fixed.id);
    await userEvent.click(button("Approve version"));
    expect(breaker).toHaveAccessibleDescription(/Cannot be the same person or agent/);
    expect(submit).toHaveBeenCalledOnce();
  }
});

it("accepts an eligible judge from an assignment link", () => {
  const { source, ui, page, roles } = preparedVersion();
  source.data.versions[1] = { ...reviewedHarness.version, contract_id: page.id };
  render(ui("judge." + roles.tester.id));
  expect(screen.getByRole("combobox", { name: /judge/i })).toHaveValue(roles.tester.id);
});

it("requires no special support for optional outputs, and splits yes/no questions in either script", () => {
  const { versions, people } = sample();
  const v = versions[0]!;
  v.outline.steps.find(s => s.gives?.length)!.gives![0]!.required = false;
  v.outline.roles.find(r => r.name === "approver")!.person = false;
  const noValues = { ...people[2]!, supports: [] };
  const { unmount } = render(<ApproveForm version={v} people={[noValues]} submit={vi.fn()} cancel={vi.fn()} />);
  expect(within(screen.getByRole("combobox", { name: "writer" })).getByText(/Writer/)).toBeInTheDocument();
  expect(screen.getByRole("combobox", { name: "approver" })).toBeDisabled();
  unmount();
  v.outline.needs = ["Ready? Details", "Ready？ Details", "No question"].map((about, i) =>
    ({ about, name: String(i), type: "yes_no", required: true }));
  render(<StartForm version={v} submit={vi.fn()} cancel={vi.fn()} />);
  for (const label of ["Ready?", "Ready？"]) {
    const select = screen.getByRole("combobox", { name: label });
    expect(select).toHaveAccessibleDescription("Details");
    expect(select).toHaveValue("");
  }
  expect(screen.getByRole("combobox", { name: "No question" })).toHaveValue("");
});

it("counts linked template versions independently and publishes once on the same workflow", async () => {
  const rows = sample();
  const c = rows.contracts[1]!;
  const v = { ...harness.version, contract_id: c.id };
  const data = { ...rows, versions: [v], recent: [], library: [harness, reviewedHarness] };
  const open = vi.fn();
  const source = { ...service(), data, change: vi.fn().mockResolvedValue(2) };
  const ui = (page = {}) => <WorkflowPages {...props} open={open} page={page}
    access={{ manage: true, write: true }} service={source} />;
  const { rerender } = render(ui());
  const earlier = screen.getByText("Earlier versions").closest("details")!;
  expect(earlier).not.toHaveAttribute("open");
  expect(within(earlier).getByText("Version 1")).toBeInTheDocument();
  expect(screen.getByText("Version 2")).toBeVisible();
  rerender(ui({ builtin: reviewedHarness.key }));
  expect(screen.getByText(/Version 2 · From a template/)).toBeVisible();
  await userEvent.click(button("Step list"));
  expect(screen.getAllByText(/Outline step .* · Version 2/)).toHaveLength(14);
  rerender(ui({ id: c.id, version: 1 }));
  await userEvent.click(button("Add template version 2"));
  await userEvent.click(within(screen.getByRole("dialog")).getByRole("button", { name: "Add template version 2" }));
  expect(source.change).toHaveBeenCalledWith({ kind: "publish", id: c.id, built_in: reviewedHarness.key });
  expect(open).toHaveBeenCalledWith({ id: c.id, version: 2 });
  data.versions.push({ ...reviewedHarness.version, number: 2, contract_id: c.id });
  rerender(ui({ id: c.id, version: 1 }));
  expect(screen.queryByText("Add template version 2")).toBeNull();
  data.versions = [{ ...reviewedHarness.version, contract_id: c.id }];
  rerender(ui({ id: c.id, version: 1 }));
  expect(screen.getByText(/Version 1 · Template version 2/)).toBeVisible();
});

it.each(["submitted", "refused", "built"])("checks the build state of a matching upgrade (%s)", state => {
  const rows = sample();
  const c = { ...rows.contracts[1]!, approved_version: 1, newest_version: 2 };
  const first = { ...harness.version, contract_id: c.id, approval: { ...rows.versions[0]!.approval!, hash: harness.version.hash } };
  const second = { ...reviewedHarness.version, contract_id: c.id, number: 2, state };
  const data = { ...rows, contracts: [c], versions: [first, second], recent: [], library: [harness, reviewedHarness] };
  render(<WorkflowPages {...props} page={{ id: c.id }} access={{ write: true, manage: true }} service={{ ...service(), data }} />);
  expect(!!screen.queryByRole("button", { name: "Add template version 2" })).toBe(state !== "built");
});

it("closes start when the reviewed profile disappears from a complete library", async () => {
  const rows = sample();
  const c = { ...rows.contracts[1]!, approved_version: 1 };
  const v = { ...reviewedHarness.version, contract_id: c.id, approval: { ...rows.versions[0]!.approval!, hash: reviewedHarness.version.hash } };
  const data = { ...rows, contracts: [c], versions: [v], recent: [], library: [harness, reviewedHarness] };
  const ui = (library?: WorkflowService["library"]) => <WorkflowPages {...props} page={{ id: c.id }}
    access={{ write: true, manage: true }} service={{ ...service(), data, library }} />;
  const { rerender } = render(ui());
  await userEvent.click(button("Start workflow"));
  data.library = [];
  rerender(ui({ loading: false, error: "error", retry: vi.fn() }));
  expect(screen.getByRole("dialog")).toBeVisible();
  data.library = [writing];
  rerender(ui());
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(screen.queryByRole("button", { name: "Start workflow" })).toBeNull();
  expect(screen.getByText(/Reviewed workflows are unavailable/)).toBeVisible();
});

it("names both versions without assuming the latest one is ready for approval", () => {
  const rows = sample();
  const c = { ...rows.contracts[1]!, approved_version: 1, newest_version: 2 };
  const v = { ...harness.version, contract_id: c.id, approval: { ...rows.versions[0]!.approval!, hash: harness.version.hash } };
  const data = { ...rows, contracts: [c], versions: [v], recent: [], library: [harness, reviewedHarness] };
  render(<WorkflowPages {...props} service={{ ...service(), data }} />);
  expect(button(/Version 1 approved · Latest version 2/)).toHaveTextContent("Template version 1 · Version 1");
});

it("uses only the run’s own checks after a different version is approved", () => {
  const rows = sample();
  const current = rows.runs[5]!;
  const c = { ...rows.contracts[1]!, approved_version: 2, newest_version: 2 };
  const v = { ...reviewedHarness.version, number: 2, contract_id: c.id, approval: {
    ...rows.versions[0]!.approval!, hash: reviewedHarness.version.hash, checks: { test: rows.people[2]!.id },
  } };
  const data = { ...rows, contracts: [c], versions: [v], current, recent: [{ ...current.info, title: current.title }] };
  const ui = (page = {}) => <WorkflowPages {...props} page={page} service={{ ...service(), data }} />;
  const { rerender } = render(ui());
  expect(button(/Version 2 approved/)).toHaveTextContent(/Checks by .*Writer/);
  expect(button(/Waiting for merge approval/)).not.toHaveTextContent(/Checks by/);
  rerender(ui({ run: current.info.work_item_id }));
  expect(screen.getByText(/Checks by/)).toHaveTextContent(/Checks by .*Test runner.*Version 1/);
  for (const step of current.graph.nodes) if (step.kind === "check") step.who = undefined;
  rerender(ui({ run: current.info.work_item_id }));
  expect(screen.getByText(/Checks by/)).toHaveTextContent(/Checks by .*Test runner.*Version 1/);
  current.graph.nodes = current.graph.nodes.filter(n => n.kind !== "check");
  rerender(ui({ run: current.info.work_item_id }));
  expect(screen.queryByText(/Checks by/)).toBeNull();
});

it("keeps a contract 1.1.0 library and stopped run readable without the newer fields", () => {
  const rows = sample();
  const current = rows.runs[0]!;
  current.graph.run!.state = current.info.state = "stopped";
  const data = { ...rows, current, library: [builtIn.parse(harness)], recent: [] };
  const ui = (page = {}) => <WorkflowPages {...props} service={{ ...service(), data }} page={page} />;
  const { rerender } = render(ui());
  expect(screen.queryByText("Earlier versions")).toBeNull();
  rerender(ui({ builtin: harness.key }));
  expect(screen.getByText(/Version 1 · From a template/)).toBeVisible();
  rerender(ui({ run: current.info.work_item_id }));
  expect(screen.getByText(/without a result/)).toBeVisible();
  expect(screen.queryByText("Open points")).toBeNull();
});

it("leaves unlinked, cyclic and missing template links alone", () => {
  const library = [harness, { ...reviewedHarness, replaces: "missing" },
    { ...writing, key: "a", replaces: "b" }, { ...writing, key: "b", replaces: "a" }];
  expect(templateChains(library).map(rows => rows.length)).toEqual([1, 1, 1, 1]);
});

it("distinguishes copies by their approved check agents and the shortest distinct ID suffix", () => {
  const rows = sample();
  const c = rows.contracts[0]!, v = rows.versions[0]!;
  v.approval!.checks = { a: rows.people[2]!.id, b: rows.people[3]!.id, c: rows.people[4]!.id };
  const other = { ...c, id: c.id.slice(0, -5) + "10001" };
  const data = { ...rows, contracts: [c, other], versions: [v, { ...v, contract_id: other.id }], recent: [] };
  const { rerender } = render(<WorkflowPages {...props} service={{ ...service(), data }} />);
  expect(button(/Writer.*Editor.*and 1 more.*00001/)).toBeVisible();
  expect(button(/Writer.*Editor.*and 1 more.*10001/)).toBeVisible();
  rerender(<WorkflowPages {...props} page={{ id: c.id }} access={{ write: true, manage: true }} service={{ ...service(), data }} />);
  fireEvent.click(button("Start workflow"));
  expect(screen.getByRole("dialog")).toHaveAccessibleDescription(/Writer.*Editor.*00001/);
});

it.each(["zh-CN", "zh-TW"])("tells a copy from a template when only the shown name in %s is the same", async language => {
  const c = sample().contracts[0]!;
  const original = { ...c, id: c.id.slice(0, -4) + "0001", name: "Write a text" };
  const data = (name: string) => ({ contracts: [original, { ...c, id: c.id.slice(0, -4) + "0002", name }], versions: [], library: [], people: [], recent: [] });
  await appI18n.changeLanguage(language);
  try {
    const same = data(words("Write a text"));
    expect(same.contracts[1]!.name).not.toBe("Write a text");
    expect(same.contracts.map(x => copyId(same, x))).toEqual(["0001", "0002"]);
    const different = data("Reading room guide");
    expect(different.contracts.map(x => copyId(different, x))).toEqual(["", ""]);
  } finally { await appI18n.changeLanguage("en"); }
});

it("distinguishes different original names on runs of the same later outline", () => {
  const rows = sample();
  const current = rows.runs[0]!;
  const c = { ...rows.contracts[0]!, name: "North" };
  const other = { ...c, name: "South", id: c.id.slice(0, -5) + "10001" };
  const data = { ...rows, current, contracts: [c, other], recent: [] };
  const ui = () => <WorkflowPages {...props} page={{ run: current.info.work_item_id }} service={{ ...service(), data }} />;
  const { rerender } = render(ui());
  const heading = () => screen.getByRole("heading", { name: current.title }).nextElementSibling;
  expect(heading()).toHaveTextContent("00001");
  current.info.contract_id = current.graph.contract.id = other.id;
  rerender(ui());
  expect(heading()).toHaveTextContent("10001");
});

it("keeps the copy ID on runs that show a later name", () => {
  const c = sample().contracts[0]!;
  const contracts = ["0001", "0002"].map(end => ({ ...c, id: c.id.slice(0, -4) + end, name: "Guide" }));
  const data = { contracts, versions: [], library: [], people: [], recent: [] };
  expect(contracts.map(x => copyId(data, { id: x.id, name: "Reading room guide" }))).toEqual(["0001", "0002"]);
});
