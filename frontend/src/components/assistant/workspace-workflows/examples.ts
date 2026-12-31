// Replace these example responses together. No request leaves the browser.
import { builtIn, contract, entry, graph, run, verification, version,
  type Candidate, type Graph, type Outline, type Step, type Version } from "@/schemas/workspace-contracts";

const id = (prefix: string, n: number) => prefix + "_" + String(n).padStart(26, "0");
const at = "2026-12-22T10:00:00Z";
const member = { type: "member" as const, id: id("mem", 1) };
const agent = (n: number) => ({ type: "agent" as const, id: id("agt", n) });
const system = { type: "system" };
const digest = "ab".repeat(32);
const commit = "0123456789abcdef0123456789abcdef01234567";

const people: Candidate[] = [
  { ...member, name: "Workspace owner", eligible: true },
  { type: "member", id: id("mem", 2), name: "Project lead", eligible: true },
  { ...agent(1), name: "Writer", owner: "Workspace owner", ownerId: member.id, eligible: true },
  { ...agent(2), name: "Editor", owner: "Project lead", ownerId: id("mem", 2), eligible: true },
  { ...agent(3), name: "Test runner", owner: "Project lead", ownerId: id("mem", 2), eligible: true,
    supports: ["commands"], capabilities: ["command:test"] },
  { ...agent(4), name: "Builder", owner: "Workspace owner", ownerId: member.id, eligible: true },
  { type: "member", id: id("mem", 3), name: "Second reader", eligible: true },
  { type: "department", id: id("dep", 1), name: "Review team", eligible: true },
];

function outline(code: boolean): Outline {
  const maker = code ? "builder" : "writer";
  const output = code ? "commit" : "draft";
  const plan: Outline = {
    name: code ? "Code change" : "Write a text",
    needs: code ? [
      { name: "repository", type: "url", required: true, about: "Repository address" },
      { name: "base", type: "commit", required: true, about: "Starting commit" },
      { name: "change", type: "text", required: true, about: "What should change?" },
    ] : [
      { name: "topic", type: "text", required: true, about: "What should the text cover?" },
      { name: "audience", type: "choice", choices: ["Everyone", "Team members"], required: true, about: "Who will read it?" },
      { name: "words", type: "number", required: false, about: "Target word count" },
      { name: "summary", type: "yes_no", required: false, about: "Include a short summary?" },
    ],
    roles: [
      { name: maker, about: code ? "Make and revise the change" : "Write and revise the text" },
      { name: "reviewer", about: "Review each new version", never: [maker], apart: "owners" },
      ...(code ? [{ name: "second_reviewer", about: "Review each new version", never: [maker, "reviewer"], apart: "owners" }] : []),
      { name: "approver", about: "Make the final decision", person: true },
    ],
    limits: { steps: code ? 20 : 8, at_once: code ? 3 : 1, days: 7 },
    commands: code ? ["test"] : [],
    steps: [
      ...(code ? [{ number: 1, kind: "work", name: "Plan", role: maker }] : []),
      { number: 2, kind: "work", name: code ? "Make the change" : "Write a draft", role: maker,
        gives: [{ name: output, type: "text", required: true }] },
      ...(code ? [{ number: 3, kind: "check", name: "Run tests", run: "test" }] : []),
      { number: 4, kind: "review", name: code ? "First review" : "Review the draft", role: "reviewer" },
      ...(code ? [{ number: 5, kind: "review", name: "Second review", role: "second_reviewer" }] : []),
      { number: 6, kind: "work", name: code ? "Repair the change" : "Revise the draft", role: maker },
      { number: 7, kind: "decide", name: "Decide", role: "approver", options: ["Approve", "Stop"] },
      ...(code ? [{ number: 8, kind: "work", name: "Merge", role: maker }] : []),
      { number: 9, kind: "decide", name: "Ask for help", role: "approver", options: ["Stop"] },
    ],
    states: [
      ...(code ? [{ number: 1, name: "Planning", steps: [1], next: [{ to: 2 }] }] : []),
      { number: 2, name: code ? "Making the change" : "Drafting", steps: [2], next: [{ to: 3 }] },
      { number: 3, name: "Review", steps: code ? [3, 4, 5] : [4], next: [
        { to: 5, when: "If approved" }, { to: 4, when: "If changes are requested" }, { to: 7, when: "At the revision limit" },
      ] },
      { number: 4, name: "Revision", steps: [6], next: [{ to: 3 }] },
      { number: 5, name: "Decision", steps: [7], next: [{ to: code ? 6 : 8, when: "If approved" }, { to: 9, when: "If declined" }] },
      ...(code ? [{ number: 6, name: "Merging", steps: [8], next: [{ to: 8 }] }] : []),
      { number: 7, name: "Ask for help", steps: [9], next: [{ to: 9 }] },
      { number: 8, name: "Done", steps: [], next: [] }, { number: 9, name: "Stopped", steps: [], next: [] },
    ],
  };
  const stepNumbers = plan.steps.map(step => step.number);
  const stateNumbers = plan.states.map(state => state.number);
  plan.steps.forEach((step, i) => { step.number = i + 1; });
  plan.states.forEach((state, i) => {
    state.number = i + 1;
    state.steps = state.steps.map(n => stepNumbers.indexOf(n) + 1);
    state.next.forEach(edge => { edge.to = stateNumbers.indexOf(edge.to) + 1; });
  });
  return plan;
}

