import { counter } from "./assistant_workspaces";
import { z } from "zod";
import { workspaceQuestionPath } from "@/lib/assistant/workspace-question";
import { nyxAgentAccessModeSchema as mode } from "./assistant-nyxagent";

export const assignment = z.enum(["owner", "department", "workspace"]);
export const tools = z.enum(["off", "read", "read_and_create"]);
export type Assignment = z.infer<typeof assignment>;
const id = z.string().min(1);
const named = z.object({ id, name: z.string() });
const kind = z.enum(["nyxbot", "specialist", "new_specialist", "connected", "cma", "workspace_agent"]);
const ref = z.string().regex(/^[A-Za-z0-9_-]{1,40}$/);
const version = z.number().int().positive();

// Only the closed editable plan goes back to the server. Never round-trip
// resolved names, permissions, readiness, or other authority snapshots.
const agent = z.strictObject({
  ref, kind, job: id, instructions: id.refine(text => Array.from(text).length <= 8000).optional(), id: id.optional(), name: id.optional(),
  mode: mode.optional(), model: id.optional(), access: assignment.optional(), department_id: id.optional(),
  tools: tools.optional(),
  services: z.array(z.strictObject({ id, endpoint_ids: z.array(id).min(1).optional() })).default([]),
  skill_ids: z.array(id).default([]), machine_ids: z.array(id).default([]),
});
const plan = z.strictObject({
  workspace_id: z.string().regex(/^wsp_[0-7][0-9a-hjkmnp-tv-z]{25}$/).optional(),
  name: z.string().default(""), key_prefix: z.string().default(""), organization_id: id.nullish(), goal: z.string(), coordinator: z.union([ref,z.literal("")]).default(""),
  agents: z.array(agent).min(1).max(32),
  departments: z.array(z.strictObject({ name: id, lead: ref, agents: z.array(ref), description: z.string().optional(), instructions: z.string().optional() })).max(16),
});

const diagram = z.strictObject({
  name: z.string(), key_prefix: z.string(), coordinator: z.string(),
  agents: z.array(z.strictObject({
    ref, title: z.string(), kind: z.enum(["nyxbot", "connected", "specialist"]),
    name: z.string().optional(), job: z.string(), instructions: z.string(), needs: z.array(z.string()),
    model_wish: z.string().optional(), skills: z.array(z.string()),
    skill_refs: z.array(z.strictObject({ name: id, id, version: id, sha256: z.string().regex(/^[a-f0-9]{64}$/).optional() })).max(32).optional(),
  })).min(1).max(32),
  departments: z.array(z.strictObject({
    name: z.string(), lead: z.string(), agents: z.array(z.string()), description: z.string().optional(), instructions: z.string().optional(),
  })).max(16),
});
export const templateContent = z.strictObject({
  plan: diagram, purpose: z.string(), coordinating: z.array(z.string()),
  daily_starts: z.union([z.number(), z.literal("unlimited")]).optional(),
});

const resources = z.object({
  services: z.array(named.extend({
    operations: z.array(named.extend({ method: z.string(), path: z.string() })),
    all_operations: z.boolean().optional(), model: id.optional(),
  })),
  skills: z.array(named.extend({ version: z.string(), disabled: z.boolean() })),
  machines: z.array(named.extend({
    online: z.boolean(), mode: id.optional(), capabilities: z.record(id, z.boolean()).optional(),
  })),
});
const access = resources.extend({
  account_read: z.boolean().optional(), all_services: z.boolean().optional(),
  all_nodes: z.boolean().optional(), mode: mode.optional(), model: z.string().optional(),
});
const availability = z.object({
  note: z.string().optional(), ready: z.boolean(), reason: z.string().nullish(), mode: mode.nullish(), model: z.string().nullish(),
});
const organization = z.object({ id, unavailable_skills: z.array(z.string()).optional(), can_publish: z.boolean(), version: id, restricted_chat: z.boolean() }).optional();
export const inventory = resources.extend({
  agents: z.array(named.extend({
    ...availability.shape, organization, kind: z.enum(["nyxbot", "specialist", "connected", "cma"]), existing: access.optional(),
  })),
  computer_available: z.boolean().optional(), cma_available: z.boolean().optional(), cma_incomplete: z.boolean().optional(),
  organizations: z.array(named), models: z.array(named),
});
export const skillPublisher = z.object({
  kind: z.enum(["platform", "organization", "service_account", "person", "unknown"]),
  label: id.nullish(),
});
const roleSkill = z.object({
  name: id, id: id.optional(), version: id.optional(),
  state: z.enum(["selected", "suggested", "not_selected", "missing"]),
  publisher: skillPublisher.optional(),
});
export type RoleSkill = z.infer<typeof roleSkill>;
const resolved = availability.extend({
  role_skills: z.array(roleSkill).optional(),
  open: z.boolean().optional(), instructions_too_long: z.boolean().optional(), template_instructions: z.string().optional(),
  ref, kind, organization, name: id.nullable(), job: id, id: id.nullable(), existing: access, added: access,
  cma_preset: z.enum(["guarded","autonomous"]).nullable().optional(),
  owner: z.discriminatedUnion("type", [
    z.object({ type: z.literal("you") }),
    z.object({ type: z.literal("member"), name: id.optional() }),
    z.object({ type: z.literal("workspace") }),
  ]).optional(),
  appointment: z.object({ replaces: id.nullable(), replaces_unnamed: z.literal(true).optional() }).optional(),
  department: named.optional(), assigners: z.array(ref), payer: id, access: assignment.optional(),
  sharing: z.object({ description: z.string(), show_model: z.boolean(), show_skills: z.boolean(), tools: tools.optional() }).optional(),
}).refine(row => row.name || (row.kind === "workspace_agent" && row.id))
  .transform(row => ({ ...row, name: row.name ?? row.id! }));
