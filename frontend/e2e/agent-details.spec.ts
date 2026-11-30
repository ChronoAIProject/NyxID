import { expect, test, type Page } from "@playwright/test";
import { openAssistant } from "./helpers";

test.beforeEach(async ({ page }) => {
  await page.route("**/api/v1/assistant/nyxagent/machines?**", route => route.fulfill({ json: [] }));
  await page.route("**/api/v1/triggers", (route) => route.fulfill({ json: { triggers: [] } }));
  await page.route("**/api/v1/assistant/nyxagent/cma-sessions?**", (route) => route.fulfill({ json: { sessions: [], connections: [], next_cursor: null } }));
});

async function openResearcherDetails(page: Page) {
  await openAssistant(page, { faults: { nyxagentEnabled: true } });
  await page.getByRole("region", { name: "Your agents" }).getByRole("button", { name: "Chat with researcher" }).click();
  await page.getByRole("button", { name: "Agent details", exact: true }).and(page.getByTitle("Agent details", { exact: true })).click();
  return page.getByRole("dialog", { name: "Agent details" });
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
    await page.getByRole("button", { name: "Agent details", exact: true }).and(page.getByTitle("Agent details", { exact: true })).click();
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
      const fixture = (window as unknown as { __machineUx: { machine: { revision: number }; failed: boolean } }).__machineUx;
      fixture.failed = false;
      fixture.machine.revision = 4;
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
    expect(writes).toEqual([{ expected_revision: 4, capabilities: { ...off, files: true }, saved_login_ids: null }]);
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
      const fixture = { machine: initial, writes: [] as unknown[], context: [] as unknown[] };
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
          if (data.agent) return Response.json({ ...data, agent: { ...data.agent, logins: ["fixture-login"] } });
        }
        return response;
      };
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
      return Object.fromEntries(["Back to Access", "Agent details", "Saved logins on this machine", "None allowed on this machine", "Changing saved logins on a separated machine resets its browser profile and signs out existing browser sessions.", "Save changes", "Review changes", "Saved logins", "Switch to shared legacy access (advanced)", "I explicitly choose shared legacy access and acknowledge this warning.", "Request shared legacy owner approval", "Open owner approval card"].map(key => [key, translateUi(key)]).concat([["Search details", translateUi("Search {{agent}} agent details", { agent: "researcher" })]]));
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
    await sheet.getByRole("switch", { name: labels["I explicitly choose shared legacy access and acknowledge this warning."] }).check();
    await sheet.getByRole("button", { name: labels["Request shared legacy owner approval"], exact: true }).click();
    await expect(sheet.getByRole("link", { name: labels["Open owner approval card"], exact: true })).toHaveAttribute("href", /c=fixture-conversation.*card=11111111-1111-4111-8111-111111111111/);
    const form = sheet.getByRole("form", { name: /Review workstation/ });
    await form.evaluate(element => { const scroll = element.closest(".assistant-scrollbar"); scroll?.scrollTo({ top: 0 }); });
    await page.screenshot({ path: testInfo.outputPath(`machine-owner-card-${scenario.width}-${scenario.language}.png`) });
  });
}
