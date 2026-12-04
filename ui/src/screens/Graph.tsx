import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { api, type Graph, type Ring } from "@/api/client";
import { RingBadge, RingGlyph } from "@/components/RingBadge";
import { PageHeader } from "@/components/design";
import { Empty, ErrorBanner, Kbd, Loading, Pill } from "@/components/ui";
import { useT } from "@/lib/i18n";
import { useShortcuts } from "@/lib/keys";
import { href, navigate } from "@/lib/router";
import { useAsync } from "@/lib/useAsync";
import { Simulation, type SimEdge, type SimNode } from "@/graph/force";
import { neighbourhood, radialLayout, relations, staleSince, timeRange, type GraphView } from "@/graph/views";

interface View {
  x: number;
  y: number;
  k: number;
}

const LABEL_MIN_DEGREE = 6;

function cssVar(name: string): string {
  return getComputedStyle(document.documentElement).getPropertyValue(name).trim();
}

const day = (t: number) => new Date(t).toISOString().slice(0, 10);

interface BuildOpts {
  /** Truth view: leave out what no longer holds. */
  onlyValid: boolean;
  /** Note view: only these ids (with their distance from the centre). */
  only: Map<string, number> | null;
  stale: Map<string, number>;
}

function buildSim(g: Graph, rings: Set<Ring>, showDangling: boolean, hideIsolated: boolean, o: BuildOpts): Simulation {
  const degree = new Map<string, number>();
  for (const e of g.edges) {
    degree.set(e.from, (degree.get(e.from) ?? 0) + 1);
    degree.set(e.to, (degree.get(e.to) ?? 0) + 1);
  }
  if (showDangling) for (const d of g.dangling) degree.set(d.from, (degree.get(d.from) ?? 0) + 1);
  const keep = g.nodes.filter((n) => {
    if (o.only) return o.only.has(n.id);
    if (o.onlyValid && o.stale.has(n.id)) return false;
    return rings.has(n.ring) && (!hideIsolated || (degree.get(n.id) ?? 0) > 0);
  });
  const index = new Map<string, number>();
  const nodes: SimNode[] = keep.map((n, i) => {
    index.set(n.id, i);
    const created = Date.parse(n.created);
    return { id: n.id, name: n.name, ring: n.ring, layer: n.ring, kind: n.kind, degree: degree.get(n.id) ?? 0, dangling: false, x: 0, y: 0, vx: 0, vy: 0, fixed: false, created: Number.isNaN(created) ? undefined : created, stale: o.stale.get(n.id), evidence: n.evidence ?? 0 };
  });
  const edges: SimEdge[] = [];
  for (const e of g.edges) {
    const s = index.get(e.from);
    const t = index.get(e.to);
    if (s !== undefined && t !== undefined) edges.push({ s, t, intent: false, supersedes: e.kind === "supersedes" });
  }
  if (showDangling && !o.only) {
    const intentIndex = new Map<string, number>();
    for (const d of g.dangling) {
      const s = index.get(d.from);
      if (s === undefined) continue;
      let t = intentIndex.get(d.to_name);
      if (t === undefined) {
        t = nodes.length;
        intentIndex.set(d.to_name, t);
        nodes.push({ id: `intent:${d.to_name}`, name: d.to_name, ring: 4, layer: 5, kind: "intent", degree: 0, dangling: true, x: 0, y: 0, vx: 0, vy: 0, fixed: false });
      }
      (nodes[t] as SimNode).degree++;
      edges.push({ s, t, intent: true });
    }
  }
  return new Simulation(nodes, edges);
}

