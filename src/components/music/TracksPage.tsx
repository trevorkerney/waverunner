import { memo, useCallback, useEffect, useMemo, useRef, useState, type MouseEvent as ReactMouseEvent, type ReactNode } from "react";
import { invoke } from "@tauri-apps/api/core";
import { useListWindow } from "@/hooks/useListWindow";
import { Play, Music, Music2, Pencil, ListPlus, ListStart, ListEnd, Disc3 } from "lucide-react";
import { Spinner } from "../ui/spinner";
import { ClearableInput } from "../ui/clearable-input";
import {
  ContextMenu,
  ContextMenuTrigger,
  ContextMenuContent,
  ContextMenuItem,
} from "../ui/context-menu";
import { TrackEditDialog } from "./EditDialogs";
import { MatchDialog } from "./MatchDialog";
import { AddToPlaylistDialog } from "../AddToPlaylistDialog";
import { useDeselectOnBackgroundClick } from "./useTrackSelection";
import { PlayingIndicator } from "./PlayingIndicator";
import { LoveButton, LoveMenuItem } from "./LoveButton";
import { RevealMenuItem } from "./RevealMenuItem";
import { CodecBadge } from "./CodecBadge";
import { MbDot } from "./MbDot";
import { LibraryTrackRow, MusicQueueItem } from "../../types";
import { fmtTrackTime, trackDisplayTitle } from "./musicQueue";
import { useMbHidden } from "@/lib/mbVisibility";
import { useLikedOnly, useLikedRows } from "@/lib/likedFilter";
import { usePlaylistsOffered, useServerLibrary } from "@/lib/serverLibrary";

interface TracksPageProps {
  libraryId: string;
  onPlayQueue: (items: MusicQueueItem[], startIndex: number) => void;
  /** Track currently loaded in the music player, for row highlighting. */
  currentTrackId: number | null;
  /** Whether that track is actively playing — freezes the equalizer when false. */
  playing?: boolean;
  /** A track was added to a playlist — the host refreshes playlist counts. */
  onPlaylistsChanged?: () => void;
  /** "Play next" / "Add to queue" context items. */
  onEnqueue?: (items: MusicQueueItem[], mode: "next" | "last") => void;
  /** Grid thumbnail resolver (covers → covers_thumb), for the row art. */
  getCoverUrl: (filePath: string) => string;
  /** Credit-name links → artist pages. */
  onNavigateToArtist?: (artistId: number, artistTitle: string) => void;
  /** Album-name links → album pages. */
  onNavigateToAlbum?: (albumId: number, albumTitle: string) => void;
  /** One-shot request to scroll a track's row into view and select it (Home's
   *  album-less tiles). A fresh nonce re-fires on repeat clicks. */
  focusRequest?: { trackId: number; nonce: number } | null;
}

/** Memoized row: with thousands of tracks, a selection/current-track change
 *  must re-render only the two affected rows — re-rendering the whole list
 *  visibly delays the context menu (it waits on the commit that the
 *  right-click's select triggered). Handlers take the index so they stay
 *  referentially stable. */
