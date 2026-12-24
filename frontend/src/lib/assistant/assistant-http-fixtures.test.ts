import { describe, expect, it } from "vitest";
import { AssistantHttpFixtureWorld } from "./assistant-http-fixtures";

describe("assistant HTTP fixture world", () => {
  it("keeps NyxAgent available without serving retired chat routes", async () => {
    const world = new AssistantHttpFixtureWorld();
    const models = await world.handler({ endpoint: "/assistant/nyxagent/models", init: {} });
    expect(models?.ok).toBe(true);
    expect(await world.handler({ endpoint: "/assistant/chat", init: { method: "POST" } })).toBeUndefined();
    expect(await world.handler({ endpoint: "/assistant/conversations", init: {} })).toBeUndefined();
  });
});
