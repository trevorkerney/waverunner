import {
  useCallback,
  useDeferredValue,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
  type RefObject,
} from "react";
import { invoke } from "@tauri-apps/api/core";
import { Clock, ListMusic, Search } from "lucide-react";
import { Spinner } from "./ui/spinner";
import { ClearableInput } from "./ui/clearable-input";
import { WindowedGrid } from "./WindowedGrid";
import { makeDoc, parseQuery, type Doc } from "@/lib/searchMatch";
import type { GenreSummary, PlaylistSummary, SearchSection } from "../types";

/**
 * What a music and a video library's Search pages share: the box, the chips
 * per kind of result, recent searches, and sections that show a few results
 * each until one is opened. The pages (music/SearchPage, VideoSearchPage)
 * read their library, match it, and hand over the sections.
 */

// Same card width as the Artists page.
const COLUMN_MIN = 160;
const COLUMN_GAP = 12;
export const FEW_CHIPS = 12;
const MAX_RECENT = 10;

// What each list looks like to the matcher, kept with the list: coming back
// to the page doesn't fold ten thousand titles again.
const docsOf = new WeakMap<object, unknown>();
export function docsFor<T>(list: T[] | null | undefined, make: (item: T) => Doc<T>): Doc<T>[] {
  if (!list) return [];
  let docs = docsOf.get(list) as Doc<T>[] | undefined;
  if (!docs) {
    docs = list.map(make);
    docsOf.set(list, docs);
  }
  return docs;
}

export const genreDoc = (g: GenreSummary) => makeDoc(g, g.name, { weight: g.count });
export const playlistDoc = (p: PlaylistSummary) => makeDoc(p, p.title);

export const RESULT_CHIP =
  "flex max-w-full items-center gap-2 rounded-md border bg-card px-3 py-2 text-sm transition-colors hover:bg-accent hover:text-accent-foreground";

/** The query as the results use it, and the library's recent searches: what
 *  was typed when a result was used. */
export function useSearchQuery(libraryId: string, query: string) {
  // The box stays ahead of the results while they're worked out.
  const settled = useDeferredValue(query);
  const parsed = useMemo(() => parseQuery(settled), [settled]);

  const recentKey = `recent_searches:${libraryId}`;
  const [recent, setRecent] = useState<string[]>([]);
  useEffect(() => {
    let cancelled = false;
    invoke<Record<string, string>>("get_settings")
      .then((s) => {
        const saved: unknown = JSON.parse(s[recentKey] || "[]");
        if (!cancelled && Array.isArray(saved)) setRecent(saved.filter((q) => typeof q === "string"));
      })
      .catch(() => {});
    return () => {
      cancelled = true;
    };
  }, [recentKey]);
  const saveRecent = useCallback(
    (next: string[]) => {
      setRecent(next);
      invoke("set_setting", { key: recentKey, value: JSON.stringify(next) }).catch(() => {});
    },
    [recentKey],
  );
  const latest = useRef({ query, recent });
  latest.current = { query, recent };
  /** Call when a result is used. */
  const remember = useCallback(() => {
    const q = latest.current.query.trim();
    if (!q) return;
    const others = latest.current.recent.filter((r) => r.toLowerCase() !== q.toLowerCase());
    saveRecent([q, ...others].slice(0, MAX_RECENT));
  }, [saveRecent]);

  return { query, settled, parsed, recent, saveRecent, remember };
}

/** One kind of result. */
export interface ResultSection {
  id: SearchSection;
  label: string;
  count: number;
  /** How many it shows while every section does; absent = one row of cards. */
  few?: number;
  /** `open`: the section is on its own, so all of it. `columns`: how many
   *  cards make one row. */
  render: (shown: { open: boolean; columns: number }) => ReactNode;
}

/** Cards of one kind: a row of them, or all when the section is open. */
export function ResultCards<T>({
  items,
  renderItem,
  shown,
  rowHeight,
  resetKey,
  scrollRef,
}: {
  items: T[];
  renderItem: (item: T) => ReactNode;
  shown: { open: boolean; columns: number };
  /** Roughly, until the rows are measured. */
  rowHeight: number;
  resetKey: string;
  scrollRef: RefObject<HTMLDivElement | null>;
}) {
  return shown.open ? (
    <WindowedGrid
      items={items}
      renderItem={renderItem}
      scrollRef={scrollRef}
      minColumnWidth={COLUMN_MIN}
      estimateRowHeight={rowHeight}
      resetKey={resetKey}
      className="grid gap-x-3 gap-y-1"
    />
  ) : (
    <div
      className="grid justify-items-center gap-x-3"
      style={{ gridTemplateColumns: `repeat(auto-fill, minmax(${COLUMN_MIN}px, 1fr))` }}
    >
      {items.slice(0, shown.columns).map(renderItem)}
    </div>
  );
}

