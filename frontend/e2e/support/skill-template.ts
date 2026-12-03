import { expect, type Page } from "@playwright/test";
import packages from "../../../shared/nyxbot-skill-templates.json" with { type: "json" };
export const research = {
  slug: "research-paper-writing-rigor",
  skillId: "a22344ff-4cf3-4ea7-a22e-2f0f98792c10",
  version: "2.0",
  sha256: "0820b8532ad9601d32749207469ebaaf15d66c49d5a077051f69a47ca845ad0e",
};
export const claims = {
  slug: "research-claim-fidelity-reviewer",
  skillId: "be585a18-7c28-45e3-a8f4-e098904e3304",
  version: "0.1",
  sha256: "585d20211e65ae72f52c7d02f5b3517c121a927b313f4a08a059b99a403dcf27",
};
export const owner = "d4f5a6b7-c8d9-4e0f-a1b2-c3d4e5f60718";
export const agentId = "11111111-1111-4111-8111-111111111111";
export const threadId = "nyxa-01010101010101010101010101010101";
export const now = "2026-01-01T00:00:00Z";
export const limits = {
  skip_destructive_confirmation: false,
  max_live_subagents: 8,
  max_concurrent_subagent_turns: 3,
  max_live_subagents_limit: 16,
  max_concurrent_subagent_turns_limit: 8,
};
export const other = {
  source: "ornn",
  skill_id: "22222222-2222-4222-8222-222222222222",
  name: "another-skill",
  version: "1.0",
  sha256: "b".repeat(64),
  dependencies: [],
  disabled: false,
};
export const pin = {
  ...other,
  skill_id: research.skillId,
  name: research.slug,
  version: research.version,
  sha256: research.sha256,
};

