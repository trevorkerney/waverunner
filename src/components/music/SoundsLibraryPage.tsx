import { memo, useCallback, useEffect, useMemo, useRef, useState, type MouseEvent as ReactMouseEvent } from "react";
import { invoke } from "@tauri-apps/api/core";
import { useListWindow } from "@/hooks/useListWindow";
import { Play, Waves, Tags, ListPlus, ListStart, ListEnd } from "lucide-react";
import { Spinner } from "../ui/spinner";
import { ClearableInput } from "../ui/clearable-input";
import {
  ContextMenu,
  ContextMenuTrigger,
  ContextMenuContent,
  ContextMenuItem,
} from "../ui/context-menu";
import { AddToPlaylistDialog } from "../AddToPlaylistDialog";
import { EditCategoriesDialog, type CategoryEditTarget } from "./EditCategoriesDialog";
import { useDeselectOnBackgroundClick } from "./useTrackSelection";
import { PlayingIndicator } from "./PlayingIndicator";
import { LoveButton, LoveMenuItem } from "./LoveButton";
import { RevealMenuItem } from "./RevealMenuItem";
import { CodecBadge } from "./CodecBadge";
import { LibraryTrackRow, MusicQueueItem } from "../../types";
import { fmtTrackTime, trackDisplayTitle } from "./musicQueue";
import { usePlaylistsOffered, useServerLibrary } from "@/lib/serverLibrary";
import { useLikedOnly, useLikedRows } from "@/lib/likedFilter";

interface SoundsLibraryPageProps {
  libraryId: string;
  onPlayQueue: (items: MusicQueueItem[], startIndex: number) => void;
  /** Sound currently loaded in the player, for row highlighting. */
  currentTrackId: number | null;
  playing?: boolean;
  /** A sound was added to a playlist — the host refreshes playlist counts. */
  onPlaylistsChanged?: () => void;
  onEnqueue?: (items: MusicQueueItem[], mode: "next" | "last") => void;
}

/** The chip for sounds nothing categorises. Not a category name: no real one
 *  can hold a NUL. "" = every sound. */
const UNCATEGORISED = "\u0000";

// The category each library's page was left on, for the visit back. Not a
// setting: gone with the app, like a scroll position.
const chosenCategory = new Map<string, string>();

/** One sound. Memoized with stable handlers (the Tracks page's recipe): a
 *  selection or play-state change re-renders only the rows it concerns. */
