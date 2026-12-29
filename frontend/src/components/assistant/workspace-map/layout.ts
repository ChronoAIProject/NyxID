// Only hierarchy edges affect placement. Wait edges may cross branches or
// point back up the tree, so lay them over the stable coordinates afterwards.
export type Vertex = {
  id: string;
  parent?: string | null;
  width: number;
  height: number;
  outside?: boolean;
  waits?: string[];
  // The parent waits for this part, so its own edge is a wait edge.
  awaited?: boolean;
};
export type Box = Vertex & { x: number; y: number; depth: number };

export function arrange(input: Vertex[], compact: boolean, folded = new Set<string>()) {
  const all = new Map(input.map(node => [node.id, node]));
  let incomplete = all.size !== input.length;
  const children = new Map<string, Vertex[]>();
  const roots: Vertex[] = [];
  for (const node of all.values()) {
    if (!node.parent || !all.has(node.parent)) {
      if (node.parent) incomplete = true;
      roots.push(node);
    } else {
      const group = children.get(node.parent) ?? [];
      group.push(node);
      children.set(node.parent, group);
    }
  }
  // Visit even disconnected cycles once, breaking their back edge. Neither
  // drawing nor the accessible outline recurses through untrusted references.
  const visited = new Set<string>();
  const boxes = new Map<string, Box>();
  const layers: Box[][] = [];
  for (const root of [...roots, ...all.values()]) {
    if (visited.has(root.id)) continue;
    if (root.parent) incomplete = true;
    const stack = [{ node: root, depth: 0, hidden: false }];
    while (stack.length) {
      const { node, depth, hidden } = stack.pop()!;
      if (visited.has(node.id)) { incomplete = true; continue; }
      visited.add(node.id);
      if (!hidden) {
        const box = { ...node, parent: depth ? node.parent : null, depth, x: 0, y: 0 };
        boxes.set(box.id, box);
        (layers[depth] ??= []).push(box);
      }
      const next = children.get(node.id) ?? [];
      for (let k = next.length - 1; k >= 0; k--) {
        stack.push({ node: next[k]!, depth: depth + 1, hidden: hidden || folded.has(node.id) });
      }
    }
  }
  const gap = compact ? 20 : 48;
  const widths = layers.map(layer => layer.reduce((w, node) => w + node.width + gap, -gap));
  const width = Math.max(0, ...widths) + 48;
  let y = 24;
  for (const [i, layer] of layers.entries()) {
    let x = (width - widths[i]!) / 2;
    let bottom = y;
    for (const box of layer) {
      box.x = x;
      box.y = y;
      x += box.width + gap;
      bottom = Math.max(bottom, y + box.height);
    }
    y = bottom + (compact ? (i === 0 ? 28 : 40) : 60);
  }
  // Center a parent over its own branch, reserving room for its siblings.
  for (let i = layers.length - 2; i > 0; i--) {
    const row = layers[i]!;
    for (const [j, node] of row.entries()) {
      const below = (children.get(node.id) ?? []).map(c => boxes.get(c.id)).filter(b => b && b.parent === node.id);
      if (!below.length) continue;
      const last = below.at(-1)!;
      const middle = (below[0]!.x + last.x + last.width - node.width) / 2;
      const left = j ? row[j - 1]!.x + row[j - 1]!.width + gap : 24;
      const right = (row[j + 1]?.x ?? width - 24 + gap) - gap - node.width;
      node.x = Math.max(left, Math.min(middle, right));
    }
  }
  const edges: { id: string; path: string; wait: boolean }[] = [];
  for (const node of boxes.values()) {
    const parent = node.parent && boxes.get(node.parent);
    if (parent && !node.outside) {
      const x = parent.x + parent.width / 2;
      const end = node.x + node.width / 2;
      const top = parent.y + parent.height;
      const mid = (top + node.y) / 2;
      const r = Math.min(9, Math.abs(end - x) / 2);
      const dx = Math.sign(end - x) * r;
      edges.push({ id: node.id, wait: !!node.awaited, path:
        `M${x} ${top} V${mid-r} q0 ${r} ${dx} ${r} H${end-dx} q${dx} 0 ${dx} ${r} V${node.y - 3}` });
    }
    for (const target of new Set(node.waits)) {
      const to = boxes.get(target);
      if (!to || to === node) { if (!all.has(target) || to === node) incomplete = true; continue; }
      const rtl = to.x < node.x;
      const fromX = node.x + (rtl ? 0 : node.width);
      const endX = to.x + (rtl ? to.width : 0);
      const fromY = node.y + node.height / 2;
      const direction = rtl ? -1 : 1;
      const lane = fromX + 14 * direction;
      const outer = rtl ? 10 : width - 10;
      const upper = node.y - 14;
      const across = to.depth < node.depth || to.depth > node.depth + 1
        ? ` V${upper} H${outer}` : "";
      // Use the adjacent gutter for long jumps so arrows don't cross cards.
      const path = node.y === to.y && Math.abs(endX - fromX) <= gap + 1
        ? `M${fromX} ${fromY} H${endX - direction * 3}`
        : to.outside && to.depth === node.depth + 1
        ? `M${node.x+node.width/2} ${node.y+node.height} V${to.y-20} H${to.x+to.width/2} V${to.y-3}`
        : `M${fromX} ${fromY} H${lane}${across} V${to.y-14} H${to.x+to.width/2} V${to.y-3}`;
      edges.push({ id: node.id + "/" + target, wait: true, path });
    }
  }
  return { boxes: [...boxes.values()], edges, incomplete, width, height: y - (compact ? 12 : 36) };
}