function Section({
  title,
  count,
  onShowAll,
  children,
}: {
  title: string;
  count: number;
  /** Offered when there is more than the section shows. */
  onShowAll?: () => void;
  children: ReactNode;
}) {
  return (
    <section className="pb-6">
      <div className="flex items-baseline gap-2 pb-2">
        <h2 className="font-heading text-lg font-semibold">{title}</h2>
        <span className="text-sm text-muted-foreground">{count.toLocaleString()}</span>
        {onShowAll && (
          <button onClick={onShowAll} className="ml-auto text-xs text-muted-foreground hover:text-foreground hover:underline">
            Show all
          </button>
        )}
      </div>
      {children}
    </section>
  );
}

export function SearchShell({
  search,
  onQueryChange,
  placeholder,
  section,
  onSectionChange,
  sections,
  failed,
  nothing = "Nothing matches",
  scrollRef,
}: {
  search: ReturnType<typeof useSearchQuery>;
  onQueryChange: (q: string) => void;
  placeholder: string;
  /** One kind of result on its own, all of it; null = every kind, a few each. */
  section: SearchSection | null;
  onSectionChange: (s: SearchSection | null) => void;
  /** Every kind, found or not, in page order; null while the library is read. */
  sections: ResultSection[] | null;
  /** Why the library couldn't be read. */
  failed: string | null;
  nothing?: string;
  scrollRef: RefObject<HTMLDivElement | null>;
}) {
  const { query, settled, parsed, recent, saveRecent, remember } = search;
  const found = parsed ? (sections?.filter((s) => s.count > 0) ?? null) : null;
  const total = found?.reduce((n, s) => n + s.count, 0) ?? 0;
  // A new query may leave the open section empty; show what there is.
  const open = found?.find((s) => s.id === section)?.id ?? null;

  // How many cards make one row, for the few shown of each kind.
  const bodyRef = useRef<HTMLDivElement | null>(null);
  const setBody = useCallback(
    (el: HTMLDivElement | null) => {
      scrollRef.current = el;
      bodyRef.current = el;
    },
    [scrollRef],
  );
  const [columns, setColumns] = useState(6);
  useLayoutEffect(() => {
    const el = bodyRef.current;
    if (!el) return;
    const measure = () => {
      const style = getComputedStyle(el);
      const width = el.clientWidth - parseFloat(style.paddingLeft) - parseFloat(style.paddingRight);
      if (width > 0) setColumns(Math.max(1, Math.floor((width + COLUMN_GAP) / (COLUMN_MIN + COLUMN_GAP))));
    };
    measure();
    const ro = new ResizeObserver(measure);
    ro.observe(el);
    return () => ro.disconnect();
  }, []);

  // New results start at the top. (Not on arrival: Back restores the scroll.)
  const shownKey = `${settled}|${open ?? ""}`;
  const scrolledFor = useRef(shownKey);
  useLayoutEffect(() => {
    if (scrolledFor.current === shownKey) return;
    scrolledFor.current = shownKey;
    if (scrollRef.current) scrollRef.current.scrollTop = 0;
  }, [shownKey, scrollRef]);

  const chipClass = (active: boolean) =>
    `shrink-0 rounded-full px-3 py-1 text-sm transition-colors ${
      active
        ? "bg-primary font-medium text-primary-foreground"
        : "bg-secondary text-secondary-foreground hover:bg-accent"
    }`;
  const chipCount = (active: boolean) =>
    `ml-1.5 text-xs ${active ? "text-primary-foreground/70" : "text-muted-foreground"}`;

  return (
    <div className="flex min-h-0 flex-1 flex-col">
      {/* Stays put while the results scroll. */}
      <div className="shrink-0 px-6 pt-4">
        <div className="relative flex max-w-2xl">
          <Search size={16} className="absolute left-3 top-1/2 z-10 -translate-y-1/2 text-muted-foreground" />
          <ClearableInput
            // Ready to type in on a fresh visit; Back to results leaves the
            // focus alone.
            autoFocus={query === ""}
            value={query}
            onValueChange={(v) => {
              onQueryChange(v);
              // An emptied box starts over.
              if (v.trim() === "") onSectionChange(null);
            }}
            onKeyDown={(e) => {
              if (e.key === "Enter") remember();
            }}
            placeholder={placeholder}
            className="h-10 pl-9 text-base"
          />
        </div>
        {found && total > 0 && (
          <div className="flex flex-wrap gap-1.5 pt-3">
            <button onClick={() => onSectionChange(null)} className={chipClass(open === null)}>
              All
              <span className={chipCount(open === null)}>{total.toLocaleString()}</span>
            </button>
            {found.map((s) => (
              <button
                key={s.id}
                onClick={() => onSectionChange(open === s.id ? null : s.id)}
                className={chipClass(open === s.id)}
              >
                {s.label}
                <span className={chipCount(open === s.id)}>{s.count.toLocaleString()}</span>
              </button>
            ))}
          </div>
        )}
      </div>

      <div
        ref={setBody}
        className="mt-4 min-h-0 flex-1 overflow-y-auto px-6 pb-8 [scrollbar-gutter:stable]"
      >
        {!parsed ? (
          recent.length > 0 && (
            <>
              <div className="flex items-baseline gap-3 pb-2">
                <h2 className="text-sm font-medium text-muted-foreground">Recent searches</h2>
                <button
                  onClick={() => saveRecent([])}
                  className="text-xs text-muted-foreground hover:text-foreground hover:underline"
                >
                  Clear
                </button>
              </div>
              <div className="flex flex-wrap gap-2">
                {recent.map((q) => (
                  <button key={q} onClick={() => onQueryChange(q)} className={RESULT_CHIP}>
                    <Clock size={13} className="shrink-0 text-muted-foreground" />
                    <span className="truncate">{q}</span>
                  </button>
                ))}
              </div>
            </>
          )
        ) : failed ? (
          <p className="py-8 text-center text-sm text-muted-foreground">Couldn’t read the library: {failed}</p>
        ) : !found ? (
          <div className="flex justify-center py-12 text-muted-foreground">
            <Spinner className="size-6" />
          </div>
        ) : total === 0 ? (
          <p className="py-8 text-center text-sm text-muted-foreground">
            {nothing} “{settled.trim()}”.
          </p>
        ) : (
          found
            .filter((s) => open === null || open === s.id)
            .map((s) => (
              <Section
                key={s.id}
                title={s.label}
                count={s.count}
                onShowAll={open === null && s.count > (s.few ?? columns) ? () => onSectionChange(s.id) : undefined}
              >
                {s.render({ open: open === s.id, columns })}
              </Section>
            ))
        )}
      </div>
    </div>
  );
}

