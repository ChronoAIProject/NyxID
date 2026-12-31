import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, expect, it, vi } from "vitest";
import type { WorkflowService } from "@/hooks/use-workflows";
import { approved, graph, hasProof } from "@/schemas/workspace-contracts";
import { WorkflowPages } from "./index";
import { workflowExamples } from "./examples";
import { ApproveForm, StartForm } from "./forms";
import { WorkflowGraph } from "./graph";

const workspace = "wsp_00000000000000000000000000";
const sample = () => workflowExamples(workspace);
const read = { manage: false, write: false };
const props = { page: {}, open: vi.fn(), workspace, access: read };
const button = (name: RegExp | string) => screen.getByRole("button", { name });
const service = (): WorkflowService => ({ example: true, retry: vi.fn(), change: vi.fn(), verify: vi.fn() });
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
  expect(screen.getByText("No promises proven")).toBeVisible();
  expect(screen.getByText("Stated by the author")).toBeVisible();
  expect(screen.getByText("<img src=x>")).toBeVisible();
  expect(screen.queryByRole("img")).toBeNull();
  expect(screen.queryByText("Start workflow")).toBeNull();
  rerender(ui({ manage: false, write: true }));
  expect(button("Start workflow")).toBeVisible();
  expect(screen.queryByText("Change assignments")).toBeNull();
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
  expect(within(fields[4]!).getAllByRole("option")).toHaveLength(2);
  async function pick(i: number, name: string) {
    const field = fields[i]!;
    await user.selectOptions(field, within(field).getByText(new RegExp("^" + name)));
  }
  for (const [i, name] of ["Builder", "Writer", "Second reader", "Project lead", "Test runner"].entries()) await pick(i, name);
  await user.click(button("Approve version"));
  expect(submit).not.toHaveBeenCalled();
  expect(screen.getByText(/Choose someone independent/)).toBeVisible();
  await pick(1, "Editor");
  await user.click(button("Approve version"));
  expect(submit).toHaveBeenCalledWith(expect.objectContaining({ kind: "approve",
    binding: expect.objectContaining({ hash: v.hash, checks: { test: runner.id } }) }));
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
  fireEvent.change(url!, { target: { value: "https://example.org/path" } });
  for (const length of [40, 64]) {
    fireEvent.change(commit!, { target: { value: "a".repeat(length) } });
    await user.click(button("Start workflow"));
  }
  expect(submit).toHaveBeenCalledTimes(2);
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

it("distinguishes null from erased history and refuses verification for a changed head", async () => {
  const rows = sample();
  const current = rows.runs[0]!;
  const source = { ...service(), data: { ...rows, current, recent: [] }, verify: vi.fn()
    .mockResolvedValueOnce(current.verification).mockResolvedValueOnce({ ...current.verification, ok: true,
      head: { ...current.info.head, hash: "0".repeat(64) } }) };
  const page = { run: current.info.work_item_id };
  const ui = () => <WorkflowPages {...props} page={page} service={source} />;
  const { rerender } = render(ui());
  expect(screen.getAllByText(/Body erased/)).toHaveLength(1);
  expect(screen.getByText("null")).toBeInTheDocument();
  fireEvent.click(button("Verify"));
  expect(await screen.findByText("The history does not match.")).toBeVisible();
  fireEvent.click(button("Verify"));
  expect(await screen.findByText("The run changed. Verify it again.")).toBeVisible();
  current.graph.run!.head++;
  rerender(ui());
  expect(screen.getByRole("alert")).toHaveTextContent("Reload");
  expect(screen.queryByText("Verify")).toBeNull();
});
