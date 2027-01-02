import { translateUi as t } from "@/i18n/use-ui-translation";
import type { WorkflowData } from "@/hooks/use-workflows";
import { approved } from "@/schemas/workspace-contracts";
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

export function workflowNames({ contracts, recentContracts = [], versions, library, people }: WorkflowData) {
  const rows = [...contracts, ...recentContracts].map(c => {
    const v = versions.find(v => v.contract_id === c.id && v.number === (c.approved_version ?? c.newest_version));
    const valid = approved(c, v);
    const checks = valid ? [...new Set(Object.values(v!.approval!.checks))] : [];
    const agents = checks.slice(0, 2).map(id => isolate(people.find(p => p.type === "agent" && p.id === id)?.name || t("Name unavailable")));
    const name = library.some(b => b.version.hash === v?.hash && b.name === c.name) ? words(c.name) : c.name;
    let suffix = agents.length ? t("Checks by {{agents}}", { agents: agents.join(", ") }) : "";
    if (checks.length > 2) suffix += " " + t("and {{count}} more", { count: checks.length - 2 });
    const label = [name, suffix].join(" ").replace(/\p{Bidi_Control}/gu, "").replace(/\s+/g, " ").trim();
    return { id: c.id, name, suffix, label, valid };
  });
  return new Map(rows.map(({ id, name, suffix, label, valid }) => {
    const matches = rows.filter(r => r.id !== id && r.label === label);
    if (!valid || matches.length) {
      let n = 4;
      while (n < id.length && matches.some(r => r.id.slice(-n) === id.slice(-n))) n++;
      suffix = [suffix, id.slice(-n)].filter(Boolean).join(" · ");
    }
    return [id, { name, suffix }];
  }));
}