export const TrackRow = memo(function TrackRow({
  t,
  index,
  isCurrent,
  isSelected,
  playing,
  onPlayAt,
  onSelect,
  onMenuTarget,
  getCoverUrl,
  onOpenArtist,
  onOpenAlbum,
  numWidthCh,
  mbState,
}: {
  t: LibraryTrackRow;
  index: number;
  isCurrent: boolean;
  isSelected: boolean;
  /** Only ever true for the current row — stable false elsewhere keeps memo hits. */
  playing: boolean;
  onPlayAt: (index: number) => void;
  /** The click's event rides along for lists that multi-select (Ctrl /
   *  Shift); single-select lists ignore it. */
  onSelect: (trackId: number, e: ReactMouseEvent) => void;
  onMenuTarget: (trackId: number) => void;
  getCoverUrl: (filePath: string) => string;
  onOpenArtist: (artistId: number, artistTitle: string) => void;
  onOpenAlbum: (albumId: number, albumTitle: string) => void;
  /** Digit count of the largest list position — sizes the number column. */
  numWidthCh: number;
  /** MusicBrainz match-state dot between the album and the codec; null =
   *  none ("Show MusicBrainz outside this page" off). */
  mbState: string | null;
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
      {/* Album-page pattern: the list position, swapping to a play button on
          hover. Width tracks the largest number (ch = digit width in mono). */}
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
      <span className="flex size-8 shrink-0 items-center justify-center overflow-hidden rounded-[2px] bg-muted">
        {t.cover ? (
          <img
            src={getCoverUrl(t.cover)}
            alt=""
            // Eager: the list windows itself, and an explicit policy opts
            // out of the webview's lazy-loading intervention.
            loading="eager"
            decoding="async"
            className="size-full object-cover"
            draggable={false}
          />
        ) : (
          <Music2 size={15} className="text-muted-foreground" />
        )}
      </span>
      <span className="min-w-0 flex-1">
        <span className="flex min-w-0 items-baseline gap-1.5">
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
        {(t.credits.length > 0 || t.artist_name) && (
          <span className="block truncate text-xs text-muted-foreground">
            {/* Names the library knows as artists link to their pages. */}
            {t.credits.length > 0 ? (
              t.credits.map((c, ci) => (
                <span key={`${c.name}-${ci}`}>
                  {ci > 0 && ", "}
                  {c.artist_id != null ? (
                    <span
                      role="link"
                      className="cursor-pointer hover:underline"
                      onClick={(e) => {
                        e.stopPropagation();
                        onOpenArtist(c.artist_id!, c.name);
                      }}
                      onDoubleClick={(e) => e.stopPropagation()}
                    >
                      {c.name}
                    </span>
                  ) : (
                    c.name
                  )}
                </span>
              ))
            ) : t.artist_id != null && t.artist_name ? (
              <span
                role="link"
                className="cursor-pointer hover:underline"
                onClick={(e) => {
                  e.stopPropagation();
                  onOpenArtist(t.artist_id!, t.artist_name!);
                }}
                onDoubleClick={(e) => e.stopPropagation()}
              >
                {t.artist_name}
              </span>
            ) : (
              t.artist_name
            )}
          </span>
        )}
      </span>
      <span className="hidden min-w-0 max-w-[35%] shrink-0 truncate text-xs text-muted-foreground sm:block">
        {t.album_id != null && t.album_title ? (
          <span
            role="link"
            className="cursor-pointer hover:underline"
            onClick={(e) => {
              e.stopPropagation();
              onOpenAlbum(t.album_id!, t.album_title!);
            }}
            onDoubleClick={(e) => e.stopPropagation()}
          >
            {t.album_title}
          </span>
        ) : (
          t.album_title ?? ""
        )}
      </span>
      {/* Match dot: the left edge of the gap between album and codec. */}
      {mbState && <MbDot state={mbState} />}
      <CodecBadge codec={t.codec} bitrate={t.bitrate_kbps} mode={t.bitrate_mode} />
      <span className="w-12 shrink-0 text-right text-xs tabular-nums text-muted-foreground">
        {fmtTrackTime(t.runtime_secs)}
      </span>
    </div>
  );
});

// Rows outlive the page: a 10K-track library's fetch is the whole arrival
// wait, and the Albums page (cached by App's view loader) has taught the
// user that coming back is instant. Keyed by library; dropped whenever
// anything that changes a row could have happened while the page was away
// (the same events the mounted page refetches on, plus hearts, which any
// page can toggle). A mounted page keeps refetching silently on those
// events and rewrites its entry.
const tracksCache = new Map<string, LibraryTrackRow[]>();
for (const ev of ["waverunner:library-rescanned", "waverunner:track-scrobbled", "waverunner:loved-changed"]) {
  window.addEventListener(ev, () => tracksCache.clear());
}

/** Every track of a library, for the Tracks and Search pages: null while the
 *  first fetch runs, refetched silently after that. */
