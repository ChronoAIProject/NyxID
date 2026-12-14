import {
  API_KEY_SCOPES,
  type ApiKeyScope,
  type CreateApiKeyFormData,
} from "@/schemas/api-keys";
import type { AgentKeySummary } from "@/schemas/agent-key-login";
import type { RequestedPermissions } from "@/schemas/login-request";
import {
  canonicalScope,
  compareKey,
  connectionCovers,
  connectionReady,
  connectionSlug,
  draftSummary,
  effectiveLoginConnections,
  normalizeRequested,
  requestedGroups,
  requestedProblems,
  type LoginConnection,
  type LoginInventory,
  type PermissionComparison,
} from "./login-permissions";

export type ConsentContext = Readonly<{
  original: RequestedPermissions;
  filters: RequestedPermissions;
  inventory: LoginInventory;
  actor: string;
}>;

export type ConsentCategory =
  | "requested"
  | "built-in"
  | "dependency"
  | "removable"
  | "provider-extra"
  | "unknown";
type Wildcard =
  | "allow_all_services"
  | "allow_auto_connected_services"
  | "allow_all_nodes";

export type ConsentEntry =
  | { kind: "scope"; scope: ApiKeyScope; category: ConsentCategory }
  | { kind: "connection"; id: string; category: ConsentCategory }
  | {
      kind: "provider";
      connectionId: string;
      scope: string | null;
      category: ConsentCategory;
    }
  | { kind: "node"; id: string; name: string; category: ConsentCategory }
  | { kind: "wildcard"; flag: Wildcard; category: "removable" };

export type MissingChoice =
  | { kind: "scope"; scope: ApiKeyScope }
  | { kind: "node"; group: string; id: string; name: string }
  | { kind: "connection"; group: string }
  | { kind: "provider" }
  | { kind: "filter"; value: string };

export type ConsentView = Readonly<{
  grant: AgentKeySummary;
  comparison: PermissionComparison;
  entries: readonly ConsentEntry[];
  missing: readonly MissingChoice[];
  filtersDiffer: boolean;
  retainedEdits: boolean;
  removableCount: number;
}>;

export function hasServiceRequirements(filters: RequestedPermissions) {
  return filters.services.length > 0 || filters.service_permissions.length > 0;
}

export function initialConsentScopes(
  filters: RequestedPermissions,
): ApiKeyScope[] {
  const requested = new Set(filters.permissions);
  if (hasServiceRequirements(filters)) requested.add("proxy");
  return API_KEY_SCOPES.filter((scope) => requested.has(scope));
}

function equivalentFilters(
  original: RequestedPermissions,
  filters: RequestedPermissions,
) {
  const normalizedOriginal = normalizeRequested(original);
  const normalizedFilters = normalizeRequested(filters);
  return (["permissions", "services", "service_permissions"] as const).every(
    (field) => {
      const originalValues = new Set(normalizedOriginal[field]);
      const filterValues = new Set(normalizedFilters[field]);
      return (
        originalValues.size === filterValues.size &&
        [...originalValues].every((value) => filterValues.has(value))
      );
    },
  );
}

function barePermissions(filters: RequestedPermissions) {
  return filters.service_permissions.filter((scope) => !scope.includes("::"));
}

function coversBare(
  connection: LoginConnection,
  filters: RequestedPermissions,
) {
  return (
    barePermissions(filters).length > 0 &&
    connectionCovers(connection, [], filters)
  );
}

function requiredConnection(
  connection: LoginConnection,
  groups: ReadonlyMap<string, string[]>,
  filters: RequestedPermissions,
) {
  return (
    groups.has(connectionSlug(connection)) || coversBare(connection, filters)
  );
}

export function bareConnectionGroups(
  filters: RequestedPermissions,
  inventory: LoginInventory,
) {
  return inventory.connections
    .filter((connection) => coversBare(connection, filters))
    .map(connectionSlug);
}

const WILDCARDS = [
  "allow_all_services",
  "allow_auto_connected_services",
  "allow_all_nodes",
] as const;