export function GraphScreen() {
  const g = useAsync(() => api.graph(), []);
  const [rings, setRings] = useState<Set<Ring>>(new Set([0, 1, 2, 3, 4]));
  const [showDangling, setShowDangling] = useState(true);
  const [hideIsolated, setHideIsolated] = useState(false);
  const [view, setView] = useState<GraphView>("truth");
  const [onlyValid, setOnlyValid] = useState(false);
  const [timeAt, setTimeAt] = useState<number | null>(null);
  const [playing, setPlaying] = useState(false);
  const t = useT();
  const [labels, setLabels] = useState<"auto" | "all" | "none">("auto");
  const [query, setQuery] = useState("");
  const [selected, setSelected] = useState<string | null>(null);
  const [hover, setHover] = useState<{ node: SimNode; px: number; py: number } | null>(null);
  const canvasRef = useRef<HTMLCanvasElement>(null);
  const wrapRef = useRef<HTMLDivElement>(null);
  const searchRef = useRef<HTMLInputElement>(null);
  const simRef = useRef<Simulation | null>(null);
  const viewRef = useRef<View>({ x: 0, y: 0, k: 1 });
  const rafRef = useRef(0);
  const dragRef = useRef<{ node: SimNode | null; sx: number; sy: number; ox: number; oy: number; moved: boolean } | null>(null);

  const stale = useMemo(() => (g.data ? staleSince(g.data) : new Map<string, number>()), [g.data]);
  const range = useMemo(() => (g.data ? timeRange(g.data) : null), [g.data]);
  // The note view lays out around the selection; the other views do not depend on it, so a
  // click there must not rebuild the layout.
  const center = view === "note" && selected && !selected.startsWith("intent:") ? selected : null;

  const sim = useMemo(() => {
    if (!g.data) return null;
    const only = center ? neighbourhood(g.data, center, 2) : null;
    const s = buildSim(g.data, rings, showDangling, hideIsolated, { onlyValid: view === "truth" && onlyValid, only, stale });
    if (only) {
      const pos = radialLayout(only, (id) => s.nodes.find((n) => n.id === id)?.name ?? id);
      for (const n of s.nodes) {
        const p = pos.get(n.id);
        if (p) Object.assign(n, { x: p.x, y: p.y, vx: 0, vy: 0, fixed: true, hop: only.get(n.id) });
      }
      s.alpha = 0;
    } else s.settle(260);
    return s;
  }, [g.data, rings, showDangling, hideIsolated, view, onlyValid, center, stale]);
  simRef.current = sim;

  // The time axis starts at its last day, the store as it is now.
  const at = view === "time" && range ? Math.min(range[1], Math.max(range[0], timeAt ?? range[1])) : null;
  useEffect(() => {
    if (!playing || !range) return;
    const span = range[1] - range[0];
    let last = performance.now();
    let raf = 0;
    const step = (now: number) => {
      const dt = now - last;
      last = now;
      let done = false;
      setTimeAt((v) => {
        const from = v === null || v >= range[1] ? range[0] : v;
        const next = from + (span / 12000) * dt; // the whole store in twelve seconds
        if (next >= range[1]) done = true;
        return Math.min(range[1], next);
      });
      if (done) setPlaying(false);
      else raf = requestAnimationFrame(step);
    };
    raf = requestAnimationFrame(step);
    return () => cancelAnimationFrame(raf);
  }, [playing, range]);

  const matches = useMemo(() => {
    const q = query.trim().toLowerCase();
    if (!q || !sim) return null;
    return new Set(sim.nodes.filter((n) => n.name.toLowerCase().includes(q)).map((n) => n.id));
  }, [query, sim]);

  const neighbours = useMemo(() => {
    if (!sim || !selected || center) return null;
    const set = new Set<string>([selected]);
    const idx = sim.nodes.findIndex((n) => n.id === selected);
    for (const e of sim.edges) {
      if (e.s === idx) set.add((sim.nodes[e.t] as SimNode).id);
      if (e.t === idx) set.add((sim.nodes[e.s] as SimNode).id);
    }
    return set;
  }, [sim, selected, center]);

  const fit = useCallback(() => {
    const c = canvasRef.current;
    const s = simRef.current;
    if (!c || !s || !s.nodes.length) return;
    let minX = Infinity,
      minY = Infinity,
      maxX = -Infinity,
      maxY = -Infinity;
    for (const n of s.nodes) {
      minX = Math.min(minX, n.x);
      minY = Math.min(minY, n.y);
      maxX = Math.max(maxX, n.x);
      maxY = Math.max(maxY, n.y);
    }
    const w = c.clientWidth,
      h = c.clientHeight;
    const k = Math.min(2, 0.9 * Math.min(w / Math.max(1, maxX - minX + 80), h / Math.max(1, maxY - minY + 80)));
    viewRef.current = { k, x: w / 2 - ((minX + maxX) / 2) * k, y: h / 2 - ((minY + maxY) / 2) * k };
  }, []);

  const draw = useCallback(() => {
    const c = canvasRef.current;
    const s = simRef.current;
    if (!c) return;
    const ctx = c.getContext("2d");
    if (!ctx) return;
    const dpr = window.devicePixelRatio || 1;
    const w = c.clientWidth,
      h = c.clientHeight;
    if (c.width !== Math.round(w * dpr) || c.height !== Math.round(h * dpr)) {
      c.width = Math.round(w * dpr);
      c.height = Math.round(h * dpr);
    }
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    ctx.clearRect(0, 0, w, h);
    if (!s) return;
    const v = viewRef.current;
    const ringColor = [0, 1, 2, 3, 4].map((r) => cssVar(`--ring-${r}`));
    const line = cssVar("--line-strong");
    const fg = cssVar("--fg");
    const faint = cssVar("--fg-faint");
    const bg = cssVar("--bg");
    const focus = cssVar("--focus");
    const warn = cssVar("--warn");
    const ok = cssVar("--ok");
    const shown = (n: SimNode) => at === null || n.created === undefined || n.created <= at;
    const gone = (n: SimNode) => n.stale !== undefined && (at === null || n.stale <= at);

    ctx.save();
    ctx.translate(v.x, v.y);
    ctx.scale(v.k, v.k);

    // Ring guides; the note view has its own rings, by distance, and draws none.
    ctx.lineWidth = 1 / v.k;
    for (let r = 0; r <= (view === "note" ? -1 : 5); r++) {
      ctx.beginPath();
      ctx.arc(0, 0, s.radiusBase + r * s.radiusStep, 0, Math.PI * 2);
      ctx.strokeStyle = line;
      ctx.globalAlpha = r === 5 ? 0.15 : 0.28;
      ctx.setLineDash(r === 5 ? [4 / v.k, 6 / v.k] : []);
      ctx.stroke();
    }
    ctx.setLineDash([]);
    ctx.globalAlpha = 1;

    const dim = (id: string) => (matches && !matches.has(id)) || (neighbours && !neighbours.has(id));

    // Edges.
    for (const e of s.edges) {
      const p = s.nodes[e.s] as SimNode;
      const q = s.nodes[e.t] as SimNode;
      if (!shown(p) || !shown(q)) continue;
      const faded = dim(p.id) || dim(q.id);
      if (e.supersedes) {
        // Replacement: an arrow from the new note to the one it replaces, stopping short of it.
        const dx = q.x - p.x,
          dy = q.y - p.y,
          len = Math.hypot(dx, dy) || 1;
        const ux = dx / len,
          uy = dy / len;
        const stop = 9 / Math.sqrt(v.k);
        const tx = q.x - ux * stop,
          ty = q.y - uy * stop;
        const head = 7 / v.k;
        ctx.globalAlpha = faded ? 0.12 : 0.95;
        ctx.strokeStyle = warn;
        ctx.fillStyle = warn;
        ctx.lineWidth = 1.8 / v.k;
        ctx.beginPath();
        ctx.moveTo(p.x, p.y);
        ctx.lineTo(tx, ty);
        ctx.stroke();
        ctx.beginPath();
        ctx.moveTo(tx, ty);
        ctx.lineTo(tx - ux * head - uy * head * 0.55, ty - uy * head + ux * head * 0.55);
        ctx.lineTo(tx - ux * head + uy * head * 0.55, ty - uy * head - ux * head * 0.55);
        ctx.closePath();
        ctx.fill();
        continue;
      }
      ctx.beginPath();
      ctx.moveTo(p.x, p.y);
      ctx.lineTo(q.x, q.y);
      ctx.strokeStyle = e.intent ? faint : line;
      ctx.globalAlpha = faded ? 0.08 : e.intent ? 0.55 : 0.6;
      ctx.lineWidth = (neighbours?.has(p.id) && neighbours?.has(q.id) ? 1.6 : 1) / v.k;
      ctx.setLineDash(e.intent ? [3 / v.k, 3 / v.k] : []);
      ctx.stroke();
    }
    ctx.setLineDash([]);
    ctx.globalAlpha = 1;

    // Nodes.
    const fontPx = 11 / v.k;
    ctx.font = `500 ${fontPx}px Geist, system-ui, sans-serif`;
    ctx.textBaseline = "middle";
    for (const n of s.nodes) {
      if (!shown(n)) continue;
      const faded = dim(n.id);
      const old = gone(n);
      const r = (n.dangling ? 3.5 : 4 + Math.min(6, Math.sqrt(n.degree) * 1.2)) / Math.sqrt(v.k);
      const col = n.dangling ? faint : (ringColor[n.ring] as string);
      ctx.globalAlpha = faded ? 0.18 : old ? 0.3 : 1;
      ctx.beginPath();
      switch (n.dangling ? 5 : n.ring) {
        case 0:
          ctx.moveTo(n.x, n.y - r * 1.3);
          ctx.lineTo(n.x + r * 1.3, n.y);
          ctx.lineTo(n.x, n.y + r * 1.3);
          ctx.lineTo(n.x - r * 1.3, n.y);
          ctx.closePath();
          ctx.fillStyle = col;
          ctx.fill();
          break;
        case 1:
          ctx.rect(n.x - r, n.y - r, r * 2, r * 2);
          ctx.fillStyle = col;
          ctx.fill();
          break;
        case 2:
          ctx.arc(n.x, n.y, r, 0, Math.PI * 2);
          ctx.fillStyle = col;
          ctx.fill();
          break;
        case 3:
          ctx.arc(n.x, n.y, r, 0, Math.PI * 2);
          ctx.fillStyle = bg;
          ctx.fill();
          ctx.lineWidth = 1.8 / v.k;
          ctx.strokeStyle = col;
          ctx.stroke();
          break;
        default:
          ctx.arc(n.x, n.y, r, 0, Math.PI * 2);
          ctx.fillStyle = bg;
          ctx.fill();
          ctx.lineWidth = 1.4 / v.k;
          ctx.setLineDash([2.5 / v.k, 2 / v.k]);
          ctx.strokeStyle = col;
          ctx.stroke();
          ctx.setLineDash([]);
      }
      // A note that names its sources: a small mark at its upper right (the outline styles
      // already say ring 3 and 4, so evidence gets its own sign).
      // A tick with a halo in the page colour, since --ok and the ring-2 green are close.
      if (view !== "time" && (n.evidence ?? 0) > 0) {
        const fs = 10 / Math.sqrt(v.k);
        ctx.save();
        ctx.font = `700 ${fs}px Geist, system-ui, sans-serif`;
        ctx.globalAlpha = faded ? 0.18 : 1;
        ctx.lineWidth = 3 / v.k;
        ctx.strokeStyle = bg;
        ctx.strokeText("✓", n.x + r * 0.6, n.y - r * 1.1);
        ctx.fillStyle = ok;
        ctx.fillText("✓", n.x + r * 0.6, n.y - r * 1.1);
        ctx.restore();
      }
      if (n.id === selected || n.id === hover?.node.id) {
        ctx.beginPath();
        ctx.arc(n.x, n.y, r + 4 / v.k, 0, Math.PI * 2);
        ctx.lineWidth = 2 / v.k;
        ctx.strokeStyle = focus;
        ctx.stroke();
      }
      const showLabel = labels === "all" || (center !== null && labels !== "none" && (n.hop ?? 2) <= 1) || n.id === selected || n.id === hover?.node.id || (matches && matches.has(n.id)) || (neighbours && neighbours.has(n.id)) || (labels === "auto" && (n.degree >= LABEL_MIN_DEGREE || v.k > 1.8 || n.ring <= 1));
      if (showLabel && !faded) {
        ctx.fillStyle = n.dangling ? faint : fg;
        ctx.globalAlpha = n.dangling ? 0.8 : old ? 0.45 : 0.92;
        ctx.fillText(n.dangling ? `${n.name} ?` : n.name, n.x + r + 3 / v.k, n.y);
      }
    }
    ctx.restore();
  }, [matches, neighbours, selected, hover, labels, view, at, center]);

  // `draw` is rebuilt whenever hover, selection or labels change. The loop reads it through
  // a ref so that a repaint never restarts the effect below, which would call fit() and throw
  // away the view the reader panned and zoomed to.
  const drawRef = useRef(draw);

  // Animation loop while the simulation is hot; otherwise draw on demand. Runs once per
  // graph, so fit() happens on new data and never again on its own.
  useEffect(() => {
    let alive = true;
    const loop = () => {
      if (!alive) return;
      const s = simRef.current;
      if (s?.running) {
        s.tick();
        drawRef.current();
        rafRef.current = requestAnimationFrame(loop);
      } else {
        drawRef.current();
      }
    };
    fit();
    loop();
    const ro = new ResizeObserver(() => drawRef.current());
    if (wrapRef.current) ro.observe(wrapRef.current);
    const mo = new MutationObserver(() => drawRef.current());
    mo.observe(document.documentElement, { attributes: true, attributeFilter: ["data-theme"] });
    return () => {
      alive = false;
      cancelAnimationFrame(rafRef.current);
      ro.disconnect();
      mo.disconnect();
    };
  }, [sim, fit]);

  // Repaint on a visual change, leaving the view untouched. While the simulation is hot the
  // loop is already painting every frame.
  useEffect(() => {
    drawRef.current = draw;
    if (!simRef.current?.running) draw();
  }, [draw]);

  const kick = () => {
    cancelAnimationFrame(rafRef.current);
    const loop = () => {
      const s = simRef.current;
      // Through the ref: `kick` was made by an earlier render, and the `draw` it closed over
      // knows the hover and the selection of that render, not of the frame being painted.
      if (s?.running) {
        s.tick();
        drawRef.current();
        rafRef.current = requestAnimationFrame(loop);
      } else drawRef.current();
    };
    loop();
  };

  const toWorld = (px: number, py: number) => {
    const v = viewRef.current;
    return { x: (px - v.x) / v.k, y: (py - v.y) / v.k };
  };
  const nodeAt = (px: number, py: number): SimNode | null => {
    const s = simRef.current;
    if (!s) return null;
    const { x, y } = toWorld(px, py);
    const rad = 10 / viewRef.current.k;
    let best: SimNode | null = null;
    let bd = rad * rad;
    for (const n of s.nodes) {
      const d = (n.x - x) ** 2 + (n.y - y) ** 2;
      if (d < bd) {
        bd = d;
        best = n;
      }
    }
    return best;
  };
  const local = (e: React.MouseEvent | React.WheelEvent) => {
    const r = canvasRef.current?.getBoundingClientRect();
    return { px: e.clientX - (r?.left ?? 0), py: e.clientY - (r?.top ?? 0) };
  };

  const onWheel = (e: React.WheelEvent) => {
    e.preventDefault();
    const { px, py } = local(e);
    const v = viewRef.current;
    const f = Math.exp(-e.deltaY * 0.0015);
    const k = Math.min(6, Math.max(0.15, v.k * f));
    viewRef.current = { k, x: px - ((px - v.x) / v.k) * k, y: py - ((py - v.y) / v.k) * k };
    draw();
  };
  const onDown = (e: React.MouseEvent) => {
    const { px, py } = local(e);
    const n = nodeAt(px, py);
    dragRef.current = { node: n, sx: px, sy: py, ox: viewRef.current.x, oy: viewRef.current.y, moved: false };
    if (n) n.fixed = true;
  };
  const onMove = (e: React.MouseEvent) => {
    const { px, py } = local(e);
    const d = dragRef.current;
    if (d) {
      const dx = px - d.sx,
        dy = py - d.sy;
      if (Math.abs(dx) + Math.abs(dy) > 2) d.moved = true;
      if (d.node) {
        const w = toWorld(px, py);
        d.node.x = w.x;
        d.node.y = w.y;
        simRef.current?.reheat(0.25);
        kick();
      } else {
        viewRef.current = { ...viewRef.current, x: d.ox + dx, y: d.oy + dy };
        draw();
      }
      return;
    }
    const n = nodeAt(px, py);
    setHover(n ? { node: n, px, py } : null);
  };
  const onUp = (e: React.MouseEvent) => {
    const d = dragRef.current;
    dragRef.current = null;
    if (!d) return;
    if (d.node) d.node.fixed = false;
    if (!d.moved) {
      const { px, py } = local(e);
      const n = nodeAt(px, py);
      // In the note view an empty click keeps the note; leaving it is the × or Escape.
      if (n || view !== "note") setSelected(n ? n.id : null);
    }
  };
  const onDouble = (e: React.MouseEvent) => {
    const { px, py } = local(e);
    const n = nodeAt(px, py);
    if (n && !n.dangling) navigate(href("note", n.name));
  };

  const zoom = (f: number) => {
    const c = canvasRef.current;
    if (!c) return;
    const px = c.clientWidth / 2,
      py = c.clientHeight / 2;
    const v = viewRef.current;
    const k = Math.min(6, Math.max(0.15, v.k * f));
    viewRef.current = { k, x: px - ((px - v.x) / v.k) * k, y: py - ((py - v.y) / v.k) * k };
    draw();
  };

  // The same moves for the keyboard: arrows pan, + and - zoom (below), n and p walk the
  // nodes in name order. Without them the canvas was a picture to anybody not holding a mouse.
  const pan = (dx: number, dy: number) => {
    viewRef.current = { ...viewRef.current, x: viewRef.current.x + dx, y: viewRef.current.y + dy };
    draw();
  };
  const onKey = (e: React.KeyboardEvent) => {
    const step = e.shiftKey ? 160 : 48;
    const moves: Record<string, [number, number]> = { ArrowLeft: [step, 0], ArrowRight: [-step, 0], ArrowUp: [0, step], ArrowDown: [0, -step] };
    const m = moves[e.key];
    if (m) {
      e.preventDefault();
      pan(m[0], m[1]);
    }
  };
  const ordered = useMemo(() => [...(sim?.nodes ?? [])].filter((n) => !matches || matches.has(n.id)).sort((a, b) => a.name.localeCompare(b.name)), [sim, matches]);
  const walk = (d: number) => {
    if (!ordered.length) return;
    const at = ordered.findIndex((n) => n.id === selected);
    const next = ordered[(at < 0 ? (d > 0 ? 0 : ordered.length - 1) : (at + d + ordered.length) % ordered.length)];
    if (next) setSelected(next.id);
  };

  const selNode = sim?.nodes.find((n) => n.id === selected) ?? null;
  const selData = selNode && g.data ? (g.data.nodes.find((n) => n.id === selNode.id) ?? null) : null;
  const rel = useMemo(() => (g.data && selData ? relations(g.data, selData.id) : null), [g.data, selData]);
  const toggleRing = (r: Ring) =>
    setRings((s) => {
      const x = new Set(s);
      x.has(r) ? x.delete(r) : x.add(r);
      return x;
    });

  useShortcuts(
    "graph",
    [
      { keys: "/", label: t.graph.keys.find, run: () => searchRef.current?.select() },
      { keys: "+", label: t.graph.keys.zoomIn, run: () => zoom(1.25) },
      { keys: "=", label: t.graph.keys.zoomIn, run: () => zoom(1.25), hidden: true },
      { keys: "-", label: t.graph.keys.zoomOut, run: () => zoom(0.8) },
      { keys: "0", label: t.graph.keys.fit, run: () => (fit(), draw()) },
      { keys: "Enter", label: t.graph.keys.open, run: () => {
          const target = selNode ?? (matches && sim ? sim.nodes.find((n) => matches.has(n.id)) : null);
          if (target && !target.dangling) navigate(href("note", target.name));
        }, inInputs: true },
      { keys: "Escape", label: t.graph.keys.clear, run: () => (setSelected(null), setQuery("")), inInputs: true },
      { keys: "n", label: t.graph.keys.nextNode, run: () => walk(1) },
      { keys: "p", label: t.graph.keys.prevNode, run: () => walk(-1) },
      { keys: "l", label: t.graph.keys.labels, run: () => setLabels((l) => (l === "auto" ? "all" : l === "all" ? "none" : "auto")) },
      { keys: "d", label: t.graph.keys.dangling, run: () => setShowDangling((v) => !v) },
    ],
    [selNode, matches, sim, t, ordered, selected],
  );

  const counts = useMemo(() => {
    if (!g.data) return null;
    return { nodes: g.data.nodes.length, edges: g.data.edges.length, dangling: g.data.dangling.length, shown: sim?.nodes.filter((n) => !n.dangling).length ?? 0 };
  }, [g.data, sim]);

  return (
    <div className="flex flex-col h-full">
      <div className="px-5 pt-5 bg-surface">
        <PageHeader icon="graph" title={t.nav.graph} sub={counts ? <span className="tnum">{t.graph.counts(counts)}</span> : null} />
      </div>
      <div className="px-5 py-2 border-b bg-surface flex flex-wrap items-center gap-x-4 gap-y-2 text-sm">
        <div className="seg" role="tablist" aria-label={t.graph.viewAria}>
          {(["truth", "note", "time"] as GraphView[]).map((v) => (
            <button key={v} role="tab" aria-selected={view === v} className={`seg-item ${view === v ? "is-on" : ""}`} onClick={() => {
                setView(v);
                setPlaying(false);
                // A selection belongs to the view it was made in; carried over it dims the
                // whole time axis to one neighbourhood.
                if (v !== "note") setSelected(null);
              }}>
              {t.graph.views[v]}
            </button>
          ))}
        </div>
        {view === "truth" ? (
          <label className="inline-flex items-center gap-1.5 text-fg-muted cursor-pointer">
            <input type="checkbox" checked={onlyValid} onChange={(e) => setOnlyValid(e.target.checked)} /> {t.graph.onlyValid}
          </label>
        ) : null}
        {view === "note" && !center ? <span className="text-fg-muted">{t.graph.notePick}</span> : null}
        {view === "time" && range && at !== null ? (
          <div className="flex items-center gap-2 flex-1 min-w-[16rem]">
            <button className="btn btn-sm" onClick={() => setPlaying((p) => !p)} aria-pressed={playing}>
              {playing ? t.graph.pause : t.graph.play}
            </button>
            <span className="tnum text-fg-faint text-xs">{day(range[0])}</span>
            <input type="range" className="flex-1" min={range[0]} max={range[1]} step={86400000} value={at} onChange={(e) => (setPlaying(false), setTimeAt(Number(e.target.value)))} aria-label={t.graph.timeAria} aria-valuetext={day(at)} />
            <span className="tnum font-mono text-sm">{day(at)}</span>
          </div>
        ) : null}
      </div>
      <div className="px-5 py-3 border-b bg-surface flex flex-wrap items-center gap-x-4 gap-y-2 text-sm">
        <input ref={searchRef} className="input w-52" placeholder={t.graph.findPlaceholder} value={query} onChange={(e) => setQuery(e.target.value)} aria-label={t.graph.findAria} />
        <div className="seg">
          {([0, 1, 2, 3, 4] as Ring[]).map((r) => (
            <button key={r} className={`seg-item ${rings.has(r) ? "is-on" : "opacity-50"}`} onClick={() => toggleRing(r)} aria-pressed={rings.has(r)} title={t.rings.label[r]}>
              <RingGlyph ring={r} size={9} />
              <span style={{ color: `var(--ring-${r})` }}>r{r}</span>
            </button>
          ))}
        </div>
        <label className="inline-flex items-center gap-1.5 text-fg-muted cursor-pointer">
          <input type="checkbox" checked={showDangling} onChange={(e) => setShowDangling(e.target.checked)} /> {t.graph.danglingAsIntent}
        </label>
        <label className="inline-flex items-center gap-1.5 text-fg-muted cursor-pointer">
          <input type="checkbox" checked={hideIsolated} onChange={(e) => setHideIsolated(e.target.checked)} /> {t.graph.hideIsolated}
        </label>
        <select className="input h-8 text-xs" value={labels} onChange={(e) => setLabels(e.target.value as typeof labels)} aria-label={t.graph.labelsAria}>
          <option value="auto">{t.graph.labelsAuto}</option>
          <option value="all">{t.graph.labelsAll}</option>
          <option value="none">{t.graph.labelsNone}</option>
        </select>
        <span className="ml-auto text-fg-faint tnum">
          <Kbd keys="0" /> {t.graph.fit} <Kbd keys="+" /> <Kbd keys="-" /> {t.graph.zoom}
        </span>
      </div>
      <details className="border-b bg-surface text-xs">
        <summary className="px-5 py-2 cursor-pointer text-fg-muted text-sm">{t.graph.nodeList(ordered.length)}</summary>
        <ul className="px-4 pb-2 max-h-40 overflow-auto scroll-thin columns-1 sm:columns-2 lg:columns-3 gap-4">
          {ordered.slice(0, 500).map((n) => (
            <li key={n.id} className="break-inside-avoid">
              <button type="button" className={`link font-mono text-left ${n.id === selected ? "font-semibold" : ""}`} aria-pressed={n.id === selected} onClick={() => setSelected(n.id)}>
                {n.dangling ? `${n.name} ?` : n.name}
              </button>
            </li>
          ))}
        </ul>
      </details>
      <div ref={wrapRef} className="relative flex-1 min-h-0">
        {g.error ? (
          <div className="p-4">
            <ErrorBanner error={g.error} onRetry={g.reload} />
          </div>
        ) : null}
        {g.loading && !g.data ? <Loading label={t.graph.loading} /> : null}
        {g.data && !g.data.nodes.length ? (
          <div className="p-6 max-w-md mx-auto">
            <Empty title={t.simpleNotes.emptyTitle} icon="graph" />
          </div>
        ) : null}
        <canvas
          ref={canvasRef}
          className="w-full h-full block cursor-grab active:cursor-grabbing"
          onWheel={onWheel}
          onPointerDown={onDown}
          onPointerMove={onMove}
          onPointerUp={onUp}
          onKeyDown={onKey}
          tabIndex={0}
          style={{ touchAction: "none" }}
          onPointerLeave={() => {
            setHover(null);
            if (dragRef.current?.node) dragRef.current.node.fixed = false;
            dragRef.current = null;
          }}
          onDoubleClick={onDouble}
          role="application"
          aria-label={t.graph.canvasAria}
          aria-describedby="graph-keys"
        />
        {hover && !dragRef.current ? (
          <div className="absolute pointer-events-none dialog px-2 py-1 text-xs" style={{ left: hover.px + 12, top: hover.py + 12 }}>
            <div className="flex items-center gap-1.5">
              {hover.node.dangling ? <Pill>{t.common.intent}</Pill> : <RingBadge ring={hover.node.ring} />}
              <span className="font-mono">{hover.node.name}</span>
            </div>
            <div className="text-fg-faint mt-0.5">{hover.node.dangling ? t.graph.hoverDangling(hover.node.degree) : t.graph.hoverNode(hover.node.kind, hover.node.degree)}</div>
          </div>
        ) : null}
        {selNode ? (
          <div className="absolute right-3 top-3 dialog w-72 p-3 text-sm">
            <div className="flex items-center gap-2">
              {selNode.dangling ? <Pill>{t.common.intent}</Pill> : <RingBadge ring={selNode.ring} showName />}
              <button className="ml-auto btn btn-ghost btn-sm btn-icon" onClick={() => setSelected(null)} aria-label={t.graph.clearSelection}>
                ×
              </button>
            </div>
            <div className="mt-1.5 font-mono break-words">{selNode.name}</div>
            <div className="mt-1 text-xs text-fg-muted">{selNode.dangling ? t.graph.selDangling(selNode.degree) : t.graph.selNode(selNode.kind, selNode.degree)}</div>
            {selData ? (
              <dl className="mt-2 grid grid-cols-[auto_1fr] gap-x-2 gap-y-0.5 text-xs">
                <dt className="text-fg-faint">{t.graph.created}</dt>
                <dd className="tnum">{selData.created.slice(0, 10)}</dd>
                <dt className="text-fg-faint">{t.graph.updated}</dt>
                <dd className="tnum">{selData.updated.slice(0, 10)}</dd>
                <dt className="text-fg-faint">{t.graph.evidenceLabel}</dt>
                <dd style={{ color: selData.evidence ? "var(--ok)" : undefined }}>{selData.evidence ? t.graph.evidence(selData.evidence) : t.graph.noEvidence}</dd>
                {selData.invalid_at ? (
                  <>
                    <dt className="text-fg-faint">{t.graph.invalidSince}</dt>
                    <dd className="tnum" style={{ color: "var(--warn)" }}>{selData.invalid_at.slice(0, 10)}</dd>
                  </>
                ) : null}
              </dl>
            ) : null}
            {rel ? (
              <div className="mt-2 space-y-1.5 text-xs max-h-64 overflow-auto scroll-thin">
                {(
                  [
                    [t.graph.replacedBy, rel.replacedBy ? [rel.replacedBy] : [], "var(--warn)"],
                    [t.graph.replaces, rel.replaces, "var(--warn)"],
                    [t.graph.linksIn(rel.linksIn.length), rel.linksIn, undefined],
                    [t.graph.linksOut(rel.linksOut.length), rel.linksOut, undefined],
                  ] as const
                ).map(([label, list, color]) =>
                  list.length ? (
                    <div key={label}>
                      <div className="text-fg-faint" style={{ color }}>{label}</div>
                      <ul>
                        {list.map((n) => (
                          <li key={n.id}>
                            <button type="button" className="link font-mono text-left break-all" onClick={() => setSelected(n.id)}>
                              {n.name}
                            </button>
                          </li>
                        ))}
                      </ul>
                    </div>
                  ) : null,
                )}
              </div>
            ) : null}
            {!selNode.dangling ? (
              <div className="mt-2 flex gap-1.5">
                <a className="btn btn-sm btn-primary" href={href("note", selNode.name)}>
                  {t.common.open} <Kbd keys="Enter" className="opacity-70" />
                </a>
                <a className="btn btn-sm" href={href("search", null, { q: selNode.name.replace(/-/g, " ") })}>
                  {t.graph.recall}
                </a>
              </div>
            ) : null}
          </div>
        ) : null}
        <div className="absolute left-3 right-3 bottom-3 sm:right-auto panel px-2.5 py-1.5 text-2xs text-fg-muted flex flex-wrap items-center gap-x-3 gap-y-1">
          {([0, 1, 2, 3, 4] as Ring[]).map((r) => (
            <span key={r} className="inline-flex items-center gap-1">
              <RingGlyph ring={r} size={9} /> r{r}
            </span>
          ))}
          <span className="inline-flex items-center gap-1">
            <span className="inline-block w-[9px] h-[9px] rounded-full border border-dashed border-fg-faint" /> {t.common.intent}
          </span>
          <span className="inline-flex items-center gap-1">
            <span className="inline-block w-4 h-[2px]" style={{ background: "var(--warn)" }} />
            <span style={{ color: "var(--warn)" }}>▸</span> {t.graph.legendReplaces}
          </span>
          <span className="inline-flex items-center gap-1">
            <span className="font-bold" style={{ color: "var(--ok)" }}>✓</span> {t.graph.legendEvidence}
          </span>
          <span className="inline-flex items-center gap-1 opacity-40">
            <span className="inline-block w-[9px] h-[9px] rounded-full bg-fg-muted" /> {t.graph.legendStale}
          </span>
          <span id="graph-keys" className="text-fg-faint">{t.graph.legendHint} {t.graph.keyboardHint}</span>
        </div>
      </div>
    </div>
  );
}
