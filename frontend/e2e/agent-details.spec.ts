import { expect, test, type Page } from "@playwright/test";
import { openAssistant, openThreads, waitForAssistantNavigation } from "./helpers";

test.beforeEach(async ({ page }) => {
  await page.route("**/api/v1/assistant/nyxagent/machines?**", route => route.fulfill({ json: [] }));
  await page.route("**/api/v1/triggers", (route) => route.fulfill({ json: { triggers: [] } }));
  await page.route("**/api/v1/assistant/nyxagent/cma-sessions?**", (route) => route.fulfill({ json: { sessions: [], connections: [], next_cursor: null } }));
});

/** Opens the details of the researcher whose chat is open, from the chat's header. */
async function openChatDetails(page: Page) {
  const threads = await openThreads(page, "researcher");
  await threads.getByRole("button", { name: "Agent details", exact: true }).click();
  const details = page.getByRole("dialog", { name: "Agent details" });
  await expect(details).toBeVisible();
  return details;
}

/** Opens the researcher's chat, then its details: a deep link to details applies to the agent of the open chat. */
async function openResearcherDetails(page: Page) {
  await openAssistant(page, { faults: { nyxagentEnabled: true } });
  const drawer = page.getByRole("button", { name: "Open chats", exact: true });
  const mobile = await drawer.isVisible();
  if (mobile) await drawer.click();
  const sidebar = page.locator('aside[data-tour="sidebar"]:visible');
  await sidebar.getByRole("button", { name: /^researcher, specialist/ }).click();
  // On phones the drawer lists the agent's threads first.
  if (mobile) await sidebar.getByRole("button", { name: "researcher", exact: true }).click();
  await expect(page).toHaveURL(/[?&]c=nyxa-/);
  await waitForAssistantNavigation(page);
  return openChatDetails(page);
}

for (const width of [390, 1280]) {
  test(`Agent details retains moved drafts, reviews scopes and returns from nested pages at ${width}px`, async ({ page }, testInfo) => {
    await page.setViewportSize({ width, height: 900 });
    const sheet = await openResearcherDetails(page);
    const instructions = sheet.getByRole("textbox", { name: "Instructions", exact: true });
    await instructions.fill("Review urgent issues carefully.");
    await sheet.getByRole("button", { name: /Approval behavior:/ }).click();
    await expect(sheet.getByRole("tab", { name: "Access", exact: true })).toHaveAttribute("aria-selected", "true");
    await sheet.getByRole("combobox", { name: "Agent approval behavior" }).click();
    await page.getByRole("option", { name: "Ask every time", exact: true }).click();
    const searchToggle = sheet.getByRole("button", { name: /Search researcher agent details/ });
    await searchToggle.click();
    const search = sheet.getByRole("searchbox");
    await search.fill("channel progress");
    await search.press("ArrowDown");
    await expect(sheet.getByRole("button", { name: "Channel progress reply Channels" })).toBeFocused();
    await page.keyboard.press("Enter");
    await expect(sheet.getByRole("tab", { name: "Channels", exact: true })).toHaveAttribute("aria-selected", "true");
    await sheet.getByRole("switch", { name: "Channel progress reply" }).check();
    const bar = sheet.getByRole("region", { name: "Unsaved changes" });
    await expect(bar).toContainText("profile");
    await expect(bar).toContainText("Approval behavior");
    await expect(bar).toContainText("Channel progress reply");
    await sheet.getByRole("button", { name: "Connect another bot" }).click();
    await sheet.getByRole("button", { name: "Back to Channels" }).click();
    await expect(sheet.getByRole("button", { name: "Connect another bot" })).toBeFocused();
    await expect(sheet.getByRole("switch", { name: "Channel progress reply" })).toBeChecked();
    await sheet.getByRole("button", { name: "Save changes", exact: true }).click();
    const review = page.getByRole("dialog", { name: "Review changes" });
    await expect(review).toContainText("Instructions");
    await expect(review).toContainText("Ask every time");
    await expect(review).toContainText("Channel progress reply");
    await review.getByRole("button", { name: "Keep editing" }).click();
    await expect(review).toHaveCount(0);
    await expect(bar).toBeVisible();
    const bounds = (await bar.boundingBox())!;
    expect(bounds.x).toBeGreaterThanOrEqual(0);
    expect(bounds.x + bounds.width).toBeLessThanOrEqual(width);
    await page.screenshot({ path: testInfo.outputPath("retained-drafts.png") });
    await sheet.getByRole("button", { name: "Save changes", exact: true }).click();
    await review.getByRole("button", { name: "Save changes", exact: true }).click();
    await expect(bar).toHaveCount(0);
    await sheet.getByRole("button", { name: "Close agent details" }).click();
    await page.reload();
    await openChatDetails(page);
    await expect(instructions).toHaveValue("Review urgent issues carefully.");
    await sheet.getByRole("tab", { name: "Access", exact: true }).click();
    await expect(sheet.getByRole("combobox", { name: "Agent approval behavior" })).toHaveText("Ask every time");
    await sheet.getByRole("tab", { name: "Channels", exact: true }).click();
    await expect(sheet.getByRole("switch", { name: "Channel progress reply" })).toBeChecked();
  });
}

