import { expect, test, type Page } from "@playwright/test";
import { join } from "node:path";

const workspace = "wsp_00000000000000000000000000";
async function open(page: Page, theme: string, language = "en", target?: string, scenario?: "reviewed" | "published" | "text" | "choices" | "prepared") {
  if (!target) await page.route(/^https?:\/\/(?!localhost:)/, route => route.abort());
  if (!target) await page.route("**/api/v1/assistant/nyxagent/**", route => route.fulfill({ json: null }));
  if (!target) await page.addInitScript(({ theme, language }) => {
    localStorage.setItem("nyxid.language", language);
    localStorage.setItem("nyxid.theme", JSON.stringify({ state: { mode: theme, motion: "reduce" }, version: 2 }));
    globalThis.__nyxidAssistantHttpFaults = { nyxagentEnabled: true, nyxagentLive: true };
  }, { theme, language });
  const assignment = scenario === "prepared" ? "&contract=ctr_00000000000000000000000002&version=1&assign=" +
    ["planner.agt_1", "builder.agt_4", "reviewer.dep_1", "approver.mem_2", "merger.agt_4", "tester.agt_2",
      "check-test.agt_3", "check-safe.agt_3", "check-deployed.agt_3"].map(p => p.replace("_", "_" + "0".repeat(25))).join(",") : "";
  await page.goto(target ?? "/assistant/workspaces?mock=1&workflows=1&workspace=" + workspace + assignment, { waitUntil: "domcontentloaded" });
  await page.waitForFunction(() => window.__nyxApp?.authStore.getState().user && !!globalThis.__nyxidAssistantHttpMock);
  await page.evaluate(async ({ workspace, scenario }) => {
    const file = "/src/test/fixtures/workflows.ts";
    const { workflowExamples, waitingHarness } = await import(file) as typeof import("../src/test/fixtures/workflows");
    const data = workflowExamples(workspace);
    if (scenario === "published" || scenario === "prepared") {
      const source = "/src/test/fixtures/workflow-library.ts";
      waitingHarness(data, (await import(source)).harness);
    }
    const { contracts, library, versions, people, runs } = data;
    const decision = runs[0]!.graph.nodes.at(-1)!;
    const stopped = runs[3]!;
    if (scenario === "reviewed") {
      const source = "/src/test/fixtures/workflow-library.ts";
      const { harness, reviewedHarness } = await import(source) as typeof import("../src/test/fixtures/workflow-library");
      library.splice(0, 1, harness, reviewedHarness);
      const workflow = contracts[1]!;
      const runner = people[4]!;
      runner.supports = ["commands", "expected_values", "check_reports"];
      runner.capabilities = reviewedHarness.version.outline.commands.map(c => "command:" + c);
      workflow.approved_version = 1;
      versions[1] = { ...reviewedHarness.version, contract_id: workflow.id, approval: {
        ...versions[0]!.approval!, hash: reviewedHarness.version.hash, checks: { test: runner.id },
      } };
      const plan = reviewedHarness.version.outline.steps.find(s => s.number === 17)!;
      Object.assign(decision, { name: plan.name, options: plan.options, role: plan.role, ordered_in: 16, step: 17, subject: { of: "1" } });
      const active = runs[0]!;
      active.graph.nodes.unshift({ id: "failed", name: "Test", number: 24, wave: 1, kind: "check",
        state: "done", outcome: "failed", subject: { of: "1" } });
      for (const current of [stopped, active]) {
        current.graph.contract = { ...reviewedHarness.version.examples[0]!.graph.contract, id: workflow.id };
        current.info.contract_id = workflow.id;
        current.info.hash = current.graph.contract.hash;
      }
      stopped.info.state = stopped.graph.run!.state = "stopped";
      stopped.info.ended = { reason: "work_limit", limit: "depth", detail: "Review the remaining work." };
      stopped.graph.nodes[0]!.evidence = { kind: "work", values: { link: "https://github.com/sample/project/pull/2" } };
    }
    contracts[0]!.newest_version = 2;
    versions.push({ ...versions[0]!, number: 2, approval: undefined, examples: [] });
    let added = scenario === "prepared";
    const listing = (items: unknown[]) => Response.json({ items, as_of: "0000000000000000001" });
    const { authStore } = window.__nyxApp!;
    const user = authStore.getState().user!;
    const original = globalThis.__nyxidAssistantHttpMock!;
    const place = { id: workspace, name: "Publishing room", state: "active", role: "owner", entered: true,
      revision: 1, owner: { type: "person", id: user.id } };
    globalThis.__nyxidAssistantHttpMock = request => {
      const url = new URL(request.endpoint, location.origin);
      if (url.pathname.endsWith("/workspaces/events")) return new Response(new ReadableStream({
        start(controller) { controller.enqueue(new TextEncoder().encode("event: live\ndata: none\n\n")); },
      }), { headers: { "content-type": "text/event-stream" } });
      if (!url.pathname.endsWith("/workspaces")) return original(request);
      if (request.init.method === "POST") {
        const { action, workspace: target, key } = JSON.parse(String(request.init.body));
        const command = action.command;
        const contract = contracts[1]!;
        const version = versions[1]!;
        const invalid = () => Response.json({ error: "invalid_request" }, { status: 400 });
        if (target !== workspace || !key) return invalid();
        if (action.kind === "answer" && action.ask === decision.ask_id && action.text === "Approve") return Response.json({ ok: true });
        if (action.kind !== "workflow") return invalid();
        if (command.kind === "add") {
          if (command.built_in !== "chrono-harness-engineering") return invalid();
          added = true;
          return Response.json({ id: contract.id });
        }
        if (!added || command.id !== contract.id || command.number !== version.number) return invalid();
        if (command.kind === "approve") {
          const { binding } = command;
          if (binding.hash !== version.hash || version.outline.roles.some(r => !binding.roles[r.name]?.id) ||
              version.outline.commands.some(c => binding.checks[c] !== people[4]!.id)) return invalid();
          version.approval = { ...binding, revision: 3, approved_at: contract.created_at, approved_by: people[0]!.id };
          contract.approved_version = version.number;
        } else if (command.kind === "revoke") {
          delete version.approval;
          delete contract.approved_version;
        } else if (command.kind === "start") {
          if (!version.approval || command.needs.ask_before_merge !== true || command.needs.base !== "a".repeat(40) ||
              command.needs.repository !== "https://example.org/project" || command.needs.change !== "Improve search") return invalid();
          return Response.json({ id: runs[5]!.info.work_item_id });
        } else return invalid();
        contract.revision++;
        return Response.json({ ok: true });
      }
      const current = runs.find(r => r.info.work_item_id === url.searchParams.get("item"));
      const id = url.searchParams.get("contract");
      if (url.searchParams.get("item") === decision.work_item_id) {
        const start = "## Publish the reading room guide?\n\nThe revised guide includes weekend hours and directions to the accessible entrance.\n\n" +
          "| Check | Result |\n| --- | --- |\n| Opening hours | Verified |\n| Links | Passed |\n\n" +
          "> The new directions are clear. The guide is ready to publish.\n\n### Review notes\n\n" +
          "- The weekend schedule matches the notice at the front desk.\n- The map shows a step-free route from the courtyard.\n" +
          "- The booking link opens the correct form.\n\n### Revised guide\n\n" +
          "On weekends, enter through the courtyard. The reading room is on the ground floor, just past the information desk.\n\n" +
          "You can use the open tables without a reservation. For group study, book a room before your visit.\n\n";
        const end = "\n\nEnd of review.";
        const text = scenario === "reviewed" ? "First line\nSecond line" : start.padEnd(16_000 - end.length, "The guide lists the facilities on each floor and explains how to reserve a room.\n\n") + end;
        if (url.searchParams.get("view") === "item") return Response.json({
          id: decision.work_item_id, key: decision.key, status: "waiting", title: decision.name, goal: text,
          step: { run_item_id: runs[0]!.info.work_item_id, number: decision.number, kind: decision.kind, name: decision.name },
          holds: [], blocked_by: [], acceptance_criteria: [],
        });
        if (url.searchParams.get("view") === "questions") return listing([{
          id: decision.ask_id, from: { type: "system" }, to: decision.who, state: "open",
          body: scenario === "text" ? { kind: "question", text } : { kind: "question", text, closed: true, choices: decision.options },
        }]);
      }
      switch (url.searchParams.get("view")) {
        case "contracts": return listing(contracts);
        case "contract": return Response.json(contracts.find(c => c.id === id));
        case "contract_version": return Response.json(versions.find(v => v.contract_id === id && String(v.number) === url.searchParams.get("number")));
        case "contract_versions": return listing(versions.filter(v => v.contract_id === id));
        case "built_in_contracts": return listing(library);
        case "contract_run": return Response.json(current!.info);
        case "contract_graph": return Response.json(current!.graph);
        case "contract_history": return listing(current!.history);
        case "contract_verification": return Response.json(current!.verification);
        case "waits": return listing([{ item: decision.work_item_id, id: decision.ask_id, kind: "question", to: decision.who }]);
        case "item": return Response.json({ id: current!.info.work_item_id, title: current!.title,
          ...(scenario === "reviewed" && current === stopped && {
            contract: { ...stopped.info, head: stopped.info.head.number },
            result: { summary: "Stopped", open_points: [{ step: "Check repository rules", reason: "Failed",
              report: "Check the documentation.\\nThe summary needs revision.", commit: "a".repeat(40) }],
              merges: [{ step: "Merge", commit: "b".repeat(40) }] },
          }),
          key: "EX-1", goal: current!.title, status: "working", holds: [], blocked_by: [], acceptance_criteria: [] });
        case "work": return listing(runs.map(({ info, title }, i) => ({ id: info.work_item_id, key: "EX-" + i, title,
          goal: title, status: "waiting", contract: { ...info, head: info.head.number }, holds: [], blocked_by: [], acceptance_criteria: [] })));
        case "members": return listing(people.filter(p => p.type === "member").map(p => ({
          id: p.id, active: true, display_name: scenario === "prepared" && p.id !== people[0]!.id ? "Alex" : p.name,
          effective_role: "member" })));
        case "departments": return listing(scenario === "prepared" ? [{
          id: people[7]!.id, name: "Review team", state: "active", description: "", revision: 1, routing: "open",
          leader: people[3], members: [people[2], people[5]],
        }] : []);
        case "agents": {
          const agents = people.filter(p => p.type === "agent").map(p => ({ ...p, enabled: true,
            ...(url.searchParams.get("may_start_for") === "new" && { may_start: { allowed: true, obstacles: [] } }),
            state: "active", runtime_id: "rtm_00000000000000000000000001", owner: { type: "member", id: p.ownerId } }));
          if (scenario !== "prepared") return listing(agents);
          agents[0]!.description = "Turns the goal into a plan and writes down how to test the change. " +
            "Checks the plan with the team and updates it when the requirements change. ".repeat(12);
          const extra = Array.from({ length: 27 }, (_, i) => ({
            ...agents[1]!, id: "agt_" + String(i + 10).padStart(26, "0"), name: "Assistant " + i,
            ...(i === 0 && agents[1]!.may_start && { may_start: { allowed: false, obstacles: [] } }),
          }));
          const offline = { ...agents[2]!, id: "agt_00000000000000000000000006", name: "Offline",
            ...(agents[2]!.may_start && { may_start: { allowed: true, obstacles: ["disconnected"] } }) };
          return url.searchParams.has("cursor") ? listing([agents[2], { ...agents[2], id: "agt_00000000000000000000000005" }, offline]) :
            Response.json({ items: [...agents.filter(p => !p.supports?.includes("commands")), ...extra], next_cursor: "checks" });
        }
        case "mine": return Response.json({ workspaces: [place], organizations: {}, can_create_for: [] });
        case "workspace": return Response.json(place);
        case "identity": return Response.json("mem_00000000000000000000000001");
        default: return Response.json({ items: [], as_of: "0000000000000000001" });
      }
    };
    authStore.setState({ user: { ...user, display_name: "Workspace owner", email: "owner@example.org", capabilities: { ...user.capabilities,
      enabled_features: ["assistant:workspaces", "assistant:workspace-contracts"],
    } } });
  }, { workspace, scenario });
}

