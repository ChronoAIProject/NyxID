import type { Outline } from "@/schemas/workspace-contracts";

// A command may contain dots. Only the last dot separates it from the ID.
export function workflowAssignments(value: unknown, outline?: Outline) {
  if (typeof value !== "string" || value.length > 2000) return;
  const choices = new Map<string, string>();
  for (const pair of value.split(",")) {
    const match = /^([a-z0-9_]{1,64}|check-[A-Za-z0-9_.-]{1,56})\.((?:agt|mem|dep)_[0-7][0-9a-hjkmnp-tv-z]{25})$/.exec(pair);
    if (!match || choices.has(match[1]!)) return;
    choices.set(match[1]!, match[2]!);
  }
  if (outline) {
    const keys = new Set([...outline.roles.map(r => r.name), ...outline.commands.map(c => "check-" + c)]);
    for (const key of choices.keys()) if (!keys.has(key)) return;
  }
  return choices;
}