test("registration returns to the selected agent, preserves a draft on cancel, and connects the registered bot", async ({ page }) => {
  const sheet = await openResearcherDetails(page);
  const instructions = sheet.getByRole("textbox", { name: "Instructions", exact: true });
  await instructions.fill("Keep this working draft.");
  await sheet.getByRole("tab", { name: "Channels", exact: true }).click();
  await sheet.getByRole("button", { name: "Register a bot", exact: true }).click();
  const registration = page.getByRole("dialog", { name: "Add Channel Bot" });
  await registration.getByRole("button", { name: "Cancel", exact: true }).click();
  await sheet.getByRole("tab", { name: "Overview", exact: true }).click();
  await expect(instructions).toHaveValue("Keep this working draft.");
  await sheet.getByRole("tab", { name: "Channels", exact: true }).click();
  await sheet.getByRole("button", { name: "Register a bot", exact: true }).click();
  await registration.getByLabel("Label", { exact: true }).fill("New review helper");
  await registration.getByLabel("Bot token", { exact: true }).fill("demo-bot-token");
  await registration.getByRole("button", { name: "Add Bot", exact: true }).click();
  const completed = page.getByRole("dialog", { name: /Bot Created/ });
  await expect(completed).toContainText("Registration is complete.");
  await completed.getByRole("button", { name: "Continue to connection setup" }).click();
  await expect(registration).toHaveCount(0);
  await sheet.getByRole("button", { name: "Connect New review helper to researcher" }).click();
  await sheet.getByRole("button", { name: "Back to Channels" }).click();
  await expect(sheet.getByRole("list", { name: "Connected channel bots" })).toContainText("New review helper");
  await expect(sheet.getByRole("region", { name: "Owner link" })).toBeVisible();
  await sheet.getByRole("tab", { name: "Overview", exact: true }).click();
  await expect(instructions).toHaveValue("Keep this working draft.");
  await sheet.getByRole("button", { name: "Discard", exact: true }).click();
  await sheet.getByRole("tab", { name: "Channels", exact: true }).click();
  await expect(sheet.getByRole("list", { name: "Connected channel bots" })).toContainText("New review helper");
});

test("Find skills keeps keyboard focus on the catalog input after navigation settles", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 900 });
  const sheet = await openResearcherDetails(page);
  await sheet.getByRole("tab", { name: "Skills", exact: true }).click();
  const shortcut = sheet.getByRole("button", { name: "Find skills", exact: true });
  await shortcut.focus();
  await page.keyboard.press("Enter");
  await page.evaluate(async () => {
    for (let frame = 0; frame < 3; frame++) await new Promise<void>((resolve) => requestAnimationFrame(() => resolve()));
  });
  const input = sheet.getByRole("textbox", { name: "Search Ornn skills" });
  await expect(input).toBeFocused();
  await page.keyboard.type("read me");
  await expect(input).toHaveValue("read me");
});