for (const [width, height, full, top, bottom] of [
  [320, 285, 844, 47, 34], [390, 300, 844, 47, 34], [390, 340, 844, 47, 34], [390, 640, 844, 47, 34], [667, 170, 375, 0, 21], [744, 739, 1059, 24, 20],
] as const) test.describe(`answer at ${width}x${height}`, () => {
  test.use({ isMobile: true, hasTouch: true, viewport: { width, height: full } });
  for (const mode of ["choices", "text"] as const) test(`can go back and submit with ${mode}`, async ({ page }) => {
    await open(page, "light", "en", undefined, mode);
    await page.addStyleTag({ content: `:root { --sat: ${top}px; --sab: ${bottom}px; }` });
    await page.getByRole("button", { name: /Reading room guide/ }).tap();
    await page.getByRole("link", { name: "Waiting for your decision" }).tap();
    const dialog = page.getByRole("dialog", { name: "Answer" });
    const answer = dialog.getByRole("button", { name: "Answer" });
    const back = dialog.getByRole("button", { name: "Back" });
    const field = dialog.getByRole("textbox");
    const approve = dialog.getByRole("button", { name: "Approve", exact: true });
    await expect(dialog).toBeVisible();
    await page.evaluate(() => document.fonts.ready);
    if (mode === "text") {
      await field.tap();
      await page.evaluate(height => {
        const viewport = window.visualViewport!;
        Object.defineProperty(viewport, "height", { value: height, configurable: true });
        viewport.dispatchEvent(new Event("resize"));
      }, height);
      await expect.poll(() => answer.evaluate(el => el.getBoundingClientRect().bottom)).toBeLessThanOrEqual(height - bottom);
      await expect(field).toBeInViewport({ ratio: 1 });
    }
    await page.setViewportSize({ width, height });
    await expect(mode === "text" ? field : approve).toBeInViewport({ ratio: 1 });
    if (mode === "text") await expect(field).toBeFocused();
    else await dialog.getByRole("button", { name: "Stop", exact: true }).tap();
    if (height > 600) {
      const question = dialog.getByRole("region", { name: "Question" });
      await expect.poll(() => question.evaluate(el => el.clientHeight / window.innerHeight)).toBeGreaterThanOrEqual(0.6);
    }
    for (const button of [back, answer]) {
      await expect(button).toBeInViewport({ ratio: 1 });
      expect(await button.evaluate(el => el.getBoundingClientRect().bottom)).toBeLessThanOrEqual(height - bottom);
    }
    await back.tap();
    await expect(dialog).toBeHidden();
    await page.getByRole("button", { name: "Answer", exact: true }).tap();
    if (mode === "text") await field.fill("Approve");
    else await approve.tap();
    await answer.tap();
    await expect(dialog).toBeHidden();
  });
});