function example(o: Outline, hash: string, repair: boolean): Version["examples"][number] {
  const code = !!o.commands.length;
  const example = repair ? "changes_once" : "all_good";
  const nodes: Step[] = [];
  const edges: Graph["edges"] = [];
  const review = code ? 2 : 1;
  const waves = o.states.slice(0, review + 1).map(s => s.steps);
  if (repair) waves.push(o.states[review + 1]!.steps, waves.at(-1)!);
  waves.push(o.states[review + 2]!.steps);
  if (code) waves.push(o.states[review + 3]!.steps);
  let previous: Step[] = [];
  waves.forEach((numbers, wave) => {
    const current = numbers.map(number => {
      const step = o.steps.find(s => s.number === number)!;
      const ordered_in = o.states.find(s => s.steps.includes(number))!.number;
      const row = { ...step, number: nodes.length + 1, id: "n" + nodes.length, wave, ordered_in, state: "planned" };
      nodes.push(row);
      for (const before of previous) edges.push({ from: before.id, to: row.id, kind: "after" });
      return row;
    });
    previous = current;
  });
  const needs = code ? { repository: "https://example.org/project", base: commit, change: "Update the search page" }
    : { topic: "A guide to the reading room", audience: "Everyone" };
  return { example, needs, graph: { contract: { version: 1, hash, name: o.name }, example, partial: false, nodes, edges } };
}

function built(code: boolean) {
  const hash = code ? "cd".repeat(32) : digest;
  const plan = outline(code);
  const promises = code ? [
    "Tests must pass on the latest change before it can be merged.",
    "Two independent reviews must approve that same change.",
    "A person must approve the change before it can be merged.",
  ] : [
    "Each new draft gets a fresh review.",
    "The writer cannot review their own draft.",
    "Only the draft approved by a person can be the final text.",
  ];
  return builtIn.parse({ key: code ? "code_change" : "write_text", name: plan.name, version: {
    number: 1, hash, state: "built", outline: plan, proven: true,
    build: { source_sha256: hash, module_sha256: "ef".repeat(32), compiler: "1", verus: "2", library: "3",
      built_by: system, built_at: at },
    promises: promises.map((text, index) => ({ text, id: "promise_" + index, proven: true })),
    examples: [example(plan, hash, false), example(plan, hash, true)], published_by: system, published_at: at,
  } });
}

