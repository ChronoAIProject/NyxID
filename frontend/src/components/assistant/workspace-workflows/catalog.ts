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

export function templateCatalog(library: Template[]) {
  const chains = templateChains(library);
  const byHash = new Map<string, { builtin: Template; chain: Template[]; number: number }>();
  for (const chain of chains) chain.forEach((builtin, i) => {
    byHash.set(builtin.version.hash, { builtin, chain, number: i + 1 });
  });
  return {
    chains,
    reviewed: library.some(b => b.version.outline.reviewed),
    match(hash?: string) {
      const found = hash && byHash.get(hash);
      if (!found) return;
      return { builtin: found.builtin, version: found.chain.length > 1
        ? { ...found, label: t("Template version {{number}}", { number: found.number }) } : undefined };
    },
    runName({ hash, name }: { hash: string; name: string }) {
      return byHash.get(hash)?.builtin.name === name ? words(name) : name;
    },
  };
}
export type Catalog = ReturnType<typeof templateCatalog>;

function visibleName(name: string) {
  return name.replace(/\p{Bidi_Control}/gu, "").replace(/\s+/g, " ").trim();
}

// A template's name is shown translated, so a copy can look the same in one language only.
function shownNames(name: string) {
  return [visibleName(name), visibleName(words(name))];
}

// Compare names alone so the ID stays the same even where checks are unknown.
// A later outline can give unrelated directory entries the same run name.
export function copyId({ contracts, otherContracts = [], directoryIncomplete }: WorkflowData,
  { id, name }: Pick<Workflow, "id" | "name">, unapproved = false) {
  if (directoryIncomplete) return id;
  const all = [...contracts, ...otherContracts];
  const renamed = all.some(c => c.id === id && c.name !== name);
  const own = new Set(shownNames(name));
  const matches = all.filter(c => c.id !== id && (renamed || shownNames(c.name).some(label => own.has(label))));
  if (!unapproved && !renamed && !matches.length) return "";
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