for (const width of [1440, 390]) test.describe(width + "px", () => {
  test.use({ viewport: { width, height: width === 390 ? 844 : 990 }, isMobile: width === 390, hasTouch: width === 390 });
  for (const theme of ["light", "dark"]) test("reviews prepared assignments in " + theme, async ({ page }) => {
    await open(page, theme, "en", undefined, "prepared");
    const dialog = page.getByRole("dialog", { name: "Approve version" });
    const submit = dialog.getByRole("button", { name: "Approve version" });
    await expect(submit).toBeEnabled();
    const fields = dialog.getByRole("combobox");
    await expect(fields).toHaveCount(9);
    await expect(fields.first().locator("option").filter({ hasText: /Assistant 0/ })).toHaveCount(0);
    await expect(fields.nth(3).locator("option:checked")).toHaveText("Alex · Member · 0002");
    await expect(fields.last().locator("option")).toHaveCount(3);
    await expect(fields.last().locator("option:checked")).toContainText("Test runner · 0003");
    expect(await fields.evaluateAll(rows => rows.every(row => !!(row as HTMLSelectElement).value))).toBe(true);
    await page.evaluate(() => document.fonts.ready);
    const description = dialog.getByText(/^Turns the goal/);
    await expect(description).toBeInViewport();
    expect(await description.evaluate(el => el.scrollHeight > el.clientHeight &&
      el.clientHeight <= Math.ceil(2 * parseFloat(getComputedStyle(el).lineHeight)))).toBe(true);
    expect(await dialog.evaluate(el => el.scrollWidth <= el.clientWidth)).toBe(true);
    if (process.env.NYX_REVIEW_SHOTS) await page.screenshot({
      path: join(process.env.NYX_REVIEW_SHOTS, `approve-form-${width}-${theme}.png`), animations: "disabled",
    });
    await submit.click();
    await expect(dialog).toBeHidden();
    await expect(page).not.toHaveURL(/assign=/);
    await expect(page.getByRole("button", { name: "Change assignments" })).toBeVisible();
  });
  test("keeps the choices in view while reading a 16,000 character decision", async ({ page }) => {
    if (width === 390) await page.setViewportSize({ width, height: 640 });
    await open(page, "light");
    await page.getByRole("button", { name: /Reading room guide/ }).click();
    await page.getByRole("link", { name: "Waiting for your decision" }).click();
    const dialog = page.getByRole("dialog", { name: "Answer" });
    const quote = dialog.getByRole("blockquote");
    await expect(quote).toContainText("ready to publish");
    await expect(dialog.getByRole("table")).toBeVisible();
    await page.evaluate(() => document.fonts.ready);
    const question = dialog.getByRole("region", { name: "Question" });
    const actions = dialog.getByRole("button", { name: /^(Approve|Stop|Back|Answer)$/ });
    await expect(actions).toHaveCount(4);
    const checkLayout = async () => {
      expect(await question.evaluate(el => el.clientHeight / window.innerHeight)).toBeGreaterThanOrEqual(0.6);
      for (const button of await actions.all()) await expect(button).toBeInViewport({ ratio: 1 });
    };
    await checkLayout();
    if (process.env.NYX_REVIEW_SHOTS) await page.screenshot({
      path: join(process.env.NYX_REVIEW_SHOTS, `decision-${width}.png`), animations: "disabled",
    });
    const end = question.getByText("End of review.");
    await end.scrollIntoViewIfNeeded();
    await expect(end).toBeInViewport({ ratio: 1 });
    await checkLayout();
    if (width === 390) {
      await page.setViewportSize({ width: 320, height: 480 });
      await checkLayout();
      for (const [width, height] of [[844, 390], [667, 375], [740, 360], [480, 640]] as const) {
        await page.setViewportSize({ width, height });
        await end.scrollIntoViewIfNeeded();
        await expect(end).toBeInViewport({ ratio: 1 });
        await checkLayout();
      }
    }
    await dialog.getByRole("button", { name: "Approve", exact: true }).click();
    await expect(dialog.getByRole("button", { name: "Answer" })).toBeEnabled();
    await dialog.getByRole("button", { name: "Back" }).click();
    await expect(page.getByRole("heading", { name: "Publish the reading room guide?" })).toHaveCount(1);
  });

  for (const theme of ["light", "dark"]) test("published harness and human decision in " + theme, async ({ page }) => {
    await page.setViewportSize({ width, height: 1260 });
    await open(page, theme, "en", undefined, "published");
    const capture = async (scene: string) => {
      await page.evaluate(() => document.fonts.ready);
      expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(width);
      if (process.env.NYX_REVIEW_SHOTS) await page.screenshot({
        path: join(process.env.NYX_REVIEW_SHOTS, `contract-pages-D-${scene}-${width}-${theme}.png`), animations: "disabled",
      });
    };
    const map = page.getByRole("region", { name: "Map", exact: true });
    await page.getByRole("button", { name: /Chrono Harness Engineering.*Not approved/ }).click();
    await expect(map.getByRole("button", { name: /Review the change/ })).toHaveCount(2);
    await expect(map.getByText(/Repeat of/)).toHaveCount(0);
    await expect(page.getByText("What exactly is proven")).toHaveCount(12);
    await expect(map.getByRole("button", { name: /Merge this change.*Continues with .*Yes/ })).toBeVisible();
    await page.getByRole("button", { name: "Fit", exact: true }).click();
    await map.evaluate(el => el.scrollIntoView({ block: "end", behavior: "instant" }));
    await expect(map.getByRole("button", { name: /10\. .*Done/ })).toBeInViewport({ ratio: 0.99 });
    await capture("version");
    await page.getByRole("button", { name: /Waiting for merge approval/ }).click();
    const question = map.getByRole("button", { name: /Merge this change.*Waiting for a person/ });
    await expect(question).toBeVisible();
    await expect(page.getByText(/6 orders · 1 awaiting an answer · limit 39/)).toBeVisible();
    await page.getByRole("button", { name: "Fit", exact: true }).click();
    await question.scrollIntoViewIfNeeded();
    await expect(question).toBeInViewport({ ratio: 0.99 });
    await capture("waiting");
    await question.click();
    await expect(page.getByRole("dialog")).toContainText("Outline step 7 · Version 1");
  });

  for (const theme of ["light", "dark"]) test("workflow pages in " + theme, async ({ page }) => {
    await open(page, theme);
    const button = (name: string | RegExp) => page.getByRole("button", { name, exact: typeof name === "string" });
    const screen = async (name: string) => {
      await page.evaluate(() => document.fonts.ready);
      const map = page.getByRole("region", { name: "Map", exact: true });
      if (await map.count()) {
        await expect.poll(() => map.evaluate(el => el.clientHeight)).toBeGreaterThan(100);
        const buttons = map.getByRole("button");
        const boxes = await buttons.evaluateAll(nodes => nodes.map(node => node.getBoundingClientRect()));
        for (const box of boxes) expect(box.height).toBeGreaterThan(60);
        if (name === "parallel" && width > 1000) {
          expect(boxes[2]!.top).toBe(boxes[3]!.top);
          expect(boxes[2]!.right).toBeLessThan(boxes[3]!.left);
          expect(boxes[4]!.top).toBe(boxes[5]!.top);
          expect(boxes[4]!.right).toBeLessThan(boxes[5]!.left);
          expect(boxes[4]!.top).toBeGreaterThan(boxes[2]!.bottom);
        }
      }
      await expect(page.getByText(/Guild/)).toHaveCount(0);
      expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(width);
      if (process.env.NYX_REVIEW_SHOTS) {
        await page.screenshot({ path: join(process.env.NYX_REVIEW_SHOTS, `${name}-${width}-${theme}.png`), animations: "disabled" });
      }
    };
    await expect(button(/Write a text.*approved/)).toBeVisible();
    const nav = page.getByRole("navigation", { name: "Workspace view" });
    await expect(nav.getByRole("link")).toHaveCount(5);
    expect(await nav.evaluate(el => el.scrollWidth <= el.clientWidth)).toBe(true);
    const heading = page.getByRole("heading", { name: "Workflows", exact: true });
    await expect(heading).toBeFocused();
    await expect(heading).toHaveCSS("outline-style", "none");
    await screen("list");
    await button(/Write a text.*approved/).click();
    await expect(page.getByText("Proven", { exact: true })).toBeVisible();
    await expect(button(/Decide.*Continues with .*Approve/)).toBeVisible();
    await screen("workflow");
    await button("One revision").click();
    await expect(button(/Revise the draft/)).toBeVisible();
    await screen("revision");
    await button("Step list").click();
    await screen("steps");
    await button("Start workflow").click();
    await expect(page.getByRole("dialog")).toBeVisible();
    const sheet = page.getByRole("dialog");
    if (width === 390) {
      expect((await sheet.boundingBox())?.height).toBe(844);
      await expect(sheet.locator("[data-dialog-footer]")).toHaveCSS("padding-bottom", "20px");
    }
    if (theme === "dark") await expect(sheet).toHaveCSS("background-color", "rgb(23, 21, 31)");
    await screen("start");
    await page.keyboard.press("Escape");
    await button("Workflows").click();
    await button(/Chrono Harness Engineering.*Not approved/).click();
    await expect(button(/Run tests/)).toBeVisible();
    await screen("parallel");
    const map = page.getByRole("region", { name: "Map", exact: true });
    await expect(map.locator("path[marker-end]")).toHaveCount(11);
    await expect(map.getByText(/^To step /)).toHaveCount(0);
    await button("One revision").click();
    await expect(map.getByText(/^Repeat of step /)).toHaveCount(4);
    await expect(map.locator("path[marker-end]")).toHaveCount(19);
    await screen("repair");
    await button("All goes well").click();
    await button("Approve").click();
    const form = page.getByRole("dialog");
    await expect(form.getByRole("combobox")).toHaveCount(10);
    await fillRoles(page);
    await screen("approval");
    await page.keyboard.press("Escape");
    await button("Workflows").click();
    await button(/Prepare a brief/).click();
    await expect(page.getByText(/Missing step/)).toBeVisible();
    await screen("refused");
    await button("Workflows").click();
    await button(/Reading room guide/).click();
    await expect(page.getByRole("link", { name: "Waiting for your decision" })).toBeVisible();
    await expect(page).toHaveURL(/run=wrk_/);
    await expect(page.getByRole("heading", { name: "Reading room guide" })).toBeVisible();
    await screen("run");
    await expect(button(/Decide/)).toHaveClass(/border-ask/);
    await button(/Review the draft.*Superseded/).press("Enter");
    await expect(page.getByText("Add the opening hours.")).toBeVisible();
    await screen("evidence");
    await page.keyboard.press("Escape");
    await button("Verify history").click();
    await expect(page.getByText(/Hash differs/)).toBeVisible();
    await screen("verification");
    for (const [title, scene] of [["Welcome note", "failed"], ["Project update", "canceled"], ["Search page", "completed"]] as const) {
      await button("Workflows").click();
      await button(new RegExp(title)).click();
      await expect(button("Verify history")).toBeVisible();
      await screen(scene);
    }
    await button(/Run tests/).click();
    await expect(page.getByText("Raw output hash", { exact: false })).toBeVisible();
    await screen("check");
    await page.keyboard.press("Escape");
    for (const [title, scene] of [["Repair before merge", "before"], ["Waiting for merge approval", "decision"],
      ["Repair on the test system", "after"]] as const) {
      await button("Workflows").click();
      await button(new RegExp(title)).click();
      await expect(page.getByRole("heading", { name: title })).toBeVisible();
      if (scene === "decision") {
        await expect(button(/Merge this change.*Waiting for a decision/)).toBeVisible();
        await expect(page.getByText(/Continues with/)).toHaveCount(0);
        await expect(button(/Safe to merge alone.*Failed/)).toBeVisible();
      } else {
        await expect(button(/Run tests/)).toHaveCount(2);
        await expect(button(/Check where it runs/)).toHaveCount(scene === "after" ? 2 : 1);
        if (scene === "after") {
          await button(/Check where it runs.*Superseded/).click();
          await expect(page.getByRole("dialog").getByText(/Exit code 1/)).toBeVisible();
          await page.keyboard.press("Escape");
        }
      }
      await screen(scene);
    }
    await button("Workflows").click();
    await button(/Chrono Harness Engineering.*Plan, build/).last().click();
    await expect(button("Add to workspace")).toBeVisible();
    await screen("builtin");
  });
});

