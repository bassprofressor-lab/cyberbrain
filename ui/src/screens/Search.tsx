import { useEffect, useMemo, useRef, useState } from "react";
import { api, ApiError, type Hit, type RecallResult, type Ring } from "@/api/client";
import { CitationChip } from "@/components/Citation";
import { RingBadge, RingLegend } from "@/components/RingBadge";
import { useToast } from "@/components/Toast";
import { PageHeader } from "@/components/design";
import { Empty, ErrorBanner, Kbd, Pill } from "@/components/ui";
import { copyText } from "@/lib/clipboard";
import { absTime, dec, highlight, shortDate } from "@/lib/format";
import { useT } from "@/lib/i18n";
import { useShortcuts } from "@/lib/keys";
import { href, navigate, type Route } from "@/lib/router";
import { toApiError } from "@/lib/useAsync";
import { DictateButton, appendDictation } from "@/components/Dictate";

export function SearchScreen({ route }: { route: Route }) {
  const t = useT();
  const toast = useToast();
  const inputRef = useRef<HTMLInputElement>(null);
  const listRef = useRef<HTMLOListElement>(null);
  const [q, setQ] = useState(route.query.get("q") ?? "");
  const [n, setN] = useState(Number(route.query.get("n") ?? 8) || 8);
  const [ring, setRing] = useState<Ring | null>(route.query.has("ring") ? (Number(route.query.get("ring")) as Ring) : null);
  // "As of": judge validity on that day instead of today (`recall --stand`).
  const [stand, setStand] = useState(/^\d{4}-\d{2}-\d{2}$/.test(route.query.get("stand") ?? "") ? (route.query.get("stand") as string) : "");
  const [result, setResult] = useState<RecallResult | null>(null);
  const [error, setError] = useState<ApiError | null>(null);
  const [loading, setLoading] = useState(false);
  const [sel, setSel] = useState(0);
  const [expanded, setExpanded] = useState<Set<string>>(new Set());
  const gen = useRef(0);

  // The URL is the state of record so a search can be bookmarked and shared with an agent.
  useEffect(() => {
    const timer = setTimeout(() => navigate(href("search", null, { q: q || undefined, n: n !== 8 ? n : undefined, ring: ring ?? undefined, stand: stand || undefined }), true), 150);
    return () => clearTimeout(timer);
  }, [q, n, ring, stand]);

  useEffect(() => {
    const query = q.trim();
    if (!query) {
      gen.current++; // see Ask: a late answer must not refill the cleared box
      setResult(null);
      setError(null);
      setLoading(false);
      return;
    }
    const g = ++gen.current;
    setLoading(true);
    const timer = setTimeout(() => {
      const params: Parameters<typeof api.recall>[0] = { q: query, n };
      if (ring !== null) params.ring = ring;
      if (stand) params.stand = stand;
      api.recall(params).then(
        (r) => {
          if (g !== gen.current) return;
          setResult(r);
          setError(null);
          setLoading(false);
          setSel(0);
          setExpanded(new Set());
        },
        (e) => {
          if (g !== gen.current) return;
          setError(toApiError(e));
          setLoading(false);
        },
      );
    }, 220);
    return () => clearTimeout(timer);
  }, [q, n, ring, stand]);

  useEffect(() => {
    inputRef.current?.focus();
  }, []);

  useEffect(() => {
    listRef.current?.children[sel]?.scrollIntoView({ block: "nearest" });
  }, [sel]);

  const hits = result?.hits ?? [];
  const top = hits[0]?.score ?? 1;
  const current = hits[sel];

  const copyCitation = async (h: Hit | undefined) => {
    if (!h) return;
    (await copyText(h.citation)) ? toast(t.citation.copied(h.citation)) : toast(t.citation.clipboardUnavailable, "err");
  };
  const copyAll = async () => {
    if (!hits.length) return;
    const text = hits.map((h) => h.citation).join("\n");
    (await copyText(text)) ? toast(t.citation.copiedN(hits.length)) : toast(t.citation.clipboardUnavailable, "err");
  };
  const move = (d: number) => {
    if (!hits.length) return;
    setSel((s) => Math.min(hits.length - 1, Math.max(0, s + d)));
    if (document.activeElement === inputRef.current) inputRef.current?.blur();
  };
  const openSelected = () => {
    if (current) navigate(href("note", current.note_name, { block: current.block_idx }));
  };
  const toggleExpand = (c: string) =>
    setExpanded((s) => {
      const x = new Set(s);
      x.has(c) ? x.delete(c) : x.add(c);
      return x;
    });

  useShortcuts(
    "search",
    [
      { keys: "/", label: t.search.keys.focus, run: () => inputRef.current?.select() },
      { keys: "Mod+k", label: t.search.keys.focus, run: () => inputRef.current?.select(), inInputs: true, hidden: true },
      { keys: "ArrowDown", label: t.search.keys.next, run: () => move(1), inInputs: true },
      { keys: "ArrowUp", label: t.search.keys.prev, run: () => move(-1), inInputs: true },
      { keys: "j", label: t.search.keys.next, run: () => move(1) },
      { keys: "k", label: t.search.keys.prev, run: () => move(-1) },
      { keys: "c", label: t.search.keys.copy, run: () => copyCitation(current) },
      { keys: "y", label: t.search.keys.copy, run: () => copyCitation(current), hidden: true },
      { keys: "Shift+C", label: t.search.keys.copyAll, run: copyAll },
      { keys: "Enter", label: t.search.keys.open, run: openSelected },
      { keys: "e", label: t.search.keys.expand, run: () => current && toggleExpand(current.citation) },
      { keys: "Escape", label: t.search.keys.back, run: () => inputRef.current?.select(), inInputs: true },
    ],
    [hits, sel, current, t],
  );

  const ringOptions = useMemo(() => [null, 0, 1, 2, 3, 4] as Array<Ring | null>, []);

  return (
    <div className="flex flex-col h-full">
      <div className="px-5 pt-5 pb-4 border-b bg-surface">
        <PageHeader icon="search" title={t.nav.search} className="mb-4" />
        <div className="flex gap-2 items-center">
          <div className="relative flex-1">
            <input
              ref={inputRef}
              className="input w-full pl-3 pr-16"
              placeholder={t.search.placeholder}
              value={q}
              onChange={(e) => setQ(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "Enter" && hits.length) {
                  e.preventDefault();
                  inputRef.current?.blur();
                  setSel(0);
                }
              }}
              spellCheck={false}
              autoComplete="off"
              aria-label={t.search.aria}
            />
            <span className="absolute right-2 top-1/2 -translate-y-1/2 text-fg-faint text-2xs hidden sm:inline-flex gap-1">
              <Kbd keys="/" />
            </span>
          </div>
          <DictateButton onText={(s) => setQ((cur) => appendDictation(cur, s, false))} />
          <select className="input" value={n} onChange={(e) => setN(Number(e.target.value))} aria-label={t.search.nAria} title={t.search.nTitle}>
            {[8, 16, 32, 64].map((v) => (
              <option key={v} value={v}>
                {t.search.nOption(v)}
              </option>
            ))}
          </select>
        </div>
        <div className="mt-2.5 flex items-center gap-2 flex-wrap">
          <label className="label inline-flex items-center gap-1.5" title={t.search.stand.title}>
            {t.search.stand.label}
            <input type="date" className="input h-8 text-xs" value={stand} onChange={(e) => setStand(e.target.value)} aria-label={t.search.stand.aria} />
          </label>
          {stand ? (
            <button type="button" className="btn btn-ghost btn-sm" onClick={() => setStand("")}>
              {t.search.stand.clear}
            </button>
          ) : null}
          <span className="label ml-2">{t.common.ring}</span>
          <div className="seg" role="group" aria-label={t.common.ring}>
            {ringOptions.map((r) => (
              <button
                key={String(r)}
                className={`seg-item ${ring === r ? "is-on" : ""}`}
                onClick={() => setRing(r)}
                aria-pressed={ring === r}
                style={r !== null && ring !== r ? { color: `var(--ring-${r})` } : undefined}
              >
                {r === null ? t.common.all : `r${r}`}
              </button>
            ))}
          </div>
          <span className="ml-auto text-2xs text-fg-faint tnum">
            {loading ? t.common.searching : result ? t.search.stats(result.mode, Math.round(result.elapsed_ms), result.params.k_lex, result.params.k_sem) : ""}
          </span>
        </div>
      </div>

      <div className="flex-1 overflow-auto scroll-thin px-5 py-4">
        {error ? <ErrorBanner error={error} /> : null}

        {!q.trim() ? (
          <div className="max-w-2xl mx-auto mt-10">
            <Empty title={t.search.emptyTitle} icon="search">
              <div className="mt-4 flex flex-wrap justify-center gap-1.5">
                {t.search.examples.map((ex) => (
                  <button key={ex} className="btn btn-sm" onClick={() => setQ(ex)}>
                    {ex}
                  </button>
                ))}
              </div>
            </Empty>
            <div className="panel p-5 mt-6 grid gap-5 sm:grid-cols-2 text-sm">
              <div>
                <div className="label mb-2">{t.search.keysTitle}</div>
                <ul className="space-y-1.5">
                  {[
                    ["/", t.search.keyList.focus],
                    [`↓ ↑ ${t.common.or} j k`, t.search.keyList.move],
                    ["c", t.search.keyList.copy],
                    ["Shift+C", t.search.keyList.copyAll],
                    ["↵", t.search.keyList.open],
                    ["e", t.search.keyList.expand],
                    ["?", t.search.keyList.help],
                  ].map(([k, v]) => (
                    <li key={k} className="flex justify-between gap-3">
                      <span className="text-fg-muted">{v}</span>
                      <span className="flex gap-0.5">
                        {(k as string).split(" ").map((x, i) => (
                          <kbd key={i} className="kbd">
                            {x}
                          </kbd>
                        ))}
                      </span>
                    </li>
                  ))}
                </ul>
              </div>
              <div>
                <div className="label mb-2">{t.search.ringsTitle}</div>
                <RingLegend className="flex-col !gap-y-1.5" />
                <p className="mt-3 text-fg-faint leading-relaxed">{t.search.scoring}</p>
              </div>
            </div>
          </div>
        ) : null}

        {result && q.trim() ? (
          <>
            {result.conflicts.length ? (
              <div className="alert alert-warn mb-3" role="note">
                <div className="flex items-center gap-2 text-sm font-medium text-warn">
                  {t.search.conflicts(result.conflicts.length)}
                </div>
                <ul className="mt-2 space-y-2">
                  {result.conflicts.map((c, i) => (
                    <li key={i} className="text-xs">
                      <div className="flex flex-wrap items-center gap-2">
                        <span className="text-fg-muted w-12">{t.search.wins}</span>
                        <CitationChip citation={c.winner} size="sm" />
                        <span className="text-fg-muted w-12 sm:ml-3">{t.search.loses}</span>
                        <CitationChip citation={c.loser} size="sm" />
                      </div>
                      <div className="mt-1 text-fg-muted">{c.reason}</div>
                    </li>
                  ))}
                </ul>
              </div>
            ) : null}

            {result.disagreements?.map((d) => (
              <div key={d.older_citation + d.newer_citation} className="alert alert-warn mb-3" role="note">
                <div className="text-sm font-medium text-warn">{t.search.disagree}</div>
                <ul className="mt-2 space-y-2 text-xs">
                  {[
                    { when: t.search.older, cit: d.older_citation, says: d.older_says },
                    { when: t.search.newer, cit: d.newer_citation, says: d.newer_says },
                  ].map((x) => (
                    <li key={x.cit} className="flex flex-wrap items-center gap-2">
                      <span className="text-fg-muted w-12">{x.when}</span>
                      <CitationChip citation={x.cit} size="sm" />
                      <span className="text-fg-muted">{x.says}</span>
                    </li>
                  ))}
                </ul>
              </div>
            ))}

            {hits.length === 0 && !loading ? (
              <Empty title={t.search.noHits(q, ring)} icon="search">
                {ring !== null ? t.search.tryAllRings : t.search.tryWords}
              </Empty>
            ) : null}

            <ol ref={listRef} className="space-y-1.5" aria-label={t.search.hitsAria}>
              {hits.map((h, i) => {
                const isSel = i === sel;
                const open = expanded.has(h.citation);
                return (
                  <li
                    key={h.citation}
                    className={`panel px-4 py-3 cursor-default ${isSel ? "row-selected" : ""}`}
                    onClick={() => setSel(i)}
                    onDoubleClick={() => navigate(href("note", h.note_name, { block: h.block_idx }))}
                    aria-selected={isSel}
                  >
                    <div className="flex items-center gap-2 flex-wrap">
                      <span className="font-mono text-2xs text-fg-faint tnum w-5">{i + 1}</span>
                      <RingBadge ring={h.ring} />
                      <a href={href("note", h.note_name, { block: h.block_idx })} className="link font-medium text-sm truncate max-w-[40%]" onClick={(e) => e.stopPropagation()}>
                        {h.note_name}
                      </a>
                      <span className="text-2xs text-fg-faint tnum">#{h.block_idx}</span>
                      {h.superseded_by ? <Pill tone="warn" title={t.search.badge.supersededTitle(h.superseded_by)}>{t.search.badge.superseded}</Pill> : null}
                      {h.invalid_at ? <Pill tone="warn" title={absTime(h.invalid_at)}>{t.search.badge.invalid}</Pill> : null}
                      {h.valid_from ? <Pill title={absTime(h.valid_from)}>{t.search.badge.notYet(shortDate(h.valid_from))}</Pill> : null}
                      {h.code_changed?.length ? (
                        <Pill tone="warn" title={t.search.badge.codeChangedTitle(h.code_changed.map((d) => (d.lines ? `${d.path}:${d.lines}` : d.path)).join(", "))}>
                          {t.search.badge.codeChanged}
                        </Pill>
                      ) : null}
                      {h.signed_off ? <Pill title={absTime(h.signed_off.at)}>{t.search.badge.checked(h.signed_off.by, shortDate(h.signed_off.at))}</Pill> : null}
                      <CitationChip citation={h.citation} ring={h.ring} className="ml-auto" />
                      <ScoreBar score={h.score} top={top} />
                      <span className="hidden md:inline-flex gap-1">
                        {h.sources.length ? (
                          h.sources.map((s) => <Pill key={s}>{s === "lexical" ? "lex" : "sem"}</Pill>)
                        ) : (
                          <span className="text-2xs text-fg-faint" title={t.search.srcUnknownTitle}>
                            {t.search.srcUnknown}
                          </span>
                        )}
                      </span>
                    </div>
                    <div className={`mt-1.5 pl-7 text-sm leading-relaxed text-fg whitespace-pre-wrap break-words ${open ? "" : "line-clamp-4"}`} onClick={() => toggleExpand(h.citation)}>
                      {highlight(h.text, q).map((p, j) => (p.hit ? <mark key={j}>{p.t}</mark> : <span key={j}>{p.t}</span>))}
                    </div>
                  </li>
                );
              })}
            </ol>

            {result.caveats.length ? (
              <ul className="mt-3 space-y-0.5">
                {result.caveats.map((c, i) => (
                  <li key={i} className={`text-xs ${/skipped|disabled|not configured/i.test(c) ? "text-warn" : "text-fg-faint"}`}>
                    {c}
                  </li>
                ))}
              </ul>
            ) : null}
          </>
        ) : null}
      </div>
    </div>
  );
}

function ScoreBar({ score, top }: { score: number; top: number }) {
  const t = useT();
  const pct = top > 0 ? Math.max(4, Math.round((score / top) * 100)) : 0;
  return (
    <span className="inline-flex items-center gap-1.5 w-24" title={t.search.scoreTitle(score)}>
      <span className="h-1.5 flex-1 rounded-sm bg-surface-3 overflow-hidden">
        <span className="block h-full bg-accent" style={{ width: `${pct}%` }} />
      </span>
      <span className="font-mono text-2xs text-fg-muted tnum w-10 text-right">{dec(score, 4)}</span>
    </span>
  );
}
