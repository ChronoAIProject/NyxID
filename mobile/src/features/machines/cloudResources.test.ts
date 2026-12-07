import assert from "node:assert/strict";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { hookHarness } from "../assistant/assistantHookTestHarness";

const sandbox = {
  id: "fixture-sandbox",
  label: "Synthetic",
  admission_state: "associated",
  observation_state: "paused",
};

function fixture(pages: unknown[]) {
  const paths: string[] = [];
  const harness = hookHarness({
    "../../lib/api/http": {
      requestJson: async (path: string) => {
        paths.push(path);
        return pages.shift();
      },
    },
  });
  const module = harness.load(
    fileURLToPath(new URL("./cloudResources.ts", import.meta.url)),
  );
  return { ...(module as unknown as typeof import("./cloudResources")), paths };
}

test("sandbox discovery follows exact cursors and projects only display data", async () => {
  const api = fixture([
    {
      sandboxes: [{ ...sandbox, other: "ignored" }],
      next_cursor: "next&cursor",
      conflict: false,
      inventory_complete: true,
    },
    {
      sandboxes: [{ ...sandbox, observation_state: "ready" }],
      next_cursor: null,
      conflict: false,
      inventory_complete: true,
    },
  ]);
  const result = await api.listCloudSandboxes();
  assert.deepEqual(
    Array.from(result.sandboxes, (item) => item.observation_state),
    ["ready"],
  );
  assert.equal(result.complete, true);
  assert.equal(
    api.paths[1],
    "/assistant/nyxagent/sandboxes?cursor=next%26cursor",
  );
  assert.equal(
    api.sandboxWebPath(result.sandboxes[0]!.id),
    "/assistant/sandboxes/fixture-sandbox",
  );
  assert.equal(api.sandboxWebPath(), "/assistant/sandboxes");
});

test("conflicting and repeated sandbox pages cannot present an authoritative empty list", async () => {
  const base = { sandboxes: [], conflict: false, inventory_complete: true };
  for (const pages of [
    [{ ...base, conflict: true }],
    [{ ...base, inventory_complete: false }],
    [
      { ...base, next_cursor: "same" },
      { ...base, next_cursor: "same" },
    ],
  ]) {
    assert.equal((await fixture(pages).listCloudSandboxes()).complete, false);
  }
});