for (const [language, title, proof] of [["zh-CN", "撰写文本", "已证明"], ["zh-TW", "撰寫文章", "已證明"]] as const) {
  test("localizes the workflow and promises in " + language, async ({ page }) => {
    await open(page, "light", language);
    const copy = page.locator('[data-workflow-row^="ctr_"]').filter({ hasText: /Chrono/ });
    await expect(copy).toHaveCount(1);
    await expect(copy).toContainText(language === "zh-CN" ? "Chrono 工程工作流" : "Chrono 工程工作流程");
    await page.getByRole("button", { name: new RegExp(title) }).first().click();
    await expect(page.getByText(proof, { exact: true })).toBeVisible();
    await expect(page.getByText("Each new draft gets a fresh review.")).toHaveCount(0);
  });
}

test("keeps malformed optional number text visible for correction after reopening", async ({ page }) => {
  await open(page, "light");
  await page.getByRole("button", { name: /Write a text.*approved/ }).click();
  const start = page.getByRole("button", { name: "Start workflow" });
  await start.click();
  const form = page.getByRole("dialog");
  await form.getByLabel(/What should the text cover/).fill("Start inputs");
  await form.getByLabel(/Who will read it/).selectOption("Everyone");
  const words = form.getByLabel(/Target word count/);
  await words.pressSequentially("1e");
  await form.getByRole("button", { name: "Start workflow" }).click();
  await expect(words).toHaveAccessibleDescription("Enter a valid value.");
  await page.keyboard.press("Escape");
  await start.click();
  await expect(words).toHaveValue("1e");
  await expect(form.getByLabel(/Who will read it/)).toHaveValue("Everyone");
});