for (const width of [390, 1280]) {
  test(`Machine access keeps drafts through refresh, explains dependencies and uses a compact avatar at ${width}px`, async ({ page }, testInfo) => {
    await page.setViewportSize({ width, height: 900 });
    const off = { shell: false, files: false, browser: false, computer: false, developer_browser: false };
    const machine = { node_id: "fixture-node", name: "Work Mac", revision: 3, protocol_v2: true, can_edit: true, capabilities: off,
      ceiling: { shell: true, files: true, browser: true, computer: true, developer_browser: true }, legacy: true,
      saved_login_ids: null, mode: "shared_legacy", separated: { available: true, landlock_abi: 8, reason: null } };
    const sheet = await openResearcherDetails(page);
    await page.evaluate(async (initialMachine) => {
      const fixture = { machine: initialMachine, writes: [] as unknown[], failed: false };
      (window as unknown as { __machineUx: typeof fixture }).__machineUx = fixture;
      const previous = globalThis.__nyxidAssistantHttpMock;
      globalThis.__nyxidAssistantHttpMock = (request) => {
        if (/\/agents\/[^/]+\/machines(?:\/[^/]+)?$/.test(request.endpoint)) {
          if (request.init.method === "PUT") {
            const selection = JSON.parse(String(request.init.body));
            fixture.writes.push(selection);
            fixture.machine = { ...fixture.machine, revision: fixture.machine.revision + 1, capabilities: selection.capabilities };
            return Response.json([fixture.machine]);
          }
          return fixture.failed ? Response.json({ error: "unavailable", message: "Fixture unavailable", error_code: 5000 }, { status: 503 }) : Response.json([fixture.machine]);
        }
        return previous?.(request);
      };
      const { authStore } = (window as unknown as { __nyxApp: { authStore: typeof import("../src/stores/auth-store").useAuthStore } }).__nyxApp;
      const user = authStore.getState().user!;
      authStore.getState().setUser({ ...user, capabilities: { ...user.capabilities!, enabled_features: [...user.capabilities!.enabled_features, "assistant:machine-capabilities", "assistant:machine-contexts"] } });
      const client = (window as unknown as { __nyxQueryClient: import("@tanstack/react-query").QueryClient }).__nyxQueryClient;
      await client.invalidateQueries({ predicate: query => query.queryKey.includes("machine-access") });
    }, machine);
    const avatar = await sheet.locator(".agent-header-avatar").boundingBox();
    expect(avatar!.width).toBeLessThanOrEqual(44);
    const instructions = sheet.getByRole("textbox", { name: "Instructions", exact: true });
    await instructions.fill("Retain this unrelated draft.");
    await sheet.getByRole("tab", { name: "Access", exact: true }).click();
    await sheet.getByRole("button", { name: "Review machine access", exact: true }).click();
    await sheet.getByRole("button", { name: /^Work Mac/ }).click();
    const fileTools = sheet.getByRole("checkbox", { name: "File tools", exact: true });
    await expect(sheet.getByRole("checkbox", { name: "Full computer control" })).toBeDisabled();
    await expect(sheet.getByText(/Enable Secure browser first/)).toHaveCount(2);
    await fileTools.check();
    await page.evaluate(async () => {
      (window as unknown as { __machineUx: { failed: boolean } }).__machineUx.failed = true;
      const client = (window as unknown as { __nyxQueryClient: import("@tanstack/react-query").QueryClient }).__nyxQueryClient;
      await client.invalidateQueries({ predicate: query => query.queryKey.includes("machine-access") });
    });
    await expect(fileTools).toBeChecked();
    await expect(sheet.getByText("Machine status could not be refreshed. Your edits are kept. Refresh before saving.")).toBeVisible();
    await expect(sheet.getByRole("button", { name: "Save changes", exact: true })).toBeDisabled();
    await page.evaluate(() => {
      const fixture = (window as unknown as { __machineUx: { machine: { revision: number; capabilities: { shell: boolean } }; failed: boolean } }).__machineUx;
      fixture.failed = false;
      fixture.machine.revision = 4;
      fixture.machine.capabilities.shell = true;
    });
    await sheet.getByRole("button", { name: "Refresh machine status", exact: true }).click();
    await expect(fileTools).toBeChecked();
    await expect(sheet.getByText(/Machine access changed while you were editing/)).toBeVisible();
    await expect(sheet.getByRole("button", { name: "Save changes", exact: true })).toBeDisabled();
    await sheet.getByRole("button", { name: "Discard edits and reload" }).click();
    await expect(fileTools).not.toBeChecked();
    await fileTools.check();
    await sheet.getByRole("button", { name: "Save changes", exact: true }).click();
    const review = page.getByRole("dialog", { name: "Review changes", exact: true });
    await expect(review).toContainText("File tools");
    await review.getByRole("button", { name: "Save changes", exact: true }).click();
    await expect(review).toHaveCount(0);
    const writes = await page.evaluate(() => (window as unknown as { __machineUx: { writes: unknown[] } }).__machineUx.writes);
    expect(writes).toEqual([{ expected_revision: 4, capabilities: { ...off, shell: true, files: true }, saved_login_ids: null }]);
    await sheet.getByRole("button", { name: "Back to Access", exact: true }).click();
    await sheet.getByRole("tab", { name: "Overview", exact: true }).click();
    await expect(instructions).toHaveValue("Retain this unrelated draft.");
    await expect(page.locator("[data-sonner-toast]")).toHaveCount(0, { timeout: 8000 });
    await page.screenshot({ path: testInfo.outputPath(`machine-ux-${width}.png`) });
  });
}

