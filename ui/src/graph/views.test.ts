import { describe, expect, it } from "vitest";
import type { Graph, GraphEdge, GraphNode } from "@/api/client";
import { neighbourhood, radialLayout, relations, staleSince, timeRange } from "./views";

const node = (id: string, created: string, extra: Partial<GraphNode> = {}): GraphNode =>
  ({ id, name: id, ring: 2, kind: "knowledge", links_in: 0, links_out: 0, created: `${created}T00:00:00Z`, updated: `${created}T00:00:00Z`, ...extra }) as GraphNode;
const link = (from: string, to: string, kind: GraphEdge["kind"] = "link"): GraphEdge => ({ from, to, kind });
const graph = (nodes: GraphNode[], edges: GraphEdge[]): Graph => ({ nodes, edges, dangling: [] }) as unknown as Graph;
const day = (d: string) => Date.parse(`${d}T00:00:00Z`);

describe("staleSince", () => {
  it("dates a replaced note by its replacement and an expired one by invalid_at, the earlier wins", () => {
    const g = graph(
      [
        node("v1", "2026-09-01", { superseded_by: "v2" }),
        node("v2", "2026-10-01"),
        node("expired", "2026-09-01", { invalid_at: "2026-09-15T00:00:00Z" }),
        node("both", "2026-09-01", { superseded_by: "v2", invalid_at: "2026-09-20T00:00:00Z" }),
        node("orphan", "2026-09-01", { superseded_by: "gone", updated: "2026-11-01T00:00:00Z" }),
      ],
      [],
    );
    const s = staleSince(g);
    expect(s.get("v1")).toBe(day("2026-10-01"));
    expect(s.get("expired")).toBe(day("2026-09-15"));
    expect(s.get("both")).toBe(day("2026-09-20"));
    expect(s.get("orphan")).toBe(day("2026-11-01"));
    expect(s.has("v2")).toBe(false);
  });
});

describe("timeRange", () => {
  it("runs from the first created to the last created or updated", () => {
    const g = graph([node("a", "2026-09-01"), node("b", "2026-10-01", { updated: "2026-12-04T00:00:00Z" })], []);
    expect(timeRange(g)).toEqual([day("2026-09-01"), day("2026-12-04")]);
    expect(timeRange(graph([], []))).toBeNull();
  });
});

describe("neighbourhood", () => {
  it("reaches two steps in either direction and no further", () => {
    const g = graph(
      ["c", "a", "b", "x", "far"].map((i) => node(i, "2026-09-01")),
      [link("a", "c"), link("c", "b", "supersedes"), link("x", "a"), link("far", "x")],
    );
    const d = neighbourhood(g, "c");
    expect(Object.fromEntries(d)).toEqual({ c: 0, a: 1, b: 1, x: 2 });
  });
});

describe("radialLayout", () => {
  it("puts the centre at the origin and each step on its own circle, the same every time", () => {
    const dist = new Map([["c", 0], ["b", 1], ["a", 1], ["x", 2]]);
    const p = radialLayout(dist, (i) => i, 100);
    expect(p.get("c")).toEqual({ x: 0, y: 0 });
    const r = (id: string) => Math.hypot(p.get(id)!.x, p.get(id)!.y);
    expect(r("a")).toBeCloseTo(100);
    expect(r("b")).toBeCloseTo(100);
    expect(r("x")).toBeCloseTo(200);
    expect(radialLayout(new Map([...dist].reverse()), (i) => i, 100)).toEqual(p);
  });
});

describe("relations", () => {
  it("separates links from replacements, in both directions", () => {
    const g = graph(
      ["n", "in1", "out1", "old", "new"].map((i) => node(i, "2026-09-01")),
      [link("in1", "n"), link("n", "out1"), link("n", "old", "supersedes"), link("new", "n", "supersedes")],
    );
    const r = relations(g, "n");
    expect(r.linksIn.map((x) => x.id)).toEqual(["in1"]);
    expect(r.linksOut.map((x) => x.id)).toEqual(["out1"]);
    expect(r.replaces.map((x) => x.id)).toEqual(["old"]);
    expect(r.replacedBy?.id).toBe("new");
  });
});