test("keeps keyboard focus on Version through consecutive changes", async ({ page }) => {
  await open(page, "light");
  await page.getByRole("button", { name: /Write a text.*approved/ }).click();
  const version = page.getByRole("combobox", { name: "Version" });
  await version.focus();
  await version.selectOption("2");
  await expect(page).toHaveURL(/version=2/);
  await expect(version).toBeFocused();
  await version.selectOption("1");
  await expect(page).toHaveURL(/version=1/);
  await expect(version).toBeFocused();
});

test("keeps focus and the opened step across history navigation", async ({ page }) => {
  await open(page, "light");
  const row = page.getByRole("button", { name: /Reading room guide/ });
  await row.press("Enter");
  await expect(page.getByRole("heading", { name: "Reading room guide" })).toBeFocused();
  const review = page.getByRole("button", { name: /Review the draft.*Superseded/ });
  await review.press("Enter");
  await expect(page).toHaveURL(/step=n1/);
  await page.goBack();
  await expect(review).toBeFocused();
  await page.goBack();
  await expect(row).toBeFocused();
  await row.click();
  await page.getByRole("button", { name: "Workflows", exact: true }).click();
  await expect(row).toBeFocused();
});

test("opens a shared workflow, version, example and step and returns to the correct row", async ({ page }) => {
  await open(page, "light");
  const workflow = page.getByRole("button", { name: /Write a text.*approved/ });
  await workflow.click();
  await expect(page.getByRole("heading", { name: "Write a text" })).toBeFocused();
  await page.getByRole("button", { name: "One revision" }).click();
  await page.getByRole("button", { name: /Revise the draft/ }).click();
  const link = new URL(page.url());
  expect(link.searchParams.get("version")).toBe("1");
  expect(link.searchParams.get("example")).toBe("changes_once");
  expect(link.searchParams.get("step")).toBe("n2");
  link.searchParams.set("mock", "1");
  await open(page, "light", "en", link.toString());
  await expect(page.getByRole("dialog")).toContainText("Revise the draft");
  await page.keyboard.press("Escape");
  await expect(page.getByRole("button", { name: /Revise the draft/ })).toBeFocused();
  await page.getByRole("button", { name: /Reading room guide/ }).click();
  await page.getByRole("button", { name: "Write a text", exact: true }).click();
  await expect(page.getByRole("button", { name: /Reading room guide/ })).toBeFocused();
  await page.getByRole("link", { name: "Workflows" }).click();
  await expect(workflow).toBeFocused();
});

