import { translateUi } from "@/i18n/use-ui-translation";
import type {
  ApprovalEffect,
  ApprovalMode,
  ApprovalRule,
  ApprovalVerb,
  ServiceApprovalConfigItem,
} from "@/types/approvals";

// A renewal adds a second ID to the rule. Only a selected pair shares a place.
export function canAddApprovalKey(
  ids: readonly string[],
  candidate: string,
  keys: readonly {
    readonly id: string;
    readonly created_by_app?: { readonly predecessor_id?: string };
  }[],
): boolean {
  if (ids.length < 20) return true;
  const selected = new Set([...ids, candidate]);
  const overlaps = keys.filter(({ id, created_by_app }) =>
    selected.has(id) && created_by_app?.predecessor_id &&
    selected.has(created_by_app.predecessor_id),
  ).length;
  return selected.size - overlaps <= 20;
}

export const approvalVerbs = ["read", "write", "destructive"] as const;

export const approvalVerbLabels: Record<ApprovalVerb, string> = {
  read: "Read",
  write: "Write",
  destructive: "Destructive",
};

export function buildSimpleApprovalRules(
  enabledVerbs: readonly ApprovalVerb[],
  mode: ApprovalMode,
): {
  readonly approvalRequired: boolean;
  readonly defaultEffect: ApprovalEffect;
  readonly rules: readonly ApprovalRule[];
} {
  const enabled = new Set(enabledVerbs);
  const everyVerbEnabled = approvalVerbs.every((verb) => enabled.has(verb));

  if (everyVerbEnabled) {
    return {
      approvalRequired: true,
      defaultEffect: "require_approval",
      rules: [],
    };
  }

  return {
    approvalRequired: enabled.size > 0,
    defaultEffect: "auto_allow",
    rules: approvalVerbs
      .filter((verb) => enabled.has(verb))
      .map((verb) => ({
        methods: [],
        resource_pattern: "*",
        verbs: [verb],
        effect: "require_approval",
        mode,
      })),
  };
}

export function enabledSimpleApprovalVerbs(
  config: ServiceApprovalConfigItem,
): readonly ApprovalVerb[] {
  const defaultRequiresApproval =
    config.default_effect === "require_approval" ||
    (config.default_effect === null &&
      config.rules.length === 0 &&
      config.approval_required);

  if (defaultRequiresApproval) {
    return approvalVerbs;
  }

  const enabled = new Set<ApprovalVerb>();
  for (const rule of config.rules) {
    if (!isSimpleRequireApprovalRule(rule)) continue;
    for (const verb of rule.verbs) {
      enabled.add(verb);
    }
  }

  return approvalVerbs.filter((verb) => enabled.has(verb));
}

export function approvalPolicyLabel(config: ServiceApprovalConfigItem): string {
  const enabled = enabledSimpleApprovalVerbs(config);
  if (config.default_effect === "deny") return translateUi("Unmatched operations denied");
  if (enabled.length === approvalVerbs.length) return translateUi("Approval required");
  if (enabled.length === 0) return translateUi("Approval not required");
  return translateUi("Approval for {{operations}}", { operations: enabled.map((verb) => translateUi(approvalVerbLabels[verb])).join(", ") });
}

function isSimpleRequireApprovalRule(rule: ApprovalRule): boolean {
  return (
    rule.effect === "require_approval" &&
    (rule.methods.length === 0 || rule.methods.includes("*")) &&
    (rule.resource_pattern.trim() === "" || rule.resource_pattern.trim() === "*")
  );
}
