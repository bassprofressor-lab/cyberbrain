/**
 * The three ways to read the graph (2026-12-04, chosen from the style sample):
 *
 * - truth: what still holds. Replacements are arrows from the new note to the old one, a
 *   replaced or expired note is faded, a note that names its sources carries a mark.
 * - note: the neighbourhood of one note, two steps out, laid out in rings around it, with
 *   its backlinks beside it.
 * - time: the store as it stood on a day. A note appears on the day it was written and fades
 *   on the day something replaced it or it stopped holding.
 *
 * The pure parts live here so they can be tested without a canvas.
 */
import type { Graph, GraphNode } from "@/api/client";

export type GraphView = "truth" | "note" | "time";

const ms = (s: string | undefined): number | null => {
  if (!s) return null;
  const t = Date.parse(s);
  return Number.isNaN(t) ? null : t;
};

/**
 * When each note stopped holding, by id: the day its replacement was written, or its
 * `invalid_at`, whichever came first. A note absent from the map still holds. A replacement
 * whose note is not in the graph counts from the replaced note's own `updated`, which is
 * when the replacement was recorded at the latest.
 */
export function staleSince(g: Graph): Map<string, number> {
  const createdByName = new Map<string, number>();
  for (const n of g.nodes) {
    const c = ms(n.created);
    if (c !== null) createdByName.set(n.name, c);
  }
  const out = new Map<string, number>();
  for (const n of g.nodes) {
    const cands: number[] = [];
    if (n.superseded_by) {
      const c = createdByName.get(n.superseded_by) ?? ms(n.updated);
      if (c !== null) cands.push(c);
    }
    const inv = ms(n.invalid_at);
    if (inv !== null) cands.push(inv);
    if (cands.length) out.set(n.id, Math.min(...cands));
  }
  return out;
}

/** Whether a note no longer holds as of now. */
export const isStale = (n: GraphNode): boolean => Boolean(n.superseded_by) || Boolean(n.invalid_at);

/** First and last day on the time axis: earliest `created` to the latest `created` or `updated`. */
export function timeRange(g: Graph): [number, number] | null {
  let lo = Infinity;
  let hi = -Infinity;
  for (const n of g.nodes) {
    const c = ms(n.created);
    const u = ms(n.updated);
    if (c !== null) lo = Math.min(lo, c), (hi = Math.max(hi, c));
    if (u !== null) hi = Math.max(hi, u);
  }
  return lo === Infinity ? null : [lo, hi];
}

/** Ids within `hops` steps of `center`, either direction, any edge kind, with their distance. */
export function neighbourhood(g: Graph, center: string, hops = 2): Map<string, number> {
  const adj = new Map<string, string[]>();
  const link = (a: string, b: string) => {
    let l = adj.get(a);
    if (!l) adj.set(a, (l = []));
    l.push(b);
  };
  for (const e of g.edges) {
    link(e.from, e.to);
    link(e.to, e.from);
  }
  const dist = new Map<string, number>([[center, 0]]);
  let frontier = [center];
  for (let d = 1; d <= hops; d++) {
    const next: string[] = [];
    for (const id of frontier)
      for (const m of adj.get(id) ?? [])
        if (!dist.has(m)) {
          dist.set(m, d);
          next.push(m);
        }
    frontier = next;
  }
  return dist;
}

/**
 * Positions for the local graph: the centre at the origin, each further step on its own
 * circle, nodes on a circle sorted by name so the picture does not change between visits.
 */
export function radialLayout(dist: Map<string, number>, nameOf: (id: string) => string, step = 170): Map<string, { x: number; y: number }> {
  const byHop = new Map<number, string[]>();
  for (const [id, d] of dist) {
    let l = byHop.get(d);
    if (!l) byHop.set(d, (l = []));
    l.push(id);
  }
  const pos = new Map<string, { x: number; y: number }>();
  for (const [d, ids] of byHop) {
    ids.sort((a, b) => nameOf(a).localeCompare(nameOf(b)));
    if (d === 0) {
      for (const id of ids) pos.set(id, { x: 0, y: 0 });
      continue;
    }
    // Wider circles for crowded steps, so labels have room.
    const r = Math.max(d * step, (ids.length * 26) / (2 * Math.PI));
    ids.forEach((id, i) => {
      const a = -Math.PI / 2 + (i / ids.length) * Math.PI * 2 + (d % 2 ? 0 : Math.PI / ids.length);
      pos.set(id, { x: Math.cos(a) * r, y: Math.sin(a) * r });
    });
  }
  return pos;
}

/** What the side panel of the note view lists for one note. */
export interface NoteRelations {
  linksIn: GraphNode[];
  linksOut: GraphNode[];
  /** Notes this one replaces. */
  replaces: GraphNode[];
  /** The note that replaces this one, if it is in the graph. */
  replacedBy: GraphNode | null;
}

export function relations(g: Graph, id: string): NoteRelations {
  const byId = new Map(g.nodes.map((n) => [n.id, n]));
  const pick = (ids: string[]) => ids.map((i) => byId.get(i)).filter((n): n is GraphNode => Boolean(n)).sort((a, b) => a.name.localeCompare(b.name));
  const linksIn: string[] = [];
  const linksOut: string[] = [];
  const replaces: string[] = [];
  let replacedBy: string | null = null;
  for (const e of g.edges) {
    if (e.kind === "supersedes") {
      if (e.from === id) replaces.push(e.to);
      if (e.to === id) replacedBy = e.from;
    } else {
      if (e.to === id) linksIn.push(e.from);
      if (e.from === id) linksOut.push(e.to);
    }
  }
  return { linksIn: pick(linksIn), linksOut: pick(linksOut), replaces: pick(replaces), replacedBy: replacedBy ? (byId.get(replacedBy) ?? null) : null };
}