function sampleRun(v: Version, index: number, state: string, title: string) {
  const work_item_id = id("wrk", index);
  const code = !!v.outline.commands.length;
  const repair = index === 1;
  const plan = v.examples[repair ? 1 : 0]!.graph;
  const head = { number: 3, hash: digest };
  const nodes = plan.nodes.map((row, i): Step => {
    const who = row.kind === "decide" ? member : row.role === "second_reviewer" ?
      { type: "member", id: id("mem", 3) } : agent(row.kind === "review" ? 2 : row.kind === "check" ? 3 : code ? 4 : 1);
    const step = { ...row, who, work_item_id: id("wrk", index * 100 + i), key: "EX-" + (index * 100 + i) };
    if (i === plan.nodes.length - 1 && state === "running")
      return { ...step, state: "waiting", waits_for: "decision", ask_id: id("ask", index) };
    if (state === "failed" || state === "canceled") {
      if (i > 0) return { ...row, state: "planned" };
      return { ...step, state, ended_at: at };
    }
    const stale = repair && i < 2;
    const common = { ...step, state: stale ? "stale" : "done", ended_at: at, replaced_by: stale ? "n" + (i + 2) : undefined };
    if (row.kind === "review") return { ...common, outcome: stale ? "changes" : "approved", subject: code ? { of: "n1", commit } : { of: "n" + (i - 1), digest },
      evidence: { kind: "review", approved: !stale, findings: stale ? "Add the opening hours." : "The details are clear.", cut: false, by: who } };
    if (row.kind === "check") return { ...common, outcome: "passed", subject: { of: "n1", commit }, evidence: { kind: "check", command: "test",
      exit_code: 0, duration_ms: 100, output_sha256: digest, commit, passed: true, by: who } };
    if (row.kind === "decide") return { ...common, outcome: "chosen", evidence: { kind: "decide", choice: "Approve", by: who, at } };
    return { ...common, outcome: "done", evidence: { kind: "work", by: who, values: code ? { commit } :
      { draft: stale ? "Welcome to the reading room." : "The reading room is open every day from nine to five." } } };
  });
  const info = run.parse({ work_item_id, contract_id: v.contract_id, version: v.number, hash: v.hash, state, head,
    steps: { ordered: nodes.filter(n => n.state !== "planned").length, open: state === "running" ? 1 : 0, limit: v.outline.limits.steps },
    started_by: member, started_at: at, ended_at: state === "running" ? undefined : at });
  const history = ["started", "event", "turn"].map((kind, i) => entry.parse({
    number: i + 1, prev: digest, contract: v.hash, kind, at, body_sha256: digest, hash: digest,
    ...(i === 1 ? {} : { body: i === 0 ? null : { action: "again" } }),
  }));
  return { info, title, graph: graph.parse({ contract: { ...plan.contract, id: v.contract_id },
    run: { work_item_id, state, head: head.number }, partial: false, nodes, edges: plan.edges }),
    history, verification: verification.parse({ ok: !repair, head, entries: [
      { number: 1, result: "follows" }, { number: 2, result: "erased" },
      repair ? { number: 3, result: "differs", problem: "Hash differs" } : { number: 3, result: "follows" },
    ] }) };
}

export function workflowExamples(workspace_id: string) {
  const library = [built(false), built(true)];
  const contracts = library.map((b, i) => contract.parse({ id: id("ctr", i + 1), workspace_id, revision: 2, name: b.name,
    state: "active", built_in: b.key, newest_version: 1, approved_version: i ? undefined : 1,
    created_by: member, created_at: at, updated_at: at }));
  const versions = library.map((b, i) => version.parse({ ...b.version, contract_id: contracts[i]!.id,
    approval: i ? undefined : { hash: b.version.hash, roles: { writer: agent(1), reviewer: agent(2), approver: member },
      checks: {}, approved_by: member.id, approved_at: at, revision: 2 } }));
  const refused = contract.parse({ ...contracts[0], id: id("ctr", 3), name: "Prepare a brief", built_in: undefined, approved_version: undefined });
  const rejected = version.parse({ ...versions[0], contract_id: refused.id, hash: "ae".repeat(32), state: "refused",
    outline: { ...versions[0]!.outline, name: refused.name }, approval: undefined, build: undefined, examples: [],
    promises: [], proven: false, problems: [{ file: "outline", line: 8, column: 2, text: "Missing step" }] });
  return { library, people, contracts: [...contracts, refused], versions: [...versions, rejected], runs: [
    sampleRun(versions[0]!, 1, "running", "Reading room guide"),
    sampleRun(versions[0]!, 2, "failed", "Welcome note"),
    sampleRun(versions[0]!, 3, "canceled", "Project update"),
    sampleRun(versions[1]!, 4, "done", "Search page"),
  ] };
}