const progress = z.object({
  removal_review: id.optional(), coordinator_unavailable: z.boolean().optional(), coordinator_missing: z.boolean().optional(),
  suggested_prefix: z.string().regex(/^[A-Z][A-Z0-9]{1,9}$/).optional(),
  status: z.enum(["running","paused","complete","stopped"]), start_goal: z.boolean(),
  workspace_id: z.string().regex(/^wsp_[0-7][0-9a-hjkmnp-tv-z]{25}$/).nullable(),
  steps: z.array(z.object({
    live_coordinator: z.boolean().optional(), share_pending: z.boolean().optional(),
    active_share: z.object({ access: assignment, tools }).optional(),
    computer_agent: z.string().regex(/^agt_[0-7][0-9a-hjkmnp-tv-z]{25}$/).optional(),
    kind: z.enum(["workspace","connection","agent","consent","share","runtime","connect_runtime","register","bind","cma_permission","cma_registration","workspace_agent","department_membership","hire_ready","department","coordinator","limits","goal"]),
    index: z.number().int().min(0).max(31).nullable(), status: z.enum(["done","running","pending","blocked"]),
    reason: z.enum(["removed","unknown","limit","changed","access","conflict","prefix_taken","publishing","unavailable","cma_waiting","cma_paused"]).or(z.templateLiteral(["limit_", z.string()])).nullish(),
  })).max(131),
});
const reference = z.object({
  creating: z.boolean().optional(), progress: progress.optional(),
  proposal_id: z.uuid(), conversation_id: id, turn_id: id, version, digest: id,
  status: z.enum(["draft", "approved"]), expires_at: z.iso.datetime({ offset: true }),
});
const sharing = z.object({
  reconnect: z.boolean().optional(),
  unavailable_skills: z.array(z.string()).optional(),
  organization_id: id.optional(), policy_version: id.optional(), restricted_chat: z.boolean().optional(),
  tools: tools.optional(), mode: mode.optional(),
  id: z.uuid(), agent_id: z.uuid(), agent_name: id, workspace_id: id.nullable(), description: z.string().nullable(),
  show_skills: z.boolean().optional(), show_model: z.boolean().optional(), access: assignment.optional(),
  generation: z.number().int().nonnegative(), expires_at: z.iso.datetime({ offset: true }),
});
export type Sharing = z.infer<typeof sharing>;
const proposedAnswer = z.object({
  question_path: z.string().regex(workspaceQuestionPath).optional(),
  code: z.string().regex(/^D[a-f0-9]{10}$/), text: z.string().min(1).max(3000),
  expires_at: z.string().datetime({ offset: true }), confirmed: z.boolean(),
});
export type ProposedAnswer = z.infer<typeof proposedAnswer>;
export const proposalList = z.object({ plan_unavailable: z.boolean().optional(), answers: z.array(proposedAnswer).max(8).optional(), proposals: z.array(reference), sharing: sharing.optional(), cma_button: z.string().max(64).optional(), computer_button: z.string().max(64).optional(), template_button: z.string().max(64).optional(), role_button: z.string().max(64).optional(), action_button: z.string().max(64).optional(), settings_button: z.string().max(64).optional(), leave_button: z.string().max(64).optional() });
export const proposal = reference.extend({
  prepared_by: id.optional(), can_return: z.boolean().optional(), confirm_team: z.boolean().optional(),
  spend_limits: z.object({ goal: counter.nullish(), period: counter.nullish() }).optional(),
  can_choose_department: z.boolean().optional(), can_choose_access: z.boolean().optional(), needs_review: z.boolean().optional(), changed_agents: z.array(ref).optional(),
  refresh_required: z.boolean().optional(), create_ready: z.boolean().optional(), daily_starts: z.number().int().positive().optional(),
  current_version: version, plan, agents: z.array(resolved), changes: z.array(plan.omit({ workspace_id: true }).keyof()),
  template: templateContent.optional(),
  open_roles: z.array(z.object({
    ref, name: id.nullish(), title: id, job: id, needs: z.array(z.string()), coordinator: z.boolean(),
    needs_computer: z.boolean(), can_create_specialist: z.boolean(),
    departments: z.array(z.object({ name: id, lead: z.boolean(), department_id: id.nullish() })),
  })).optional(),
  audience: named, payer: id, confirmed_agents: z.array(ref), can_approve: z.boolean(),
}).refine(card => {
  const refs = new Set(card.agents.map(a => a.ref));
  if (card.version > card.current_version || refs.size !== card.agents.length || refs.size !== card.plan.agents.length ||
      (card.confirm_team && (!card.create_ready || card.needs_review || !card.agents.every(a => a.ready)))) return false;
  if (card.plan.agents.some(a => a.instructions && (card.confirm_team ||
    (a.kind !== "new_specialist" && a.kind !== "specialist") || card.agents.find(row => row.ref === a.ref)?.organization))) return false;
  const vacancies = new Set(card.open_roles?.map(r => r.ref));
  if (vacancies.size !== (card.open_roles?.length ?? 0) || vacancies.size !== card.agents.filter(a => a.open).length ||
      card.agents.some(a => !!a.open !== vacancies.has(a.ref) || (a.open && (a.ready || a.id || a.kind !== "connected" || a.access)))) return false;
  if (card.plan.workspace_id) {
    return card.plan.workspace_id === card.audience.id && !card.plan.name && !card.plan.key_prefix &&
      (!card.plan.coordinator || (!card.prepared_by && refs.has(card.plan.coordinator))) &&
      !card.plan.goal && !card.plan.organization_id && !card.plan.departments.length &&
      (!card.can_return || !!card.prepared_by && !!card.progress) &&
      (!card.progress?.workspace_id || card.progress.workspace_id === card.plan.workspace_id) &&
      card.plan.agents.every((a, i) => {
        const row = card.agents[i];
        if (!row || row.kind !== a.kind || a.ref !== row.ref || row.job !== a.job || row.organization) return false;
        if (a.kind === "workspace_agent") {
          return a.ref === card.plan.coordinator && !!row.appointment && !!a.id && a.id === row.id &&
            /^agt_[0-7][0-9a-hjkmnp-tv-z]{25}$/.test(a.id) && (row.payer === card.payer || row.payer === "agent_owner") &&
            !a.name && !a.department_id && !a.access && !a.tools && !a.mode && !a.model &&
            !a.services.length && !a.skill_ids.length && !a.machine_ids.length &&
            !row.department && !row.access && !row.sharing && !row.mode && !row.model && !row.assigners.length;
        }
        if (row.payer !== card.payer || !a.access || row.access !== a.access) return false;
        const fresh = a.kind === "new_specialist" && !a.id && row.id === null && a.name === row.name;
        if (a.ref === card.plan.coordinator) {
          return !!row.appointment && !row.department && !a.department_id && !a.tools &&
            row.sharing?.tools === "read_and_create" && row.sharing.description === a.job &&
            !row.sharing.show_model && !row.sharing.show_skills &&
            ((fresh && a.access !== "department") || (a.kind === "specialist" && !a.name && !!a.id && a.id === row.id));
        }
        return fresh && !row.appointment && !!a.department_id && a.department_id === row.department?.id &&
          a.tools === row.sharing?.tools && (a.access !== "owner" || !!a.tools);
      });
  }
  if (card.confirm_team && (!card.prepared_by ||
    !card.agents.every(a => a.id && (a.kind === "nyxbot" || a.kind === "connected")))) return false;
  return !card.can_return && !!card.plan.name && !!card.plan.key_prefix && refs.has(card.plan.coordinator) &&
    card.plan.agents.every(a => a.kind !== "workspace_agent" && !a.department_id && !a.tools) && card.agents.every(a => !a.appointment) &&
    card.plan.departments.every(d => refs.has(d.lead) && d.agents.every(r => refs.has(r))) &&
    card.plan.agents.every(a => card.agents.some(row => row.ref === a.ref && row.kind === a.kind &&
      row.id === (a.id ?? null) && row.job === a.job &&
      (row.organization ? row.kind === "specialist" && row.payer === row.organization.id && row.payer === card.plan.organization_id &&
        row.payer === card.audience.id && row.access === (a.access ?? "workspace") : row.access === a.access) && row.assigners.every(r => refs.has(r))));
});

export type Plan = z.infer<typeof plan>;
export type PlanAgent = z.infer<typeof agent>;
export type ResolvedAgent = z.infer<typeof resolved>;
export type Inventory = z.infer<typeof inventory>;
export type Proposal = z.infer<typeof proposal>;
export type Reference = z.infer<typeof reference>;