for (const scenario of [{ width: 390, language: "en" }, { width: 1280, language: "en" }, { width: 390, language: "zh-CN" }, { width: 390, language: "zh-TW" }]) {
  test(`Machine login scope and owner-card handoff at ${scenario.width}px in ${scenario.language}`, async ({ page }, testInfo) => {
    await page.setViewportSize({ width: scenario.width, height: 900 });
    let sheet = await openResearcherDetails(page);
    await page.evaluate(async () => {
      const { router, authStore } = window.__nyxApp!;
      const client = window.__nyxQueryClient!;
      const user = authStore.getState().user!;
      authStore.getState().setUser({ ...user, capabilities: { ...user.capabilities!, enabled_features: [...user.capabilities!.enabled_features, "assistant:machine-capabilities", "assistant:machine-contexts"] } });
      const initial = { node_id: "fixture-node", name: "Review workstation", revision: 3, protocol_v2: true, can_edit: true,
        capabilities: { shell: false, files: false, browser: true, computer: false, developer_browser: false },
        ceiling: { shell: true, files: true, browser: true, computer: true, developer_browser: true }, legacy: false, saved_login_ids: [] as string[], mode: "separated",
        separated: { available: true, landlock_abi: 8, reason: null } };
      const fixture = { machine: initial, writes: [] as unknown[], context: [] as unknown[], loginsRevoked: false };
      (window as unknown as { __loginUx: typeof fixture }).__loginUx = fixture;
      const previous = globalThis.__nyxidAssistantHttpMock;
      globalThis.__nyxidAssistantHttpMock = async request => {
        if (/\/machines\/fixture-node\/context-request$/.test(request.endpoint)) {
          fixture.context.push(JSON.parse(String(request.init.body)));
          return Response.json({ status: "pending", conversation_id: "fixture-conversation", acknowledgement_id: "11111111-1111-4111-8111-111111111111", message: "Requested" });
        }
        if (/\/agents\/[^/]+\/machines(?:\/fixture-node)?$/.test(request.endpoint)) {
          if (request.init.method === "PUT") {
            const selection = JSON.parse(String(request.init.body));
            fixture.writes.push(selection);
            fixture.machine = { ...fixture.machine, ...selection, revision: fixture.machine.revision + 1 };
          }
          return Response.json([fixture.machine]);
        }
        const response = await previous?.(request);
        if (/\/agents\/[^/]+$/.test(request.endpoint) && request.init.method !== "PUT" && response?.ok) {
          const data = await response.clone().json();
          if (data.agent) return Response.json({ ...data, agent: { ...data.agent, logins: fixture.loginsRevoked ? [] : ["fixture-login"] } });
        }
        return response;
      };
      await client.cancelQueries({ queryKey: ["saved-logins"] });
      client.setQueryDefaults(["saved-logins"], { staleTime: Infinity });
      client.setQueryData(["saved-logins", "all"], [{ id: "fixture-login", owner_id: user.id, label: "Work account", allowed_origins: ["https://example.com"], username_hint: "w***", confirm_each_sign_in: true }]);
      await client.invalidateQueries({ predicate: query => query.queryKey.includes("agents") });
      const search = router.state.location.search as { c?: string; agent?: string; mock?: 1 };
      await router.navigate({ to: "/assistant", search: { ...search, details: "grants", machine: "fixture-node" } });
    });
    await expect(sheet.getByRole("form", { name: "Review workstation capabilities" })).toBeVisible();
    const labels = await page.evaluate(async language => {
      const modulePath = "/src/i18n/index.ts";
      const uiModulePath = "/src/i18n/use-ui-translation.ts";
      const { appI18n } = await import(modulePath);
      const { translateUi } = await import(uiModulePath);
      await appI18n.changeLanguage(language);
      return Object.fromEntries(["Back to Access", "Agent details", "Saved logins on this machine", "None allowed on this machine", "Changing saved logins on a separated machine resets its browser profile and signs out existing browser sessions.", "Save changes", "Review changes", "Saved logins", "Switch to shared legacy access (advanced)", "I choose shared access and understand the risk of running commands.", "Request approval for shared access", "Approval requested. Review the request to continue.", "Review machine access approval", "Remove saved logins that are no longer granted to this agent before saving machine changes."].map(key => [key, translateUi(key)]).concat([["Search details", translateUi("Search {{agent}} agent details", { agent: "researcher" })]]));
    }, scenario.language);
    sheet = page.getByRole("dialog", { name: labels["Agent details"], exact: true });
    await expect(sheet.getByText(labels["None allowed on this machine"], { exact: true })).toBeVisible();
    await expect(sheet.getByText(labels["Changing saved logins on a separated machine resets its browser profile and signs out existing browser sessions."], { exact: true })).toBeVisible();
    await sheet.getByRole("checkbox", { name: /Work account/ }).check();
    await sheet.getByRole("button", { name: labels["Save changes"], exact: true }).click();
    const review = page.getByRole("dialog", { name: labels["Review changes"], exact: true });
    await expect(review).toContainText(labels["Saved logins"]);
    await expect(review).toContainText("Work account");
    await review.getByRole("button", { name: labels["Save changes"], exact: true }).click();
    await expect(review).toHaveCount(0);
    const writes = await page.evaluate(() => (window as unknown as { __loginUx: { writes: { expected_revision: number; saved_login_ids: string[] }[] } }).__loginUx.writes);
    expect(writes).toEqual([expect.objectContaining({ expected_revision: 3, saved_login_ids: ["fixture-login"] })]);
    await sheet.getByRole("button", { name: labels["Back to Access"], exact: true }).click();
    await sheet.getByRole("button", { name: labels["Search details"], exact: true }).click();
    await sheet.getByRole("searchbox").fill("Work account");
    const machineLoginResult = sheet.getByRole("button", { name: /Work account.*Review workstation/ });
    await expect(machineLoginResult).toBeVisible();
    await machineLoginResult.click();
    await expect(sheet.getByRole("checkbox", { name: /Work account/ })).toBeFocused();
    await expect(page.locator("[data-sonner-toast]")).toHaveCount(0, { timeout: 8000 });
    await sheet.getByText(labels["Saved logins on this machine"], { exact: true }).scrollIntoViewIfNeeded();
    await page.screenshot({ path: testInfo.outputPath(`machine-logins-${scenario.width}-${scenario.language}.png`) });
    await sheet.getByText(labels["Switch to shared legacy access (advanced)"], { exact: true }).click();
    await sheet.getByRole("switch", { name: labels["I choose shared access and understand the risk of running commands."] }).check();
    await sheet.getByRole("button", { name: labels["Request approval for shared access"], exact: true }).click();
    await expect(sheet.getByText(labels["Approval requested. Review the request to continue."], { exact: true })).toBeVisible();
    await expect(sheet.getByRole("link", { name: labels["Review machine access approval"], exact: true })).toHaveAttribute("href", /c=fixture-conversation.*card=11111111-1111-4111-8111-111111111111/);
    const form = sheet.getByRole("form", { name: /Review workstation/ });
    await form.evaluate(element => { const scroll = element.closest(".assistant-scrollbar"); scroll?.scrollTo({ top: 0 }); });
    await page.screenshot({ path: testInfo.outputPath(`machine-owner-card-${scenario.width}-${scenario.language}.png`) });

    await page.evaluate(async () => {
      (window as unknown as { __loginUx: { loginsRevoked: boolean } }).__loginUx.loginsRevoked = true;
      await window.__nyxQueryClient!.invalidateQueries({ predicate: query => query.queryKey.includes("agents") });
    });
    const revoked = sheet.getByRole("checkbox", { name: /Work account/ });
    await expect(revoked).toBeChecked();
    await expect(revoked).toBeEnabled();
    const fileToolsName = await page.evaluate(async () => { const path = "/src/i18n/use-ui-translation.ts"; return (await import(path)).translateUi("File tools"); });
    await sheet.getByRole("checkbox", { name: fileToolsName, exact: true }).check();
    await expect(sheet.getByRole("button", { name: labels["Save changes"], exact: true })).toBeDisabled();
    await expect(sheet.getByText(labels["Remove saved logins that are no longer granted to this agent before saving machine changes."], { exact: true })).toBeVisible();
    await revoked.click();
    await expect(revoked).toHaveCount(0);
    await expect(sheet.getByRole("button", { name: labels["Save changes"], exact: true })).toBeEnabled();

  });
}