export async function fixture(page: Page, options: {
  skillset?: boolean;
  catalogStatus?: "empty" | "unavailable";
  overviewDetails?: string;
  historyCount?: number;
  attachment?: "attached" | "different_pin" | "capacity_full";
  startReadiness?: boolean;
  startGate?: Promise<void>;
  signedIn?: boolean;
  callbackPath?: string;
  confirmName?: boolean;
  pauseAtProvider?: boolean;
  unavailable?: boolean;
  conflict?: boolean;
  badPreview?: boolean;
  launchError?: number;
  loseLaunchResponse?: boolean;
  queued?: boolean;
  outline?: boolean;
  skillCount?: number;
  existing?: Partial<typeof pin>;
  profileGate?: Promise<void>;
} = {}) {
  let signedIn = options.signedIn ?? true;
  let catalogStatus = options.catalogStatus;
  let currentOwner = owner;
  let attachments = 0;
  const skillsets: unknown[] = [];
  const setReference = (slug: string) => ({ source: "ornn", skillset_id: "30000000-0000-4000-8000-000000000001", name: `fixture-${slug}`, version: "1.0", digest: "a".repeat(64), instructions_sha256: "b".repeat(64), direct_member_ids: [research.skillId, claims.skillId], closure: [research, claims].map((pin) => ({ source: "ornn", skill_id: pin.skillId, name: pin.slug, version: pin.version, sha256: pin.sha256 })) });
  if (options.attachment === "attached") skillsets.push(setReference(research.slug));
  let displayName = "Owner";
  const revision = 2;
  let conflict = options.conflict;
  const badPreview = options.badPreview;
  let launchError = options.launchError;
  let launched: { slug: string; state: "queued" | "admitted" | "cancelled" } | undefined;
  let loseLaunchResponse = options.loseLaunchResponse;
  const launches: { slug: string; setupId: string }[] = [];
  let skills = [other, ...(options.existing ? [{ ...pin, ...options.existing }] : [])];
  if (options.skillCount) {
    skills = Array.from({ length: options.skillCount }, (_, index) => ({
      ...other,
      skill_id: `22222222-2222-4222-8222-${String(index).padStart(12, "0")}`,
    }));
  }
  const writes: { expected_revision: number; skills: typeof skills }[] = [];
  const turns: { agent_id?: string; conversation_id?: string; text: string }[] = [];
  const agentReads: string[] = [];
  const previewRequests: [string | null, string | null][] = [];
  const socialRequests: URL[] = [];
  const agent = {
    id: agentId,
    name: "NyxBot",
    kind: "nyxbot",
    status: "idle",
    owner_id: owner,
    owner_kind: "person",
    created_at: now,
    last_active_at: now,
  };
  const conversation = {
    id: threadId,
    title: "Template chat",
    model: "test-model",
    created_at: now,
    last_message_at: now,
    message_count: 2 + (options.historyCount ?? 0),
    pending_acknowledgements: 0,
    active_turn: null,
    context_reset_at: null,
    agent,
    role: "orchestrator",
  };
  const publishedReply = 'data: {"event":"turn.completed","cursor":1,"turn_id":"turn-template","status":"completed","error":null}\n\n';
  // Exercise the browser HTTP boundary instead of the default assistant fixture.
  await page.addInitScript(() => Object.assign(window, {
    __nyxidAssistantHttpFixtureWorld: { handler: () => undefined },
  }));
  await page.route("**/api/v1/**", async (route) => {
    const request = route.request();
    const url = new URL(request.url());
    const path = url.pathname.replace(/^\/api\/v1/, "");
    const ok = (json: unknown) => route.fulfill({ json });
    if (path === "/auth/logout") { signedIn = false; return route.fulfill({ status: 204 }); }
    if (path === "/users/me") await options.profileGate;
    if (path === "/users/me" && signedIn) {
      if (request.method() === "PUT") displayName = request.postDataJSON().display_name;
      return ok({
        id: currentOwner,
        email: "owner@example.com",
        display_name: displayName,
        social_provider: options.confirmName ? "google" : null,
        capabilities: { enabled_features: options.unavailable ? [] : ["assistant:nyxagent-engine"] },
      });
    }
    if (path === "/users/me" || path === "/auth/refresh") {
      return route.fulfill({ status: 401, json: { error: "unauthorized", error_code: 1001, message: "Sign in" } });
    }
    if (path === "/public/config") {
      return ok({ social_providers: ["google"], invite_code_required: true, email_auth_enabled: false });
    }
    if (path === "/auth/social/google") {
      if (request.method() === "POST") {
        const body = request.postDataJSON();
        expect(body.invite_code).toBe("TEST-1234");
        expect(body.return_to).toContain("/assistant?");
        const authorization = new URL(url);
        authorization.search = new URLSearchParams(body).toString();
        return ok({ authorization_url: authorization.href });
      }
      socialRequests.push(url);
      if (options.pauseAtProvider) {
        return route.fulfill({ contentType: "text/html", body: "<h1>Provider sign-in</h1>" });
      }
      signedIn = true;
      const returnTo = url.searchParams.get("return_to") ?? "/";
      const destination = options.confirmName
        ? `/register?${new URLSearchParams({ confirm_name: "provider", return_to: returnTo })}`
        : options.callbackPath ?? returnTo;
      return route.fulfill({ status: 302, headers: { location: destination } });
    }
    // TEST DATA ONLY: these HTTP fixtures exercise dynamic catalog presentation;
    // source eligibility is proved separately through the compiled local stack.
    if (path === "/public/skill-templates" || path === "/assistant/nyxagent/skill-templates") {
      if (catalogStatus === "empty") return ok([]);
      if (catalogStatus === "unavailable") return route.fulfill({ status: 503, json: { error: "service_pool_infrastructure_unavailable", error_code: 1006, message: "Unavailable" } });
      const categories = ["research", "research", "communications", "communications", "operations", "operations", "engineering"];
      return ok(Object.entries(packages).map(([slug, entry], index) => ({
        slug, kind: options.skillset ? "skillset" : "skill", category: categories[index], featured: index === 4, rank: index,
        binding_revision: 7, freshness: "fresh",
        projection: { name: slug, description: options.skillset ? "Fixture Ornn only" : "Published skill", outline_available: Boolean(options.skillset || options.outline), overview: null, needs: null, produces: null, member_count: options.skillset ? 2 : 0, transitive_count: 0 },
        locales: { en: { title: entry.title, summary: options.skillset ? "Fixture Ornn only" : "Published skill", inputs: [{ label: "TEST FIXTURE input", help: "Controlled browser data only" }], output: "TEST FIXTURE result" } },
      })));
    }
    const overview = /^\/assistant\/nyxagent\/skill-templates\/([^/]+)\/overview$/.exec(path);
    if (overview) {
      const slug = overview[1] as keyof typeof packages;
      const entry = packages[slug];
      if (!entry) return route.fulfill({ status: 404, json: {} });
      const launch = launched ? { conversation_id: threadId, state: launched.state === "admitted" ? "settled" : launched.state } : null;
      if (options.skillset) return ok({
        kind: "skillset", binding_revision: 7, template: { slug, title: entry.title }, reference: setReference(slug),
        description: "Fixture Ornn only", author: { kind: "platform", name: "NyxBot Skills" },
        instructions: "Fixture master instructions", outline: {
          overview: "Fixture author-written overview: review supplied material and deliver a grounded result.",
          steps: [{ id: "step-1", title: "Agree the source", text: "Ask for the source and intended result.", asks_you: true }, { id: "step-2", title: "Review and deliver", text: "Use the review member and provide the result.", uses: setReference(slug).closure[0], asks_you: false }],
          needs: "Source material", produces: "A grounded review",
        }, details: options.overviewDetails ?? "## Details\nFixture full procedure.\n\n## Delivery\nKeep this final author section visible.",
        members: setReference(slug).closure.map((pin) => ({ skill_id: pin.skill_id, name: pin.name, version: pin.version, description: "Fixture member purpose" })),
        transitive_count: 1, attachment: { state: options.attachment ?? (skillsets.length ? "attached" : "not_attached"), agent_id: agentId }, launch,
      });
      previewRequests.push([entry.skillId, entry.version]);
      return ok({kind:"skill",binding_revision:7,template:{slug,title:entry.title},reference:{...pin,skill_id:entry.skillId,name:slug,version:entry.version,sha256:entry.sha256},description:"Published skill",size_bytes:400,launch,
        ...(options.outline ? {outline:{overview:"Review the argument before polishing the prose.",steps:[{id:"argument",title:"Inspect the argument",text:"Identify missing evidence.",asks_you:true}]},author:{kind:"person",name:"Research Team"}} : {})});
    }
    if (path === "/assistant/nyxagent/skills/catalog") {
      const skill = url.searchParams.get("skill");
      const version = url.searchParams.get("version");
      previewRequests.push([skill, version]);
      const template = [research, claims].find((entry) => entry.skillId === skill && entry.version === version);
      if (!template) return route.fulfill({ status: 404, json: {} });
      const sha256 = badPreview ? other.sha256 : template.sha256;
      return ok({
        reference: { ...pin, skill_id: template.skillId, name: template.slug, version, sha256 },
        description: "Published skill",
        size_bytes: 400,
        ...(options.outline ? {
          outline: {
            overview: "Review the argument before polishing the prose.",
            steps: [{ id: "argument", title: "Inspect the argument", text: "Identify missing evidence.", asks_you: true }],
          },
          author: { kind: "person", name: "Research Team" },
        } : {}),
      });
    }
    if (path === "/assistant/nyxagent/agents") {
      agentReads.push(path);
      return ok({ agents: [agent], limits });
    }
    if (path === "/assistant/nyxagent/settings") return ok(limits);
    if (path === "/assistant/nyxagent/agents/activity") return ok({ agents: [] });
    if (path === `/assistant/nyxagent/agents/${agentId}/skills`) {
      if (request.method() === "PUT") writes.push(request.postDataJSON());
      return ok({ revision, skills, metadata: {}, skillsets, skillset_metadata: {} });
    }
    const launch = /^\/assistant\/nyxagent\/skill-templates\/([^/]+)\/start$/.exec(path);
    if (launch) {
      expect(request.method()).toBe("POST");
      const body = request.postDataJSON();
      expect(body).toEqual({ setup_id: expect.stringMatching(/^[0-9a-f]{32}$/), observed_binding_revision: 7 });
      launches.push({ slug: launch[1], setupId: body.setup_id });
      if (options.skillset && options.startReadiness) return route.fulfill({ status:503,json:{error:"security_readiness_unavailable",error_code:12900,message:"Temporarily unavailable"} });
      if (options.skillset && !skillsets.length && options.attachment !== "attached") {skillsets.push(setReference(launch[1]));attachments++;}
      if (conflict || options.existing?.disabled || options.existing?.version || skills.length >= 16) {
        conflict = false;
        return route.fulfill({ status: 409, json: { error: "conflict", error_code: 1005, message: "Skills changed", details: { reason: "skills_revision_conflict" } } });
      }
      if (badPreview) {
        return route.fulfill({ status: 400, json: {
          error: "validation_error", error_code: 1003, message: "Package mismatch",
          details: { reason: "pinned_version_mismatch" },
        } });
      }
      if (launchError) {
        const status = launchError;
        launchError = undefined;
        return route.fulfill({ status, json: { error: "unavailable", error_code: 1005, message: "Launch unavailable", ...(status === 403 ? {details: {reason: "ornn_principal_denied"}} : {}) } });
      }
      launched ??= { slug: launch[1], state: options.queued ? "queued" : "admitted" };
      if (options.startGate) await options.startGate;
      if (loseLaunchResponse) {
        loseLaunchResponse = false;
        return route.abort("failed");
      }
      return ok({ id: threadId });
    }
    if (path === `/assistant/nyxagent/conversations/${threadId}/stop`) {
      if (launched?.state === "queued") launched.state = "cancelled";
      return route.fulfill({ status: 204 });
    }
    if (path === "/assistant/nyxagent/turns") {
      turns.push(request.postDataJSON());
      return route.fulfill({
        headers: { "Content-Type": "text/event-stream", "X-NyxID-Conversation-Id": threadId },
        body: publishedReply,
      });
    }
    if (path === `/assistant/nyxagent/conversations/${threadId}`) {
      return ok({
        conversation: { ...conversation, ...(options.skillset ? {gallery_skillset:launched} : {gallery_skill:launched}), pending_events: launched?.state === "queued" ? 1 : 0 },
        before_seq: null,
        messages: (launched && launched.state !== "admitted" ? [] : [
          ...Array.from({ length: options.historyCount ?? 0 }, (_, index) => ({ id: `history-${index}`, seq: index + 1, turn_id: `history-turn-${index}`, role: "assistant", text: `Earlier fixture result ${index + 1}: retained history before this workflow reply.`, created_at: now, status: "completed", error_code: null })),
          { id: "message-opening", seq: 1, turn_id: "turn-template", role: launched ? "event" : "user",
            text: launched ? "- Started a skill from the NyxBot template gallery." : "Earlier question",
            created_at: now, status: "completed", error_code: null },
          { id: "message-reply", seq: 2, turn_id: "turn-template", role: "assistant", text: options.skillset ? "Please share the source for this fixture workflow." : "Please share your draft.", created_at: now, status: "completed", error_code: null },
          ...(options.skillset && turns.length ? [
            { id:"message-input",seq:3,turn_id:"turn-input",role:"user",text:turns[0].text,created_at:now,status:"completed",error_code:null },
            { id:"message-output",seq:4,turn_id:"turn-input",role:"assistant",text:"Fixture delivered review.",created_at:now,status:"completed",error_code:null },
          ] : []),
        ]).map((message, index) => ({ ...message, seq: index + 1 })),
      });
    }
    if (path === "/assistant/nyxagent/conversations") {
      return ok({ conversations: turns.length || (options.skillset && launched) ? [conversation] : [], next_cursor: null });
    }
    if (path === "/assistant/nyxagent/groups") return ok({ groups: [] });
    if (path === "/assistant/nyxagent/onboarding") return ok({ show_intro: true });
    return route.fulfill({ status: 404, json: {} });
  });
  return { restoreCatalog: () => { catalogStatus = undefined; }, agentReads, previewRequests, socialRequests, writes, turns, launches, attachments: () => attachments, skillsets, switchAccount: () => { currentOwner = "e4f5a6b7-c8d9-4e0f-a1b2-c3d4e5f60718"; launched = undefined; skillsets.length = 0; }, restoreSession: () => { signedIn = true; } };
}