async function fillRoles(page: Page) {
  const form = page.getByRole("dialog");
  for (const [i, name] of ["Builder", "Editor", "Second reader", "Project lead", "Writer", "Builder", "Editor", "Test runner", "Test runner", "Test runner"].entries()) {
    const input = form.getByRole("combobox").nth(i);
    const value = await input.locator("option").filter({ hasText: name }).first().getAttribute("value");
    await input.selectOption(value!);
  }
}

test("adds a template, approves roles and commands, starts a run and revokes future starts", async ({ page }) => {
  await open(page, "light");
  const button = (name: string) => page.getByRole("button", { name, exact: true });
  const modal = page.getByRole("dialog");
  const confirm = (name: string) => modal.getByRole("button", { name, exact: true }).click();
  await page.getByRole("button", { name: /Chrono Harness Engineering.*Plan, build/ }).last().click();
  await button("Add to workspace").click();
  await confirm("Add to workspace");
  await button("Approve").click();
  await fillRoles(page);
  await confirm("Approve version");
  await button("Start workflow").click();
  await modal.getByRole("textbox", { name: "Repository address" }).fill(" https://example.org/project ");
  await modal.getByRole("textbox", { name: "Starting commit" }).fill("a".repeat(40));
  await modal.getByRole("combobox", { name: /Ask before every merge/ }).selectOption("yes");
  await modal.getByRole("textbox", { name: "What should change?" }).fill("Improve search");
  await confirm("Start workflow");
  await expect(page.getByRole("heading", { name: "Waiting for merge approval" })).toBeFocused();
  await button("Chrono Harness Engineering").click();
  await button("Revoke approval").click();
  await expect(modal).toContainText("Runs already in progress keep going.");
  await confirm("Revoke approval");
  await expect(button("Approve")).toBeVisible();
  await expect(button("Start workflow")).toHaveCount(0);
});