for (const width of [390, 1280]) {
  test(`Machine assignment and capability drafts save together without false conflicts at ${width}px`, async ({ page }) => {
    await page.setViewportSize({ width, height: 900 });
    const sheet = await openResearcherDetails(page);
    await page.evaluate(async () => {
      const { authStore } = window.__nyxApp!;
      const client = window.__nyxQueryClient!;
      const user = authStore.getState().user!;
      authStore.getState().setUser({ ...user, capabilities: { ...user.capabilities!, enabled_features: [...user.capabilities!.enabled_features, "assistant:machine-capabilities"] } });
      const off = { shell: false, files: false, browser: false, computer: false, developer_browser: false };
      const rows = ["Alpha", "Beta"].map(name => ({ node_id: `node-${name.toLowerCase()}`, name: `${name} workstation`, revision: 3,
        protocol_v2: true, can_edit: true, mode: "shared_legacy", legacy: false, saved_login_ids: null,
        capabilities: off, ceiling: { shell: true, files: true, browser: true, computer: true, developer_browser: true } }));
      const fixture = { rows, writes: [] as { kind: string; body: Record<string, unknown> }[], delay: false, conflict: false };
      (window as unknown as { __combinedMachine: typeof fixture }).__combinedMachine = fixture;
      let previous = globalThis.__nyxidAssistantHttpMock;
      const handler: NonNullable<typeof previous> = async request => {
        if (/\/agents\/[^/]+\/grants$/.test(request.endpoint) && request.init.method === "PUT") {
          fixture.writes.push({ kind: "grants", body: JSON.parse(String(request.init.body)) });
          fixture.rows = fixture.rows.map(row => ({ ...row, revision: row.revision + 1 }));
        }
        if (/\/agents\/[^/]+\/machines(?:\/node-alpha)?$/.test(request.endpoint)) {
          if (request.init.method === "PUT") {
            const body = JSON.parse(String(request.init.body));
            fixture.writes.push({ kind: "capabilities", body });
            if (body.expected_revision !== fixture.rows[0].revision) return Response.json({ error: "conflict", message: "Machine access changed" }, { status: 409 });
            fixture.rows = fixture.rows.map(row => ({ ...row, revision: row.revision + 1, ...(row.node_id === "node-alpha" ? { capabilities: body.capabilities } : {}) }));
          } else if (fixture.delay) await new Promise(resolve => setTimeout(resolve, 800));
          return Response.json(fixture.rows);
        }
        return previous?.(request);
      };
      Object.defineProperty(globalThis, "__nyxidAssistantHttpMock", {
        configurable: true,
        get: () => handler,
        set: (next: typeof previous) => { previous = next; },
      });
      // A request still under way would replace the machine below.
      await client.cancelQueries({ queryKey: ["nodes"] });
      client.setQueryDefaults(["nodes"], { staleTime: Infinity });
      client.setQueryData(["nodes"], [{ id: "node-beta", name: "Beta workstation", owner: { id: user.id, kind: "user", display_name: "Owner" }, machine: { shell: true }, is_connected: true }]);
      await client.invalidateQueries({ predicate: query => query.queryKey.includes("machine-access") });
    });
    await sheet.getByRole("tab", { name: "Access", exact: true }).click();
    await sheet.getByRole("checkbox", { name: /Beta workstation/ }).check();
    await sheet.getByRole("button", { name: /^Alpha workstation/ }).click();
    await sheet.getByRole("checkbox", { name: "File tools", exact: true }).check();
    await page.evaluate(() => {
      const fixture = (window as unknown as { __combinedMachine: { delay: boolean; conflict: boolean } }).__combinedMachine;
      fixture.delay = true;
      new MutationObserver(() => {
        if (document.body.textContent?.includes("Machine access changed while you were editing")) fixture.conflict = true;
      }).observe(document.body, { childList: true, subtree: true, characterData: true });
    });
    await sheet.getByRole("button", { name: "Save changes", exact: true }).click();
    const review = page.getByRole("dialog", { name: "Review changes", exact: true });
    await expect(review).toContainText("Beta workstation");
    await expect(review).toContainText("File tools");
    await review.getByRole("button", { name: "Save changes", exact: true }).click();
    await expect(review).toHaveCount(0);
    await expect(sheet.getByRole("region", { name: "Unsaved changes" })).toHaveCount(0);
    const result = await page.evaluate(() => (window as unknown as { __combinedMachine: { writes: { kind: string; body: Record<string, unknown> }[]; conflict: boolean } }).__combinedMachine);
    expect(result.writes.map(write => write.kind)).toEqual(["grants", "capabilities"]);
    expect(result.writes[1].body).toEqual({ expected_revision: 4, capabilities: { shell: false, files: true, browser: false, computer: false, developer_browser: false }, saved_login_ids: null });
    expect(result.conflict).toBe(false);
    await sheet.getByRole("button", { name: "Back to Access", exact: true }).click();
    await page.evaluate(async () => {
      const { router } = window.__nyxApp!;
      const previous = router.state.location.search as { agent?: string };
      await router.navigate({ to: "/assistant", search: { agent: previous.agent ?? "00000000-0000-4000-8000-000000000002", details: "grants", machine: "node-alpha", mock: 1 } });
    });
    await expect(page).toHaveURL(/machine=node-alpha/);
    await expect(page).toHaveURL(/c=/);
    await expect(sheet.getByRole("form", { name: "Alpha workstation capabilities" })).toBeVisible();
    await sheet.getByRole("button", { name: "Back to Access", exact: true }).click();
    await sheet.getByRole("tab", { name: "Overview", exact: true }).click();
    await sheet.getByRole("tab", { name: "Access", exact: true }).click();
    await expect(sheet.getByRole("form", { name: "Alpha workstation capabilities" })).toHaveCount(0);
    await expect(sheet.getByRole("button", { name: /^Alpha workstation/ })).toBeVisible();
  });
}

