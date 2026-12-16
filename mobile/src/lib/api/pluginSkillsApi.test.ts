import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";
import { runInNewContext } from "node:vm";
import test from "node:test";
import ts from "typescript";
import type { pluginSkillsApi } from "./pluginSkillsApi";

type Options = {
  method?: string;
  body?: unknown;
  authorityGuard?: () => void;
  retryOnAuthFailure?: boolean;
};

function loadApi(requestJson: (path: string, options?: Options) => Promise<unknown>) {
  const filename = fileURLToPath(new URL("./pluginSkillsApi.ts", import.meta.url));
  const require = createRequire(filename);
  const output = ts.transpileModule(readFileSync(filename, "utf8"), {
    compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022 },
  }).outputText;
  const exports: Record<string, unknown> = {};
  runInNewContext(output, {
    exports,
    require: (name: string) => name === "./http" ? { requestJson } : require(name),
  }, { filename });
  return exports.pluginSkillsApi as typeof pluginSkillsApi;
}

const agent = "11111111-1111-4111-8111-111111111111";
const proposal = "22222222-2222-4222-8222-222222222222";
const pin = {
  source: "ornn" as const,
  skill_id: "33333333-3333-4333-8333-333333333333",
  name: "checklist",
  version: "1.0",
  sha256: "a".repeat(64),
};
const base = `/assistant/nyxagent/agents/${agent}`;
const status = { available: true, can_maintain: true, org_owned: false };
const skills = { agent_id: agent, revision: 7, skills: [pin], metadata: {} };

test("opening a skill draft sends the exact displayed pin to the editor-only route", async () => {
  const calls: { path: string; options?: Options }[] = [];
  const guard = () => {};
  const api = loadApi(async (path, options) => {
    calls.push({ path, options });
    if (path === `${base}/learning`) return status;
    if (path === `${base}/skills`) return skills;
    return { proposal_id: proposal };
  });
  assert.equal((await api.startDraft(agent, pin, guard)).proposal_id, proposal);
  const write = calls.find(({ options }) => options?.method === "POST")!;
  assert.equal(write.path, `${base}/skills/${pin.skill_id}/draft`);
  assert.deepEqual(JSON.parse(JSON.stringify(write.options!.body)), {
    expected_revision: 7, version: pin.version, sha256: pin.sha256,
  });
  assert.equal(write.options!.authorityGuard, guard);
  assert.equal(write.options!.retryOnAuthFailure, false);
  assert.equal(calls.length, 3);
});

test("an unavailable editor never falls back to the publication-capable improve route", async () => {
  const calls: string[] = [];
  const unavailable = new Error("editor route unavailable");
  const api = loadApi(async (path) => {
    calls.push(path);
    if (path === `${base}/learning`) return status;
    if (path === `${base}/skills`) return skills;
    throw unavailable;
  });
  await assert.rejects(api.startDraft(agent, pin, () => {}), (error) => error === unavailable);
  assert.deepEqual(calls, [
    `${base}/learning`, `${base}/skills`, `${base}/skills/${pin.skill_id}/draft`,
  ]);
});

test("draft creation refuses an unavailable personal owner or changed exact pin", async () => {
  for (const authority of [
    { ...status, available: false },
    { ...status, can_maintain: false },
    { ...status, org_owned: true },
    status,
  ]) {
    const writes: string[] = [];
    const api = loadApi(async (path, options) => {
      if (options?.method === "POST") writes.push(path);
      if (path === `${base}/learning`) return authority;
      return { ...skills, skills: [{ ...pin, version: "2.0" }] };
    });
    await assert.rejects(api.startDraft(agent, pin, () => {}));
    assert.deepEqual(writes, []);
  }
});

test("saving uses the editor-only revision-fenced endpoint without an automatic retry", async () => {
  const calls: { path: string; options?: Options }[] = [];
  const draft = {
    schema_version: 1 as const, kind: "improve" as const,
    name: pin.name, description: "Review the checklist", skill_md: "# Updated checklist",
    files: [], base_skill: pin, rationale: "", safety_notes: "",
  };
  const guard = () => {};
  const api = loadApi(async (path, options) => {
    calls.push({ path, options });
    return { status: "updated" };
  });
  await api.saveDraft(agent, proposal, 4, draft, guard);
  assert.equal(calls.length, 1);
  assert.equal(calls[0]!.path, `${base}/learning/proposals/${proposal}/draft`);
  assert.equal(calls[0]!.options!.method, "PUT");
  assert.deepEqual(JSON.parse(JSON.stringify(calls[0]!.options!.body)), { revision: 4, draft });
  assert.equal(calls[0]!.options!.authorityGuard, guard);
  assert.equal(calls[0]!.options!.retryOnAuthFailure, false);
});