const SoundRow = memo(function SoundRow({
  t,
  index,
  isCurrent,
  isSelected,
  playing,
  numWidthCh,
  onPlayAt,
  onSelect,
  onMenuTarget,
  onPickCategory,
}: {
  t: LibraryTrackRow;
  index: number;
  isCurrent: boolean;
  isSelected: boolean;
  /** Only ever true for the current row. */
  playing: boolean;
  numWidthCh: number;
  onPlayAt: (index: number) => void;
  onSelect: (trackId: number, e: ReactMouseEvent) => void;
  onMenuTarget: (trackId: number) => void;
  onPickCategory: (name: string) => void;
}) {
  return (
    <div
      data-track-row
      data-music-track-id={t.id}
      className={`group/track flex cursor-default items-center gap-3 rounded-md px-2 py-1.5 text-sm ${isSelected ? "bg-accent" : "hover:bg-accent/50"}`}
      // A Shift-click extends a selection — not the browser's text range.
      onMouseDown={(e) => {
        if (e.shiftKey) e.preventDefault();
      }}
      onClick={(e) => onSelect(t.id, e)}
      onDoubleClick={() => onPlayAt(index)}
      onContextMenu={() => onMenuTarget(t.id)}
    >
      <span
        className="relative shrink-0 text-right font-mono text-xs text-muted-foreground"
        style={{ width: `${numWidthCh}ch` }}
      >
        <span className="group-hover/track:invisible">{index + 1}</span>
        <Play
          size={13}
          onClick={(e) => {
            e.stopPropagation();
            onPlayAt(index);
          }}
          className="invisible absolute right-0 top-1/2 -translate-y-1/2 cursor-pointer group-hover/track:visible"
        />
      </span>
      <span className="flex min-w-0 flex-1 items-baseline gap-1.5">
        <span className={`truncate ${isCurrent ? "font-medium text-primary" : ""}`}>
          {trackDisplayTitle(t.title, t.file_path)}
        </span>
        {isCurrent && <PlayingIndicator paused={!playing} className="shrink-0" />}
        <LoveButton
          trackId={t.id}
          loved={t.loved}
          reveal="group-hover/track:opacity-100"
          className="ml-1.5"
        />
      </span>
      {/* Its categories; a click filters the page to that one. A dashed
          chip is where the file sits, not a category of its own. */}
      {t.genres.length > 0 && (
        <span className="hidden min-w-0 max-w-[45%] shrink-0 items-center gap-1 overflow-hidden sm:flex">
          {t.genres.map((g) => (
            <span
              key={g}
              role="button"
              title={t.genres_from_folder ? `In the folder “${g}”` : undefined}
              className={`shrink-0 cursor-pointer rounded-full px-2 py-0.5 text-[11px] text-muted-foreground transition-colors hover:text-foreground ${
                t.genres_from_folder
                  ? "border border-dashed border-border"
                  : "bg-secondary"
              }`}
              onClick={(e) => {
                e.stopPropagation();
                onPickCategory(g);
              }}
              onDoubleClick={(e) => e.stopPropagation()}
            >
              {g}
            </span>
          ))}
        </span>
      )}
      {t.play_count > 0 && (
        <span className="shrink-0 text-[10px] text-muted-foreground" title="Play count">
          {t.play_count}×
        </span>
      )}
      <CodecBadge codec={t.codec} bitrate={t.bitrate_kbps} mode={t.bitrate_mode} />
      <span className="w-12 shrink-0 text-right text-xs tabular-nums text-muted-foreground">
        {fmtTrackTime(t.runtime_secs)}
      </span>
    </div>
  );
});

/** A Sounds library's one page (Library.sounds): every sound in a flat list —
 *  no artists, no albums — told apart by CATEGORY, which is the sound's
 *  genre (several per sound are fine). A sound with no genre is listed under
 *  the folder it sits in. Chips across the top filter to one category. */