for (const layout of ["expanded", "rail", "mobile"] as const) {
  for (const kind of ["Personal agent", "Personal crew"] as const) {
    test(`Creation returns keyboard focus after ${kind} closes in the ${layout} sidebar`, async ({ page }) => {
      await page.setViewportSize({ width: layout === "mobile" ? 390 : 1280, height: 900 });
      await openAssistant(page, { faults: { nyxagentEnabled: true } });
      if (layout === "mobile") await page.getByRole("button", { name: "Open chats", exact: true }).click();
      if (layout === "rail") await page.getByRole("button", { name: "Hide sidebar", exact: true }).click();
      const trigger = page.getByRole("button", { name: "Create new agent", exact: true });
      await trigger.focus();
      await page.keyboard.press("Enter");
      await page.keyboard.press("Home");
      if (kind === "Personal crew") await page.keyboard.press("ArrowDown");
      await expect(page.getByRole("menuitem", { name: kind, exact: true })).toBeFocused();
      await page.keyboard.press("Enter");
      const dialog = page.getByRole("dialog", { name: kind === "Personal crew" ? "New crew" : "New agent", exact: true });
      await expect(dialog.getByRole("textbox", { name: "Name", exact: true })).toBeFocused();
      await page.keyboard.press("Escape");
      await expect(dialog).toHaveCount(0);
      await expect(trigger).toBeVisible();
      await expect(trigger).toBeFocused();
      if (layout !== "mobile") await expect.poll(() => page.evaluate(() => document.body.style.pointerEvents)).not.toBe("none");
    });
  }
}