/** Genres found, as chips with their counts. */
export function GenreChips({ genres, open, onOpen }: {
  genres: GenreSummary[];
  open: boolean;
  onOpen: (genre: string) => void;
}) {
  return (
    <div className="flex flex-wrap gap-2">
      {(open ? genres : genres.slice(0, FEW_CHIPS)).map((g) => (
        <button key={g.name} onClick={() => onOpen(g.name)} className={RESULT_CHIP}>
          <span className="truncate">{g.name}</span>
          <span className="text-xs text-muted-foreground">{g.count}</span>
        </button>
      ))}
    </div>
  );
}

/** Playlists found, as chips with their counts. */
export function PlaylistChips({ playlists, open, onOpen }: {
  playlists: PlaylistSummary[];
  open: boolean;
  onOpen: (playlist: PlaylistSummary) => void;
}) {
  return (
    <div className="flex flex-wrap gap-2">
      {(open ? playlists : playlists.slice(0, FEW_CHIPS)).map((p) => (
        <button key={p.id} onClick={() => onOpen(p)} className={RESULT_CHIP}>
          <ListMusic size={14} className="shrink-0 text-muted-foreground" />
          <span className="truncate">{p.title}</span>
          <span className="text-xs text-muted-foreground">{p.root_item_count}</span>
        </button>
      ))}
    </div>
  );
}