export function SoundsLibraryPage({
  libraryId,
  onPlayQueue,
  currentTrackId,
  playing,
  onPlaylistsChanged,
  onEnqueue,
}: SoundsLibraryPageProps) {
  const [allRows, setRows] = useState<LibraryTrackRow[] | null>(null);
  // The library's liked-only filter (its heart in the sidebar) comes first,
  // categories and their counts included.
  const { likedOnly } = useLikedOnly(libraryId);
  const rows = useLikedRows(libraryId, allRows);
  const [filter, setFilter] = useState("");
  const [category, setCategoryState] = useState<string>(() => chosenCategory.get(libraryId) ?? "");
  const setCategory = useCallback(
    (key: string) => {
      chosenCategory.set(libraryId, key);
      setCategoryState(key);
    },
    [libraryId],
  );
  // A server library is browse-and-play: its categories are the server's.
  const server = useServerLibrary();
  const playlistsOffered = usePlaylistsOffered();
  const [playlistFor, setPlaylistFor] = useState<{ ids: number[]; title: string | null } | null>(null);
  // The target outlives the dialog's close so its title doesn't blank on the way out.
  const [editFor, setEditFor] = useState<CategoryEditTarget | null>(null);
  const [editOpen, setEditOpen] = useState(false);
  // Selection — the Tracks page's model: click = one row, Ctrl/Cmd toggles,
  // Shift takes the run from the anchor.
  const [selectedIds, setSelectedIds] = useState<Set<number>>(() => new Set());
  const selectedRef = useRef(selectedIds);
  selectedRef.current = selectedIds;
  const anchorRef = useRef<number | null>(null);
  const orderRef = useRef<number[]>([]);
  const clearSelection = useCallback(() => {
    anchorRef.current = null;
    setSelectedIds((s) => (s.size === 0 ? s : new Set()));
  }, []);
  useDeselectOnBackgroundClick(clearSelection);
  const [reloadKey, setReloadKey] = useState(0);
  // One context menu for the whole list; the row under the pointer records
  // itself here as the contextmenu event bubbles up.
  const menuTrackRef = useRef<number | null>(null);

  useEffect(() => {
    let cancelled = false;
    if (reloadKey === 0) setRows(null); // later keys are silent refetches
    invoke<LibraryTrackRow[]>("get_music_tracks", { libraryId, sounds: true })
      .then((r) => {
        if (!cancelled) setRows(r);
      })
      .catch((e) => console.error("Failed to load sounds:", e));
    return () => {
      cancelled = true;
    };
  }, [libraryId, reloadKey]);

  // The page left for another Sounds library: that one's own category.
  useEffect(() => {
    setCategoryState(chosenCategory.get(libraryId) ?? "");
    setFilter("");
  }, [libraryId]);

  useEffect(() => {
    const reload = () => setReloadKey((k) => k + 1);
    window.addEventListener("waverunner:library-rescanned", reload);
    window.addEventListener("waverunner:track-scrobbled", reload);
    return () => {
      window.removeEventListener("waverunner:library-rescanned", reload);
      window.removeEventListener("waverunner:track-scrobbled", reload);
    };
  }, []);

  // Every category with how many sounds it holds, A–Z. Names that differ
  // only by case are one category (the first spelling met names it).
  const { categories, uncategorised } = useMemo(() => {
    const byKey = new Map<string, { key: string; name: string; count: number }>();
    let none = 0;
    for (const r of rows ?? []) {
      if (r.genres.length === 0) none += 1;
      for (const g of r.genres) {
        const key = g.toLowerCase();
        const hit = byKey.get(key);
        if (hit) hit.count += 1;
        else byKey.set(key, { key, name: g, count: 1 });
      }
    }
    return {
      categories: [...byKey.values()].sort((a, b) =>
        a.name.localeCompare(b.name, undefined, { sensitivity: "base" }),
      ),
      uncategorised: none,
    };
  }, [rows]);

  // A category that went away (its last sound moved out) falls back to all.
  const activeCategory =
    category === UNCATEGORISED
      ? uncategorised > 0 ? category : ""
      : categories.some((c) => c.key === category) ? category : "";

  const filtered = useMemo(() => {
    if (!rows) return [];
    const q = filter.trim().toLowerCase();
    return rows.filter((r) => {
      if (activeCategory === UNCATEGORISED) {
        if (r.genres.length > 0) return false;
      } else if (activeCategory && !r.genres.some((g) => g.toLowerCase() === activeCategory)) {
        return false;
      }
      if (!q) return true;
      return [r.title, r.file_name, ...r.genres].some((s) => s.toLowerCase().includes(q));
    });
  }, [rows, filter, activeCategory]);

  const queue = useMemo<MusicQueueItem[]>(
    () =>
      filtered.map((r) => ({
        trackId: r.id,
        title: trackDisplayTitle(r.title, r.file_path),
        artistName: null,
        artistId: null,
        artists: [],
        albumId: null,
        albumTitle: null,
        cover: r.cover,
        path: r.file_path,
        durationSecs: r.runtime_secs,
      })),
    [filtered],
  );

  const handlePlayAt = useCallback((index: number) => onPlayQueue(queue, index), [onPlayQueue, queue]);
  orderRef.current = useMemo(() => filtered.map((r) => r.id), [filtered]);
  // A new filter or category drops the selection — rows it hid shouldn't
  // stay selected out of sight.
  useEffect(() => clearSelection(), [filter, activeCategory, likedOnly, clearSelection]);
  const handleSelect = useCallback((trackId: number, e: ReactMouseEvent) => {
    const order = orderRef.current;
    const anchor = anchorRef.current;
    if (e.shiftKey && anchor != null && order.includes(anchor)) {
      const a = order.indexOf(anchor);
      const b = order.indexOf(trackId);
      const [lo, hi] = a < b ? [a, b] : [b, a];
      setSelectedIds((s) => {
        const next = e.ctrlKey || e.metaKey ? new Set(s) : new Set<number>();
        for (const id of order.slice(lo, hi + 1)) next.add(id);
        return next;
      });
      return;
    }
    anchorRef.current = trackId;
    if (e.ctrlKey || e.metaKey) {
      setSelectedIds((s) => {
        const next = new Set(s);
        if (next.has(trackId)) next.delete(trackId);
        else next.add(trackId);
        return next;
      });
      return;
    }
    setSelectedIds(new Set([trackId]));
  }, []);
  const handleMenuTarget = useCallback((trackId: number) => {
    menuTrackRef.current = trackId;
    if (!selectedRef.current.has(trackId)) {
      anchorRef.current = trackId;
      setSelectedIds(new Set([trackId]));
    }
  }, []);
  /** The rows a menu action applies to, in listed order. */
  const menuIds = (): number[] => {
    const target = menuTrackRef.current;
    if (target == null) return [];
    const sel = selectedRef.current;
    return sel.size > 1 && sel.has(target) ? orderRef.current.filter((id) => sel.has(id)) : [target];
  };
  const handlePickCategory = useCallback((name: string) => setCategory(name.toLowerCase()), [setCategory]);

  const listRef = useRef<HTMLDivElement | null>(null);
  const listWindow = useListWindow({ listRef, count: filtered.length, estimateRowHeight: 36 });

  if (rows === null) {
    return (
      <div className="absolute inset-0 flex items-center justify-center text-muted-foreground">
        <Spinner className="size-6" />
      </div>
    );
  }

  const chipClass = (active: boolean) =>
    `shrink-0 rounded-full px-3 py-1 text-sm transition-colors ${
      active
        ? "bg-primary font-medium text-primary-foreground"
        : "bg-secondary text-secondary-foreground hover:bg-accent"
    }`;
  const chipCount = (active: boolean) =>
    `ml-1.5 text-xs ${active ? "text-primary-foreground/70" : "text-muted-foreground"}`;

  return (
    <div className="px-6 pb-8">
      <div className="flex items-center justify-between gap-4 py-4">
        <h1 className="flex items-center gap-2 font-heading text-2xl font-bold">
          <Waves size={22} />
          Sounds
          <span className="text-base font-normal text-muted-foreground">({rows.length})</span>
        </h1>
        <div className="w-full max-w-xs">
          <ClearableInput
            value={filter}
            onValueChange={setFilter}
            placeholder="Filter sounds…"
            className="h-8 text-sm"
          />
        </div>
      </div>

      {/* Category chips — only once there is something to tell apart. */}
      {categories.length > 0 && (
        <div className="flex flex-wrap gap-1.5 pb-4">
          <button onClick={() => setCategory("")} className={chipClass(activeCategory === "")}>
            All
            <span className={chipCount(activeCategory === "")}>{rows.length}</span>
          </button>
          {categories.map((c) => (
            <button
              key={c.key}
              onClick={() => setCategory(activeCategory === c.key ? "" : c.key)}
              className={chipClass(activeCategory === c.key)}
            >
              {c.name}
              <span className={chipCount(activeCategory === c.key)}>{c.count}</span>
            </button>
          ))}
          {uncategorised > 0 && (
            <button
              onClick={() => setCategory(activeCategory === UNCATEGORISED ? "" : UNCATEGORISED)}
              className={chipClass(activeCategory === UNCATEGORISED)}
            >
              Uncategorised
              <span className={chipCount(activeCategory === UNCATEGORISED)}>{uncategorised}</span>
            </button>
          )}
        </div>
      )}

      {filtered.length === 0 ? (
        <p className="py-8 text-center text-sm text-muted-foreground">
          {rows.length > 0
            ? "No sounds match the filter."
            : likedOnly
              ? "No liked sounds in this library."
              : "No sounds in this library."}
        </p>
      ) : (
        <ContextMenu>
          <ContextMenuTrigger
            render={
              <div
                ref={listRef}
                // The rows that aren't mounted are this padding.
                style={{ paddingTop: listWindow.padTop, paddingBottom: listWindow.padBottom }}
              />
            }
          >
            {filtered.slice(listWindow.start, listWindow.end).map((t, offset) => {
              const i = listWindow.start + offset;
              const isCurrent = currentTrackId === t.id;
              return (
                <SoundRow
                  key={t.id}
                  t={t}
                  index={i}
                  isCurrent={isCurrent}
                  isSelected={selectedIds.has(t.id)}
                  playing={isCurrent ? (playing ?? false) : false}
                  numWidthCh={Math.max(2, String(filtered.length).length)}
                  onPlayAt={handlePlayAt}
                  onSelect={handleSelect}
                  onMenuTarget={handleMenuTarget}
                  onPickCategory={handlePickCategory}
                />
              );
            })}
          </ContextMenuTrigger>
          <ContextMenuContent>
            {(() => {
              // Rendered as the menu opens, after the right-click settled the
              // selection: more than one row = the multi-row menu.
              const many =
                menuTrackRef.current != null && selectedIds.size > 1 && selectedIds.has(menuTrackRef.current)
                  ? selectedIds.size
                  : 0;
              const enqueue = (mode: "next" | "last") => {
                const ids = new Set(menuIds());
                const items = queue.filter((_, i) => ids.has(filtered[i].id));
                if (items.length > 0) onEnqueue?.(items, mode);
              };
              return (
                <>
                  {onEnqueue && (
                    <>
                      <ContextMenuItem onClick={() => enqueue("next")}>
                        <ListStart size={14} />
                        {many ? `Play ${many} sounds next` : "Play next"}
                      </ContextMenuItem>
                      <ContextMenuItem onClick={() => enqueue("last")}>
                        <ListEnd size={14} />
                        {many ? `Add ${many} sounds to queue` : "Add to queue"}
                      </ContextMenuItem>
                    </>
                  )}
                  {!many && !server && (
                    <ContextMenuItem
                      onClick={() => {
                        const t = rows.find((r) => r.id === menuTrackRef.current);
                        if (!t) return;
                        setEditFor({
                          id: t.id,
                          title: trackDisplayTitle(t.title, t.file_path),
                          genres: t.genres,
                          fromFolder: t.genres_from_folder,
                        });
                        setEditOpen(true);
                      }}
                    >
                      <Tags size={14} />
                      Edit categories…
                    </ContextMenuItem>
                  )}
                  {!many && (
                    <LoveMenuItem
                      resolve={() => {
                        const t = rows.find((r) => r.id === menuTrackRef.current);
                        return t ? { id: t.id, loved: t.loved } : null;
                      }}
                    />
                  )}
                  {playlistsOffered && (
                    <ContextMenuItem
                      onClick={() => {
                        const ids = menuIds();
                        if (ids.length > 1) {
                          setPlaylistFor({ ids, title: null });
                          return;
                        }
                        const t = rows.find((r) => r.id === ids[0]);
                        if (t) setPlaylistFor({ ids: [t.id], title: trackDisplayTitle(t.title, t.file_path) });
                      }}
                    >
                      <ListPlus size={14} />
                      {many ? `Add ${many} sounds to playlist` : "Add to playlist"}
                    </ContextMenuItem>
                  )}
                  {!many && <RevealMenuItem resolve={() => menuTrackRef.current} />}
                </>
              );
            })()}
          </ContextMenuContent>
        </ContextMenu>
      )}
      <AddToPlaylistDialog
        open={playlistFor != null}
        onOpenChange={(o) => {
          if (!o) setPlaylistFor(null);
        }}
        libraryId={libraryId}
        entryId={playlistFor?.ids[0] ?? null}
        entryIds={playlistFor?.ids}
        entryTitle={playlistFor?.title ?? null}
        onAdded={() => onPlaylistsChanged?.()}
      />
      <EditCategoriesDialog
        libraryId={libraryId}
        track={editFor}
        known={categories.map((c) => c.name)}
        open={editOpen}
        onOpenChange={setEditOpen}
        onSaved={() => setReloadKey((k) => k + 1)}
      />
    </div>
  );
}