export function reviewDraft(
  draft: CreateApiKeyFormData,
  context: ConsentContext,
): ConsentView {
  const { original, filters, inventory, actor } = context;
  const grant = draftSummary(draft, inventory, actor);
  const comparison = compareKey(grant, filters, inventory);
  const groups = requestedGroups(filters);
  const bare = barePermissions(filters);
  const connections = effectiveLoginConnections(grant, inventory);
  const isRequired = (connection: LoginConnection) =>
    requiredConnection(connection, groups, filters);
  const hasNode = (id: string) =>
    grant.allow_all_nodes || grant.allowed_node_ids.includes(id);
  const requiredNodes = new Set(
    connections.filter(isRequired).map((connection) => connection.node_id),
  );
  const stored = new Set(draft.scopes);
  const hasScope = (scope: ApiKeyScope) =>
    scope === "read" ||
    stored.has(scope) ||
    (scope === "write" && stored.has("admin"));
  const entries: ConsentEntry[] = [];
  for (const scope of API_KEY_SCOPES.filter(hasScope)) {
    let category: ConsentCategory = "removable";
    if (scope === "read") category = "built-in";
    else if (scope === "write" && stored.has("admin")) category = "dependency";
    else if (filters.permissions.includes(scope)) category = "requested";
    else if (
      scope === "proxy" &&
      (hasServiceRequirements(filters) || grant.allowed_services.length > 0)
    )
      category = "dependency";
    entries.push({ kind: "scope", scope, category });
  }
  for (const connection of connections) {
    const slug = connectionSlug(connection);
    entries.push({
      kind: "connection",
      id: connection.id,
      category: isRequired(connection) ? "requested" : "removable",
    });
    if (connection.granted_scopes == null) {
      entries.push({
        kind: "provider",
        connectionId: connection.id,
        scope: null,
        category: "unknown",
      });
    } else {
      const required = [...(groups.get(slug) ?? []), ...bare].map((scope) =>
        canonicalScope(slug, scope),
      );
      for (const scope of new Set(
        connection.granted_scopes.map((scope) => canonicalScope(slug, scope)),
      )) {
        entries.push({
          kind: "provider",
          connectionId: connection.id,
          scope,
          category: required.includes(scope) ? "requested" : "provider-extra",
        });
      }
    }
  }
  for (const id of new Set([
    ...grant.allowed_service_ids,
    ...grant.allowed_services.map((service) => service.id),
  ])) {
    if (!connections.some((connection) => connection.id === id)) {
      entries.push({ kind: "connection", id, category: "unknown" });
    }
  }
  const nodes = new Map(
    inventory.options.nodes
      .filter(
        (node) =>
          grant.owner_type === "personal" || node.owner_id === grant.owner_id,
      )
      .map((node) => [node.id, node.name]),
  );
  const nodeIds = grant.allow_all_nodes
    ? [...nodes.keys()]
    : grant.allowed_node_ids;
  for (const id of new Set(nodeIds)) {
    entries.push({
      kind: "node",
      id,
      name: nodes.get(id) ?? id,
      category: requiredNodes.has(id) ? "dependency" : "removable",
    });
  }
  for (const flag of WILDCARDS) {
    if (grant[flag])
      entries.push({ kind: "wildcard", flag, category: "removable" });
  }

  const missing: MissingChoice[] = requestedProblems(filters, inventory).map(
    (value) => ({ kind: "filter", value }),
  );
  for (const scope of initialConsentScopes(filters)) {
    if (!hasScope(scope)) missing.push({ kind: "scope", scope });
  }
  const usable = (connection: LoginConnection) =>
    !connection.node_id || hasNode(connection.node_id);
  const addMissingConnections = (
    group: string | null,
    candidates: LoginConnection[],
  ) => {
    if (candidates.some(usable)) return;
    const required: Extract<MissingChoice, { kind: "node" }>[] = [];
    for (const connection of candidates) {
      const id = connection.node_id;
      const name = id ? nodes.get(id) : undefined;
      if (id && name)
        required.push({
          kind: "node",
          group: group ?? connectionSlug(connection),
          id,
          name,
        });
    }
    for (const node of required) {
      if (
        !missing.some(
          (choice) =>
            choice.kind === "node" &&
            choice.group === node.group &&
            choice.id === node.id,
        )
      ) {
        missing.push(node);
      }
    }
    if (!required.length) {
      if (group) missing.push({ kind: "connection", group });
      else missing.push({ kind: "provider" });
    }
  };
  for (const [group, scopes] of groups) {
    addMissingConnections(
      group,
      connections.filter(
        (connection) =>
          connectionSlug(connection) === group &&
          connectionCovers(connection, scopes, filters),
      ),
    );
  }
  if (bare.length)
    addMissingConnections(
      null,
      connections.filter((connection) => coversBare(connection, filters)),
    );

  const removableCount = entries.filter(
    (entry) => entry.category === "removable",
  ).length;
  const filtersDiffer = !equivalentFilters(original, filters);
  return {
    grant,
    comparison,
    entries,
    missing,
    filtersDiffer,
    removableCount,
    retainedEdits: removableCount > 0,
  };
}

export function removeOptionalExtras(
  draft: CreateApiKeyFormData,
  { filters, inventory, actor }: ConsentContext,
): CreateApiKeyFormData {
  const grant = draftSummary(draft, inventory, actor);
  const groups = requestedGroups(filters);
  const connections = effectiveLoginConnections(grant, inventory).filter(
    (connection) =>
      connectionReady(connection) &&
      requiredConnection(connection, groups, filters) &&
      inventory.options.services.some(
        (service) =>
          service.id === connection.id &&
          (grant.owner_type === "personal" ||
            service.owner_id === grant.owner_id),
      ),
  );
  const allowedServices = new Set(
    connections.map((connection) => connection.id),
  );
  const requiredNodes = new Set(
    connections.map((connection) => connection.node_id),
  );
  const allowedNodes = inventory.options.nodes.filter(
    (node) =>
      requiredNodes.has(node.id) &&
      (grant.owner_type === "personal" || node.owner_id === grant.owner_id) &&
      (grant.allow_all_nodes || grant.allowed_node_ids.includes(node.id)),
  );
  const scopes = draft.scopes.filter(
    (scope) =>
      filters.permissions.includes(scope) ||
      (scope === "proxy" && allowedServices.size > 0),
  );
  if (
    draft.scopes.includes("admin") &&
    !scopes.includes("admin") &&
    filters.permissions.includes("write") &&
    !scopes.includes("write")
  ) {
    scopes.push("write");
  }
  return {
    ...draft,
    scopes: scopes.length ? scopes : ["read"],
    allowed_service_ids: [...allowedServices],
    allowed_node_ids: [...new Set(allowedNodes.map((node) => node.id))],
    allow_all_services: false,
    allow_auto_connected_services: false,
    allow_all_nodes: false,
  };
}
