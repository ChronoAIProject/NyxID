type Department = {
  id: string;
  name: string;
  lead?: string | null;
  agents: string[];
};

export type Branch<T extends Department> = {
  department: T;
  label: string;
  children: Branch<T>[];
  rows: { id: string; also: string }[];
};

// Membership is the only relationship. Names affect the label, never the tree.
export function departmentTree<T extends Department>(departments: T[], known: ReadonlySet<string>) {
  const memberships = new Map<string, T[]>();
  const branches = new Map<string, Branch<T>>();
  for (const d of departments) {
    branches.set(d.id, { department: d, label: d.name, children: [], rows: [] });
    const ids = new Set(d.lead ? [d.lead, ...d.agents] : d.agents);
    for (const id of ids) {
      const list = memberships.get(id) ?? [];
      list.push(d);
      memberships.set(id, list);
    }
  }

  const parents = new Map<string, T>();
  for (const d of departments) {
    if (!d.lead || !known.has(d.lead)) continue;
    const parent = memberships.get(d.lead)?.find(group => group.id !== d.id && group.lead !== d.lead);
    if (parent) parents.set(d.id, parent);
  }

  // Remove every edge in a cycle, leaving its members as independent roots.
  const visited = new Set<string>();
  for (const d of departments) {
    const path = new Set<string>();
    let current: T | undefined = d;
    while (current && !visited.has(current.id)) {
      visited.add(current.id);
      path.add(current.id);
      current = parents.get(current.id);
    }
    if (!current || !path.has(current.id)) continue;
    const start = current.id;
    do {
      const next: T = parents.get(current.id)!;
      parents.delete(current.id);
      current = next;
    } while (current.id !== start);
  }

  const roots: Branch<T>[] = [];
  for (const branch of branches.values()) {
    const d = branch.department;
    const parent = parents.get(d.id);
    if (!parent) roots.push(branch);
    else {
      branches.get(parent.id)!.children.push(branch);
      if (d.name.startsWith(parent.name)) branch.label = d.name.slice(parent.name.length).trim() || d.name;
    }
  }
  const above = (d: T) => {
    const result = new Set<T>();
    for (let up = parents.get(d.id); up; up = parents.get(up.id)) result.add(up);
    return result;
  };
  for (const [id, groups] of memberships) {
    const leads = groups.filter(d => d.lead === id && parents.has(d.id));
    // Someone who is also in a department further down shows there, once.
    const upper = new Set(groups.flatMap(d => [...above(d)]));
    for (const group of leads.length ? leads : groups.filter(d => !upper.has(d))) {
      const parents = above(group);
      const also = groups.filter(d => d !== group && !parents.has(d)).map(d => d.name).join(", ");
      const rows = branches.get(group.id)!.rows;
      if (group.lead === id) rows.unshift({ id, also });
      else rows.push({ id, also });
    }
  }
  return { roots, memberships };
}