export function useLibraryTracks(libraryId: string): { rows: LibraryTrackRow[] | null; reload: () => void } {
  const [rows, setRows] = useState<LibraryTrackRow[] | null>(() => tracksCache.get(libraryId) ?? null);
  const [reloadKey, setReloadKey] = useState(0);
  const reload = useCallback(() => setReloadKey((k) => k + 1), []);

  useEffect(() => {
    let cancelled = false;
    if (reloadKey === 0) {
      // Fresh arrival: cached rows are current (see tracksCache) — no fetch.
      const cached = tracksCache.get(libraryId);
      if (cached) {
        setRows(cached);
        return;
      }
      setRows(null); // later keys are silent refetches — rows stay visible
    }
    invoke<LibraryTrackRow[]>("get_music_tracks", { libraryId })
      .then((r) => {
        tracksCache.set(libraryId, r);
        if (!cancelled) setRows(r);
      })
      .catch((e) => console.error("Failed to load tracks:", e));
    return () => {
      cancelled = true;
    };
  }, [libraryId, reloadKey]);

  // Rescans change the track list out from under this page — refetch silently
  // (rows stay visible; only reloadKey 0 shows the loading state). Scrobbles
  // tick the play-count column, same silent treatment.
  useEffect(() => {
    window.addEventListener("waverunner:library-rescanned", reload);
    window.addEventListener("waverunner:track-scrobbled", reload);
    return () => {
      window.removeEventListener("waverunner:library-rescanned", reload);
      window.removeEventListener("waverunner:track-scrobbled", reload);
    };
  }, [reload]);

  return { rows, reload };
}

/** Library-wide flat track list. Loose tracks (no album, possibly no artist)
 *  appear like any other row with those columns simply empty — the home for
 *  files that would previously have been excluded. Double-click plays from
 *  that row through the (filtered) list. */
export function TracksPage({ libraryId, ...list }: TracksPageProps) {
  const { rows: allRows, reload } = useLibraryTracks(libraryId);
  // The library's liked-only filter (the bar's button) comes first: the page
  // counts, filters and plays what it leaves.
  const { likedOnly } = useLikedOnly(libraryId);
  const rows = useLikedRows(libraryId, allRows);
  const [filter, setFilter] = useState("");

  const filtered = useMemo(() => {
    if (!rows) return [];
    const q = filter.trim().toLowerCase();
    if (!q) return rows;
    return rows.filter((r) =>
      [r.title, r.file_name, r.artist_name, r.album_title, ...r.credits.map((c) => c.name)]
        .filter(Boolean)
        .some((s) => s!.toLowerCase().includes(q)),
    );
  }, [rows, filter]);

  if (rows === null) {
    return (
      <div className="absolute inset-0 flex items-center justify-center text-muted-foreground">
        <Spinner className="size-6" />
      </div>
    );
  }

  return (
    <div className="px-6 pb-8">
      <div className="flex items-center justify-between gap-4 py-4">
        <h1 className="flex items-center gap-2 font-heading text-2xl font-bold">
          <Music size={22} />
          Tracks
          <span className="text-base font-normal text-muted-foreground">({rows.length})</span>
        </h1>
        <div className="w-full max-w-xs">
          <ClearableInput
            value={filter}
            onValueChange={setFilter}
            placeholder="Filter tracks…"
            className="h-8 text-sm"
          />
        </div>
      </div>
      <TrackList
        {...list}
        libraryId={libraryId}
        rows={filtered}
        resetKey={`${filter}|${likedOnly}`}
        onChanged={reload}
        empty={
          <p className="py-8 text-center text-sm text-muted-foreground">
            {rows.length > 0
              ? "No tracks match the filter."
              : likedOnly
                ? "No liked tracks in this library."
                : "No tracks in this library."}
          </p>
        }
      />
    </div>
  );
}

/** The track rows with their selection, menu and playback (a double-click
 *  plays from that row through `rows`): the Tracks page's list, and the
 *  Search page's. */
