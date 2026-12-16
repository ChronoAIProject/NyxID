import { expect, test } from "@playwright/test";
import { openAssistant, sendMessage } from "./helpers";

test("an interrupted reply resumes without another send", async ({ page }) => {
  await openAssistant(page, { faults: { nyxagentEnabled: true, progressStallMs: 30_000 } });
  await page.evaluate(() => {
    const original = globalThis.__nyxidAssistantHttpMock!;
    const requests: string[] = [];
    let resume = "";
    const frame = (event: object) => `data: ${JSON.stringify(event)}\n\n`;
    const delta = (cursor: number, text: string) => frame({ event: "block.delta", cursor, block_id: "b", text });
    globalThis.__nyxidAssistantHttpMock = async (request) => {
      const { endpoint, init } = request;
      if (endpoint === resume || endpoint.endsWith("/turns")) {
        requests.push(`${init.method} ${endpoint}`);
        document.body.dataset.turnRequests = JSON.stringify(requests);
      }
      if (endpoint === resume) {
        return new Response(new ReadableStream({
          start(controller) {
            const encoder = new TextEncoder();
            controller.enqueue(encoder.encode(delta(5, "middle ") + delta(6, "caught up ")));
            setTimeout(() => controller.enqueue(encoder.encode(delta(7, "live"))), 150);
          },
        }), { headers: { "content-type": "text/event-stream" } });
      }
      const response = await original(request);
      if (!endpoint.endsWith("/turns") || !response?.body) return response;
      const reader = response.body.getReader();
      const status = JSON.parse(new TextDecoder().decode((await reader.read()).value).slice(6));
      const { turn_id, conversation_id } = status;
      resume = `/assistant/nyxagent/conversations/${conversation_id}/turns/${turn_id}/events?after_cursor=4`;
      return new Response([
        frame({ ...status, cursor: 1 }),
        frame({ event: "message.started", cursor: 2, message_id: "a", role: "assistant" }),
        frame({ event: "block.started", cursor: 3, message_id: "a", block_id: "b",
          index: 0, block: { type: "text", block_id: "b", text: "" } }),
        delta(4, "prefix "),
      ].join(""), { headers: { "content-type": "text/event-stream", "X-NyxID-Turn-Id": turn_id } });
    };
  });
  await sendMessage(page, "Describe the progress.");
  await expect(page.getByText("prefix middle caught up live", { exact: true })).toBeVisible();
  const calls = await page.locator("body").getAttribute("data-turn-requests");
  expect(JSON.parse(calls!)).toEqual([
    "POST /assistant/nyxagent/turns",
    expect.stringMatching(/^GET .*\/events\?after_cursor=4$/),
  ]);
});
