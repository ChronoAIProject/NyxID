// Wire fixtures shared by component, request and browser tests.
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
  { ...agent(1), supports: ["expected_values"], name: "Writer", owner: "Workspace owner", ownerId: member.id, eligible: true },
  { ...agent(2), supports: ["expected_values"], name: "Editor", owner: "Project lead", ownerId: id("mem", 2), eligible: true },
  { ...agent(3), name: "Test runner", owner: "Project lead", ownerId: id("mem", 2), eligible: true,
    supports: ["commands", "expected_values"], capabilities: ["command:test", "command:safe", "command:deployed"] },
  { ...agent(4), supports: ["expected_values"], name: "Builder", owner: "Workspace owner", ownerId: member.id, eligible: true },
  { type: "member", id: id("mem", 3), name: "Second reader", eligible: true },
  { type: "department", id: id("dep", 1), name: "Review team", eligible: true },
];

function outline(code: boolean): Outline {
  const maker = code ? "builder" : "writer";
  const output = code ? "commit" : "draft";
  const plan: Outline = {
    name: code ? "Chrono Harness Engineering" : "Write a text",
    needs: code ? [
      { name: "repository", type: "url", required: true, about: "Repository address" },
      { name: "base", type: "commit", required: true, about: "Starting commit" },
      { name: "ask_before_merge", type: "yes_no", required: false, about: "Ask before every merge?" },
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
      ...(code ? [
        { name: "planner", about: "Define the goal and plan the checks" },
        { name: "merger", about: "Merge the reviewed change" },
        { name: "tester", about: "Try the change on the test system", never: [maker], apart: "owners" },
      ] : []),
    ],
    limits: { steps: code ? 40 : 8, at_once: code ? 4 : 1, days: 7 },
    commands: code ? ["test", "safe", "deployed"] : [],
    steps: [
      ...(code ? [{ number: 1, kind: "work", name: "Plan", role: "planner" }] : []),
      { number: 2, kind: "work", name: code ? "Build" : "Write a draft", role: maker,
        gives: [{ name: output, type: "text", required: true }] },
      ...(code ? [{ number: 3, kind: "check", name: "Run tests", run: "test" },
        { number: 10, kind: "check", name: "Safe to merge alone?", run: "safe" }] : []),
      { number: 4, kind: "review", name: code ? "First review" : "Review the draft", role: "reviewer" },
      ...(code ? [{ number: 5, kind: "review", name: "Second review", role: "second_reviewer" }] : []),
      { number: 6, kind: "work", name: code ? "Repair" : "Revise the draft", role: maker },
      { number: 7, kind: "decide", name: code ? "Merge this change?" : "Decide", role: "approver",
        options: [code ? "Merge" : "Approve", "Stop"], release: code ? "Merge" : "Approve" },
      ...(code ? [
        { number: 8, kind: "work", name: "Merge", role: "merger" },
        { number: 11, kind: "check", name: "Check where it runs", run: "deployed" },
        { number: 12, kind: "review", name: "Try it", role: "tester" },
      ] : []),
      { number: 9, kind: "decide", name: "Ask what to do", role: "approver", options: ["Stop", "Ask for help"] },
    ],
    states: [
      ...(code ? [{ number: 1, name: "Planning", steps: [1], next: [{ to: 2 }] }] : []),
      { number: 2, name: code ? "Making the change" : "Drafting", steps: [2], next: [{ to: 3 }] },
      { number: 3, name: "Review", steps: code ? [3, 10, 4, 5] : [4], next: [
        ...(code ? [{ to: 5, when: "If a person is needed or requested" }, { to: 6, when: "If safe to merge automatically" }]
          : [{ to: 5, when: "If approved" }]), { to: 4, when: "If changes are requested" }, { to: 7, when: "At the revision limit" },
      ] },
      { number: 4, name: "Revision", steps: [6], next: [{ to: 3 }] },
      { number: 5, name: "Decision", steps: [7], next: [{ to: code ? 6 : 8, when: "If approved" }, { to: 9, when: "If declined" }] },
      ...(code ? [
        { number: 6, name: "Merging", steps: [8], next: [{ to: 10 }] },
        { number: 10, name: "Confirming", steps: [11, 12], next: [
          { to: 8, when: "If both pass" }, { to: 4, when: "If either fails" }, { to: 7, when: "At the revision limit" },
        ] },
      ] : []),
      { number: 7, name: "Ask what to do", steps: [9], next: [{ to: 9 }] },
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

function example(o: Outline, hash: string, repair: boolean, path: "usual" | "question" | "after" = "usual"): Version["examples"][number] {
  const code = !!o.commands.length;
  const example = repair ? "changes_once" : "all_good";
  const nodes: Step[] = [];
  const edges: Graph["edges"] = [];
  const review = code ? 2 : 1;
  const waves = o.states.slice(0, review + 1).map(s => s.steps);
  if (repair) waves.push(o.states[review + 1]!.steps, waves.at(-1)!);
  if (!code || path === "question") waves.push(o.states[review + 2]!.steps);
  else {
    const merge = o.states[5]!.steps;
    const confirm = o.states[6]!.steps;
    waves.push(merge, confirm);
    if (path === "after") waves.push(o.states[3]!.steps, o.states[2]!.steps, merge, confirm);
  }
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
    "Each merge needs a person’s approval unless the safety check passes and approval was not requested.",
    "The final checks and review must pass on the merged result.",
  ] : [
    "Each new draft gets a fresh review.",
    "The writer cannot review their own draft.",
    "Only the draft approved by a person can be the final text.",
  ];
  return builtIn.parse({ key: code ? "chrono-harness-engineering" : "write_text", name: plan.name, version: {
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
  const repair = index === 1 || index === 5;
  const plan = index === 6 || index === 7
    ? example(v.outline, v.hash, false, index === 6 ? "question" : "after").graph
    : v.examples[repair ? 1 : 0]!.graph;
  const redo = plan.nodes.findIndex(node => node.name === "Repair");
  const afterMerge = index === 7;
  const head = { number: 3, hash: digest };
  const nodes = plan.nodes.map((row, i): Step => {
    const who = row.kind === "decide" ? member : row.role === "second_reviewer" ?
      { type: "member", id: id("mem", 3) } : agent(row.kind === "review" ? 2 : row.kind === "check" ? 3 : code && row.role !== "planner" ? 4 : 1);
    const step = { ...row, who, work_item_id: id("wrk", index * 100 + i), key: "EX-" + (index * 100 + i) };
    if (i === plan.nodes.length - 1 && state === "running")
      return { ...step, state: "waiting", waits_for: "decision", ask_id: id("ask", index) };
    if (state === "failed" || state === "canceled") {
      if (i > 0) return { ...row, state: "planned" };
      return { ...step, state, ended_at: at };
    }
    const stale = code ? redo > 0 && i > 0 && i < redo : repair && i < 2;
    const replacement = plan.nodes.find((n, j) => j > i && (n.name === row.name || (row.kind === "work" && n.name === "Repair")));
    const common = { ...step, state: stale ? "stale" : "done", ended_at: at, replaced_by: stale ? replacement?.id : undefined };
    const second = redo > 0 && i >= redo;
    const source = plan.nodes.slice(0, i).reverse().find(n => n.kind === "work");
    const result = source?.name === "Merge";
    const change = (second ? "2" : "0") + commit.slice(1);
    const revision = result ? (second ? "3" : "1") + commit.slice(1) : change;
    const subject = code && source ? { of: source.id, commit: revision } : { of: "n" + (i - 1), digest };
    if (row.kind === "review") {
      const changes = stale && (!code || (!afterMerge && row.name === "First review"));
      return { ...common, outcome: changes ? "changes" : "approved", subject,
        evidence: { kind: "review", approved: !changes, findings: changes ? code ? "Add a test." : "Add the opening hours." : "The details are clear.", cut: false, by: who } };
    }
    if (row.kind === "check") {
      const command = v.outline.steps.find(s => s.name === row.name)!.run!;
      const passed = !(command === "safe" && index === 6) && !(command === "deployed" && stale);
      return { ...common, outcome: passed ? "passed" : "failed", subject, evidence: { kind: "check", command,
        exit_code: passed ? 0 : 1, duration_ms: 100, output_sha256: digest, commit: revision, passed, by: who } };
    }
    if (row.kind === "decide") return { ...common, outcome: "chosen", evidence: { kind: "decide", choice: code ? "Merge" : "Approve", by: who, at } };
    const values = row.name === "Plan" ? { plan: "Update search and test it." } : code ?
      { commit: row.name === "Merge" ? (second ? "3" : "1") + commit.slice(1) : change } :
      { draft: stale ? "Welcome to the reading room." : "The reading room is open every day from nine to five." };
    return { ...common, outcome: "done", evidence: { kind: "work", by: who, values } };
  });
  const info = run.parse({ work_item_id, contract_id: v.contract_id, version: v.number, hash: v.hash, state, head,
    steps: { ordered: nodes.filter(n => n.state !== "planned").length, open: state === "running" ? 1 : 0, limit: v.outline.limits.steps },
    started_by: member, started_at: at, ended_at: state === "running" ? undefined : at });
  const history = ["started", "event", "turn"].map((kind, i) => entry.parse({
    number: i + 1, prev: digest, contract: v.hash, kind, at, body_sha256: digest, hash: digest,
    ...(i === 1 ? { erased: true } : { body: i === 0 ? { version: 1, module_sha256: v.build?.module_sha256, approval: v.approval, needs: "AQ==",
      engine: { release: "1", runtime: "1", metering: "1", profile: "default", abi: "1" }, limits: {}, format: 1 } :
      { state: "AQ==", orders: "AQ==", fuel: 1 } }),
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
  return { library: [...library].reverse(), people, contracts: [...contracts, refused], versions: [...versions, rejected], runs: [
    sampleRun(versions[0]!, 1, "running", "Reading room guide"),
    sampleRun(versions[0]!, 2, "failed", "Welcome note"),
    sampleRun(versions[0]!, 3, "canceled", "Project update"),
    sampleRun(versions[1]!, 4, "done", "Search page"),
    sampleRun(versions[1]!, 5, "done", "Repair before merge"),
    sampleRun(versions[1]!, 6, "running", "Waiting for merge approval"),
    sampleRun(versions[1]!, 7, "done", "Repair on the test system"),
  ] };
}

// Model the live run at order 6 of the published all_good example.
export function waitingHarness(data: ReturnType<typeof workflowExamples>, builtin: ReturnType<typeof built>) {
  const c = data.contracts[1]!;
  const v = { ...builtin.version, contract_id: c.id };
  data.library[0] = builtin;
  data.versions[1] = v;
  const run = data.runs[5]!;
  const sample = v.examples[0]!.graph;
  const selected = sample.nodes.filter(n => n.number <= 6);
  const nodes = selected.map((n): Step => {
    if (n.kind === "start") return { ...n, state: "done" };
    const who = n.number === 5 ? { type: "member" as const, id: id("mem", 3) } :
      n.kind === "decide" ? member : agent([0, 1, 4, 3, 2][n.number]!);
    const step = { ...n, who, work_item_id: id("wrk", 600 + n.number), key: "EX-" + (600 + n.number) };
    return n.kind === "decide"
      ? { ...step, state: "waiting", waits_for: "person", ask_id: id("ask", 6), outcome: undefined }
      : { ...step, state: "done" };
  });
  run.info.hash = v.hash;
  run.info.steps = { ordered: 6, open: 1, limit: v.outline.limits.steps };
  run.graph = { ...run.graph, contract: { ...sample.contract, id: c.id }, nodes,
    edges: sample.edges.filter(e => selected.some(n => n.id === e.to)) };
  for (const entry of run.history) entry.contract = v.hash;
}