export function TrackList({ libraryId, rows: filtered, limit, resetKey, onChanged, empty, onPlayQueue, currentTrackId, playing, onPlaylistsChanged, onEnqueue, getCoverUrl, onNavigateToArtist, onNavigateToAlbum, focusRequest }: TracksPageProps & {
  rows: LibraryTrackRow[];
  /** Show only the first few; playing one still queues all of `rows`. */
  limit?: number;
  /** A change drops the selection: rows it hid shouldn't stay selected. */
  resetKey: string;
  /** A row's track was edited or matched. */
  onChanged: () => void;
  /** Shown instead of the list when there are no rows. */
  empty?: ReactNode;
}) {
  const shown = useMemo(() => (limit != null ? filtered.slice(0, limit) : filtered), [filtered, limit]);
  // Per-library "hide MusicBrainz outside the center" (center map toggle).
  const mbHidden = useMbHidden(libraryId);
  // A server library is browse-and-play: no edit items; playlists where
  // the library has them (the server's own).
  const server = useServerLibrary();
  const playlistsOffered = usePlaylistsOffered();
  const [editTrackId, setEditTrackId] = useState<number | null>(null);
  // Track being matched to MusicBrainz (its own dialog).
  const [matchTrack, setMatchTrack] = useState<number | null>(null);
  const [playlistFor, setPlaylistFor] = useState<{ ids: number[]; title: string | null } | null>(null);
  // Album-page selection: a plain click selects one row, Ctrl/Cmd toggles
  // rows in and out, Shift takes the run from the anchor (the last row
  // clicked without Shift). Refs mirror what the row handlers read, so the
  // handlers stay stable and the memoized rows don't re-render on a click.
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
  // One context menu serves the whole list (a per-row ContextMenu means
  // thousands of mounted menu components — the enter/leave freeze). The row
  // under the pointer records itself here as the native contextmenu event
  // bubbles up to the shared trigger; a ref so no row re-renders.
  const menuTrackRef = useRef<number | null>(null);

  const queue = useMemo<MusicQueueItem[]>(
    () =>
      filtered.map((r) => ({
        trackId: r.id,
        title: trackDisplayTitle(r.title, r.file_path),
        artistName:
          r.credits.length > 0 ? r.credits.map((c) => c.name).join(", ") : r.artist_name,
        artistId: r.credits.find((c) => c.artist_id != null)?.artist_id ?? r.artist_id,
        artists:
          r.credits.length > 0
            ? r.credits.map((c) => ({ name: c.name, artistId: c.artist_id }))
            : r.artist_name
              ? [{ name: r.artist_name, artistId: r.artist_id }]
              : [],
        albumId: r.album_id,
        albumTitle: r.album_title,
        cover: r.cover,
        path: r.file_path,
        durationSecs: r.runtime_secs,
      })),
    [filtered],
  );

  const handlePlayAt = useCallback((index: number) => onPlayQueue(queue, index), [onPlayQueue, queue]);
  // The listed order (after the filter): Shift ranges and multi-row menu
  // actions follow it.
  orderRef.current = useMemo(() => shown.map((r) => r.id), [shown]);
  useEffect(() => clearSelection(), [resetKey, clearSelection]);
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
      return; // the anchor stays where the range started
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
  // Right-click inside a multi-selection keeps it (the menu acts on all of
  // it); anywhere else the row becomes the selection.
  const handleMenuTarget = useCallback((trackId: number) => {
    menuTrackRef.current = trackId;
    if (!selectedRef.current.has(trackId)) {
      anchorRef.current = trackId;
      setSelectedIds(new Set([trackId]));
    }
  }, []);
  /** The rows a menu action applies to, in listed order: the whole
   *  selection when the right-clicked row is part of one, else that row. */
  const menuIds = (): number[] => {
    const target = menuTrackRef.current;
    if (target == null) return [];
    const sel = selectedRef.current;
    return sel.size > 1 && sel.has(target) ? orderRef.current.filter((id) => sel.has(id)) : [target];
  };
  const handleOpenArtist = useCallback(
    (artistId: number, artistTitle: string) => onNavigateToArtist?.(artistId, artistTitle),
    [onNavigateToArtist]
  );
  const handleOpenAlbum = useCallback(
    (albumId: number, albumTitle: string) => onNavigateToAlbum?.(albumId, albumTitle),
    [onNavigateToAlbum]
  );

  // Windowing: a 10K-row library mounts ~50 rows instead of all of them
  // (mounting every row froze the app for seconds on arrival, and kept
  // scrolling and filtering heavy after). Rows are uniform height, so the
  // slice is plain arithmetic on the scroll offset.
  const listRef = useRef<HTMLDivElement | null>(null);
  const listWindow = useListWindow({ listRef, count: shown.length, estimateRowHeight: 44 });
  const { scrollToIndex } = listWindow;

  // Scroll-to-track request (album-page pattern): consumed once per nonce.
  // The row may not be mounted (windowing) — scroll its slot into the
  // middle first, then select it once the rows have caught up.
  const focusConsumedRef = useRef(0);
  useEffect(() => {
    if (!focusRequest) return;
    if (focusConsumedRef.current === focusRequest.nonce) return;
    const idx = shown.findIndex((r) => r.id === focusRequest.trackId);
    if (idx < 0) return;
    focusConsumedRef.current = focusRequest.nonce;
    scrollToIndex(idx, "center");
    anchorRef.current = focusRequest.trackId;
    setSelectedIds(new Set([focusRequest.trackId]));
  }, [focusRequest, shown, scrollToIndex]);

  return (
    <>
      {shown.length === 0 ? (
        empty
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
            {shown.slice(listWindow.start, listWindow.end).map((t, offset) => {
              const i = listWindow.start + offset;
              const isCurrent = currentTrackId === t.id;
              return (
                <TrackRow
                  key={t.id}
                  t={t}
                  index={i}
                  isCurrent={isCurrent}
                  isSelected={selectedIds.has(t.id)}
                  playing={isCurrent ? (playing ?? false) : false}
                  onPlayAt={handlePlayAt}
                  onSelect={handleSelect}
                  onMenuTarget={handleMenuTarget}
                  getCoverUrl={getCoverUrl}
                  onOpenArtist={handleOpenArtist}
                  onOpenAlbum={handleOpenAlbum}
                  numWidthCh={Math.max(2, String(shown.length).length)}
                  mbState={mbHidden ? null : t.mb_state}
                />
              );
            })}
          </ContextMenuTrigger>
          <ContextMenuContent>
            {(() => {
              // Rendered as the menu opens, after the right-click settled the
              // selection: more than one row = the multi-row menu (queue and
              // playlist for all of them; the one-track actions step aside).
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
                        {many ? `Play ${many} tracks next` : "Play next"}
                      </ContextMenuItem>
                      <ContextMenuItem onClick={() => enqueue("last")}>
                        <ListEnd size={14} />
                        {many ? `Add ${many} tracks to queue` : "Add to queue"}
                      </ContextMenuItem>
                    </>
                  )}
                  {!many && !server && (
                    <ContextMenuItem onClick={() => setEditTrackId(menuTrackRef.current)}>
                      <Pencil size={14} />
                      Edit metadata
                    </ContextMenuItem>
                  )}
                  {/* Loose tracks only — album tracks match through their release pin. */}
                  {!many &&
                    !mbHidden &&
                    menuTrackRef.current != null &&
                    filtered.find((r) => r.id === menuTrackRef.current)?.album_id == null && (
                      <ContextMenuItem onClick={() => setMatchTrack(menuTrackRef.current)}>
                        <Disc3 size={14} />
                        Match to MusicBrainz…
                      </ContextMenuItem>
                    )}
                  {!many && (
                    <LoveMenuItem
                      resolve={() => {
                        const t = filtered.find((r) => r.id === menuTrackRef.current);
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
                        const t = filtered.find((r) => r.id === ids[0]);
                        if (t) setPlaylistFor({ ids: [t.id], title: trackDisplayTitle(t.title, t.file_path) });
                      }}
                    >
                      <ListPlus size={14} />
                      {many ? `Add ${many} tracks to playlist` : "Add to playlist"}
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
      <TrackEditDialog
        trackId={editTrackId}
        libraryId={libraryId}
        open={editTrackId !== null}
        onOpenChange={(o) => {
          if (!o) setEditTrackId(null);
        }}
        onSaved={onChanged}
      />
      {matchTrack != null && (
        <MatchDialog
          kind="track"
          entityId={matchTrack}
          open={matchTrack != null}
          onOpenChange={(o) => !o && setMatchTrack(null)}
          onChanged={onChanged}
        />
      )}
    </>
  );
}