for (const kind of ["Personal agent", "Personal crew"] as const) {
  test(`Creation keeps focus off the opener after ${kind} succeeds`, async ({ page }) => {
    await page.setViewportSize({ width: 1280, height: 900 });
    await openAssistant(page, { faults: { nyxagentEnabled: true } });
    const trigger = page.getByRole("button", { name: "Create new agent", exact: true });
    await trigger.focus();
    await page.keyboard.press("Enter");
    await page.getByRole("menuitem", { name: kind, exact: true }).focus();
    await page.keyboard.press("Enter");
    const dialog = page.getByRole("dialog", { name: kind === "Personal crew" ? "New crew" : "New agent", exact: true });
    await dialog.getByRole("textbox", { name: "Name", exact: true }).fill(kind === "Personal crew" ? "Keyboard crew" : "keyboard-agent");
    if (kind === "Personal agent") await dialog.getByRole("textbox", { name: "What should it do?", exact: true }).fill("Checks keyboard flow");
    await dialog.getByRole("button", { name: kind === "Personal crew" ? "Create crew" : "Create keyboard-agent", exact: true }).focus();
    await page.keyboard.press("Enter");
    await expect(page).toHaveURL(kind === "Personal crew" ? /g=nyxg-[a-f0-9]{32}/ : /c=nyxa-[a-f0-9]{32}/);
    await expect(dialog).toHaveCount(0);
    await expect.poll(() => page.evaluate(() => document.body.style.pointerEvents)).not.toBe("none");
    // Let the delayed modal autofocus complete before checking that it stayed in chat.
    await page.evaluate(() => new Promise<void>(resolve => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(() => resolve())))));
    await expect(trigger).not.toBeFocused();
    await expect.poll(() => page.evaluate(() => document.activeElement === document.body || document.activeElement?.matches("[data-composer-textbox]"))).toBe(true);
  });
}