for (const width of [360, 1440]) for (const theme of ["dark", "light"]) {
  test(`reviewed workflow at ${width}px in ${theme}`, async ({ page }) => {
    await page.setViewportSize({ width, height: 900 });
    await open(page, theme, "en", undefined, "reviewed");
    const button = (name: string | RegExp) => page.getByRole("button", { name, exact: typeof name === "string" });
    const dialog = page.getByRole("dialog");
    async function checkLayout() {
      await page.evaluate(() => document.fonts.ready);
      expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(width);
      if (await dialog.count()) expect(await dialog.evaluate(el => el.scrollWidth <= el.clientWidth)).toBe(true);
    }
    await expect(page.getByText("Earlier versions")).toBeVisible();
    await checkLayout();
    const earlier = page.getByText("Earlier versions");
    await earlier.press("Enter");
    const first = page.getByRole("button", { name: /Chrono Harness Engineering Version 1 Plan, build/ });
    await first.press("Enter");
    await button("Workflows").first().press("Enter");
    await expect(first).toBeFocused();
    await button(/Chrono Harness Engineering.*Checks by.*approved/).first().press("Enter");
    await button("Start workflow").press("Enter");
    await expect(dialog.getByRole("combobox")).toHaveCount(3);
    await expect(dialog.getByRole("combobox").first()).toHaveValue("");
    await checkLayout();
    await page.keyboard.press("Escape");
    await button("Change assignments").press("Enter");
    await expect(dialog.getByRole("combobox", { name: /judge/i })).toBeVisible();
    await checkLayout();
    await page.keyboard.press("Escape");
    await button(/Search page/).press("Enter");
    await expect(page.getByText("Open points")).toBeVisible();
    await expect(page.getByText("Earlier merges")).toBeVisible();
    await expect(page.getByText(/The summary needs revision/)).toBeVisible();
    await checkLayout();
    await button("Chrono Harness Engineering").first().press("Enter");
    await button(/Reading room guide/).press("Enter");
    await page.getByRole("link", { name: "Waiting for your decision" }).press("Enter");
    await dialog.getByRole("button", { name: "Plan again" }).press("Enter");
    await expect(dialog.getByText(/Check failed/)).toBeVisible();
    await expect(dialog.getByText("First line Second line")).toHaveCSS("white-space", "pre-line");
    await dialog.getByRole("textbox", { name: /Note to the planner/ }).fill("Revisit the first step.");
    await checkLayout();
  });
}
