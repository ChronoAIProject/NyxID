import { translateUi as t } from "@/i18n/use-ui-translation";
import type { WorkflowData } from "@/hooks/use-workflows";
import type { Workflow } from "@/schemas/workspace-contracts";
import { isolate, words } from "./words";

type Template = WorkflowData["library"][number];

export function templateChains(library: Template[]) {
  const byKey = new Map(library.map(b => [b.key, b]));
  const replaced = new Set(library.map(b => b.replaces));
  const grouped = new Set<string>();
  const chains: Template[][] = [];
  for (const newest of library) {
    if (replaced.has(newest.key)) continue;
    const chain = [newest];
    let next = newest;
    while (next.replaces) {
      const older = byKey.get(next.replaces);
      if (!older || chain.includes(older) || grouped.has(older.key)) break;
      chain.push(older);
      next = older;
    }
    if (next.replaces) continue;
    chains.push(chain.reverse());
    for (const b of chain) grouped.add(b.key);
  }
  for (const b of library) if (!grouped.has(b.key)) chains.push([b]);
  return chains;
}

export function templateVersion(library: Template[], hash?: string) {
  const chain = templateChains(library).find(rows => rows.length > 1 && rows.some(b => b.version.hash === hash));
  if (!chain) return;
  const number = chain.findIndex(b => b.version.hash === hash) + 1;
  return { number, chain, label: t("Template version {{number}}", { number }) };
}

function visibleName(name: string) {
  return name.replace(/\p{Bidi_Control}/gu, "").replace(/\s+/g, " ").trim();
}

// A template's name is shown translated, so a copy can look the same in one language only.
function shownNames(name: string) {
  return [visibleName(name), visibleName(words(name))];
}

// Compare names alone so the ID stays the same even where checks are unknown.
// A run can show a later name than the directory, so both count for its workflow.
export function copyId({ contracts, otherContracts = [], directoryIncomplete }: WorkflowData,
  { id, name }: Pick<Workflow, "id" | "name">, unapproved = false) {
  const all = [...contracts, ...otherContracts];
  const own = new Set([name, ...all.filter(c => c.id === id).map(c => c.name)].flatMap(shownNames));
  const matches = all.filter(c => c.id !== id && shownNames(c.name).some(label => own.has(label)));
  if (!unapproved && !directoryIncomplete && !matches.length) return "";
  let n = 4;
  while (n < id.length && matches.some(c => c.id.slice(-n) === id.slice(-n))) n++;
  return id.slice(-n);
}

export function checksBy(people: WorkflowData["people"], ids: string[]) {
  const checks = [...new Set(ids)];
  if (!checks.length) return "";
  const agents = checks.slice(0, 2).map(id => isolate(people.find(p => p.type === "agent" && p.id === id)?.name || t("Name unavailable")));
  const label = t("Checks by {{agents}}", { agents: agents.join(", ") });
  return checks.length > 2 ? label + " " + t("and {{count}} more", { count: checks.length - 2 }) : label;
}
