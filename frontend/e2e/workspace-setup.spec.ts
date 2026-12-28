import { expect, test } from "@playwright/test";
import { composerInput, openAssistant, sendMessage } from "./helpers";

for (const width of [1440, 390]) {
  for (const limit of [false, true]) {
    const state = limit ? "limit" : "created";
    test(`completed setup keeps the chat and its actions in view (${state}, ${width}px)`, async ({ page }, testInfo) => {
      await page.setViewportSize({ width, height: 844 });
      await page.route(/^https?:\/\/(?!localhost:)/, route => route.abort());
      await openAssistant(page, { faults: { nyxagentEnabled: true } });
      await sendMessage(page, "Remember the release is on Friday.");
      await expect(page.getByText("Noted. I will remember that.")).toBeVisible();
      await sendMessage(page, "Use GitHub");
      await expect(page.getByText("Repository lookup succeeded.")).toBeVisible();
      await page.evaluate(pending => {
        const { authStore } = window.__nyxApp!;
        const user = authStore.getState().user!;
        const original = globalThis.__nyxidAssistantHttpMock!;
        const id = "66973522-e335-4028-98a3-ebeb9f9ee537";
        const workspace = "wsp_00000000000000000000000000";
        const plan = {
          name: "Release team", goal: "Prepare the release notes", key_prefix: "RT", coordinator: "chief",
          agents: [
            { ref: "chief", kind: "nyxbot", id: "own", job: "Coordinate" },
            { ref: "writer", kind: "connected", job: "Write the notes", name: "Writer" },
          ], departments: [],
        };
        const empty = { services: [], machines: [], skills: [] };
        const card = {
          proposal_id: id, conversation_id: "", turn_id: "setup", version: 1, current_version: 1,
          digest: "server", status: "approved", expires_at: new Date(Date.now() + 600000).toISOString(),
          plan, can_approve: false, changes: [], confirmed_agents: ["chief", "writer"],
          audience: { id: user.id, name: "Only you" }, payer: user.id,
          agents: plan.agents.map(a => ({
            ...a, id: a.id ?? null, name: a.name ?? "NyxBot", ready: true, existing: empty, added: empty,
            payer: user.id, assigners: a.id ? [] : ["chief"],
          })),
          progress: { status: "complete", workspace_id: workspace, start_goal: false, steps: [
            { kind: "workspace", index: null, status: "done" },
            { kind: "register", index: 1, status: "done", computer_agent: "agt_00000000000000000000000000" },
          ] },
        };
        globalThis.__nyxidAssistantHttpMock = request => {
          const url = new URL(request.endpoint, location.origin);
          if (url.pathname.endsWith("/workspaces/proposals")) {
            card.conversation_id = url.searchParams.get("conversation_id")!;
            return Response.json({ proposals: [card], settings_button: pending ? "settings-" + id : undefined });
          }
          if (url.pathname.endsWith("/proposals/" + id)) return Response.json(card);
          if (url.searchParams.get("view") === "start_limit") return Response.json({
            name: plan.name, workspace, conversation: card.conversation_id, button: true,
            previous: 30, starts: 50, seconds: 86400,
          });
          if (request.init.method === "POST" && request.endpoint.includes("/workspaces")) {
            pending = false;
            return Response.json({ ok: true });
          }
          return original(request);
        };
        authStore.setState({ user: { ...user, capabilities: { ...user.capabilities,
          enabled_features: [...(user.capabilities?.enabled_features ?? []), "assistant:workspace-setup", "assistant:workspaces", "assistant:guild"],
        } } });
      }, limit);
      const card = page.getByRole("article", { name: "Workspace proposal" });
      const details = card.getByRole("button", { name: "View setup" });
      const change = page.getByRole("button", { name: "Change start limit" });
      await expect(card.getByText("Workspace created")).toBeVisible();
      await expect(card.getByRole("link", { name: "Open workspace" })).toBeVisible();
      await expect(card.getByRole("button", { name: /Connect your computer/ })).toBeVisible();
      await expect(limit ? change : details).toBeInViewport({ ratio: 1 });
      await expect(composerInput(page)).toBeInViewport();
      expect((await card.boundingBox())!.height).toBeLessThan(160);
      const bottom = (await (limit ? change : details).boundingBox())!;
      expect(bottom.y + bottom.height).toBeLessThan((await composerInput(page).boundingBox())!.y);
      if (limit) expect((await card.boundingBox())!.y).toBeLessThan(bottom.y);
      await page.screenshot({ path: testInfo.outputPath(`setup-${state}-${width}.png`), animations: "disabled" });
      if (limit) {
        await change.click();
        const receipt = page.getByText("Start limit changed.");
        await expect(receipt).toBeInViewport({ ratio: 1 });
        await sendMessage(page, "Manage my account");
        await expect(receipt).toHaveCount(0);
      } else {
        await details.press("Enter");
        await expect(page.getByRole("dialog").getByText("Prepare the release notes")).toBeVisible();
        await page.keyboard.press("Escape");
        await expect(details).toBeFocused();
      }
    });
  }
}
