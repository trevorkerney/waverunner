import { memo, useCallback, useMemo, useRef, useState } from "react";
import { useDndContext } from "@dnd-kit/core";
import { Play, Film, Tv, Pencil, ListPlus, ListX, ImageIcon, FolderPlus } from "lucide-react";
import {
  ContextMenu,
  ContextMenuTrigger,
  ContextMenuContent,
  ContextMenuItem,
} from "./ui/context-menu";
import { useFlipList } from "../hooks/useFlipList";
import { useListWindow } from "../hooks/useListWindow";
import { CollectionRow, Row, displayCover, sortableIdFor } from "./music/PlaylistTrackList";
import { useDeselectOnBackgroundClick } from "./music/useTrackSelection";
import type { MediaEntry, PlaylistPlayItem, PlaylistTarget } from "../types";

interface PlaylistVideoListProps {
  /** The playlist level on show, in its current order: movies, episodes
   *  and (in a local playlist) collections. */
  entries: MediaEntry[];
  getCoverUrl: (filePath: string) => string;
  /** Play the movies and episodes on show through, from one of them. */
  onPlayFrom: (items: PlaylistPlayItem[], startIndex: number) => void;
  /** Collection rows drill in; a movie opens its page, an episode its show's. */
  onNavigate: (entry: MediaEntry) => void;
  onRemoveLink: (linkId: number) => void;
  onAddToPlaylist?: (item: { id: number; title: string; targets: PlaylistTarget[] }) => void;
  onRenameCollection?: (entry: MediaEntry) => void;
  onCollectionCover?: (entry: MediaEntry) => void;
  onDeleteCollection?: (entry: MediaEntry) => void;
  /** Right-click between rows: a new collection at this level. Absent
   *  where a playlist has no collections (a server's). */
  onCreateCollection?: () => void;
}

const isPlayable = (e: MediaEntry) => e.entry_type === "movie" || e.entry_type === "episode";

/** What the player shows for a row: a movie's title, or
 *  "Show — S2E5: Episode title" (the show page's own form). */
function playTitle(e: MediaEntry): string {
  if (e.entry_type !== "episode") return e.title;
  const show = e.collection_display ?? "";
  const number = (e.season_display ?? "").replace(/\s+/g, "");
  const tail = [number, e.title].filter(Boolean).join(": ");
  return [show, tail].filter(Boolean).join(" — ");
}

/** An episode row's show, as an entry the show page opens from. */
function showOf(e: MediaEntry): MediaEntry | null {
  if (e.entry_type !== "episode" || e.parent_id == null) return null;
  return {
    ...e,
    id: e.parent_id,
    title: e.collection_display ?? "",
    entry_type: "show",
    parent_id: null,
    link_id: null,
    // The row's year is the episode's, not the show's run.
    year: null,
    end_year: null,
    season_display: null,
    collection_display: null,
  };
}

/** A movie or an episode. Memoized (as every row here): a window slice move
 *  re-renders only the rows entering the list. */
const VideoRow = memo(function VideoRow({
  entry,
  selected,
  getCoverUrl,
  onSelectRow,
  onPlayFrom,
  onOpen,
  onMenu,
}: {
  entry: MediaEntry;
  selected: boolean;
  getCoverUrl: (filePath: string) => string;
  onSelectRow: (entry: MediaEntry) => void;
  onPlayFrom: (entry: MediaEntry) => void;
  onOpen: (entry: MediaEntry) => void;
  onMenu: (entry: MediaEntry) => void;
}) {
  const cover = displayCover(entry.covers, entry.selected_cover);
  const episode = entry.entry_type === "episode";
  const Icon = episode ? Tv : Film;
  const subtitle = episode
    ? [entry.collection_display, entry.season_display].filter(Boolean).join(" · ")
    : "Movie";
  return (
    <Row
      entry={entry}
      selected={selected}
      onClick={() => onSelectRow(entry)}
      onDoubleClick={() => onPlayFrom(entry)}
      onContextMenu={() => onMenu(entry)}
    >
      <button
        onClick={(ev) => {
          ev.stopPropagation();
          onPlayFrom(entry);
        }}
        className="flex w-5 shrink-0 items-center justify-center text-muted-foreground opacity-0 transition-opacity group-hover/track:opacity-100"
        title="Play from here"
      >
        <Play size={13} className="translate-x-px" />
      </button>
      {/* Poster-shaped: these are a movie's or a show's cover. */}
      <span className="flex h-10 w-7 shrink-0 items-center justify-center overflow-hidden rounded-[2px] bg-muted">
        {cover ? (
          <img src={getCoverUrl(cover)} alt="" loading="eager" decoding="async" className="size-full object-cover" draggable={false} />
        ) : (
          <Icon size={15} className="text-muted-foreground" />
        )}
      </span>
      <span className="min-w-0 flex-1">
        <span className="flex min-w-0">
          <button
            onClick={(ev) => {
              ev.stopPropagation();
              onOpen(entry);
            }}
            className={`truncate text-left hover:underline ${entry.title.trim() === "" ? "text-muted-foreground" : ""}`}
          >
            {entry.title.trim() === "" ? "Untitled" : entry.title}
          </button>
        </span>
        <span className="block truncate text-xs text-muted-foreground">{subtitle}</span>
      </span>
      <span className="w-12 shrink-0 text-right text-xs tabular-nums text-muted-foreground">
        {entry.year ?? ""}
      </span>
    </Row>
  );
});

/** A video playlist's contents as a plain ordered list: one row per movie
 *  and per episode, in the playlist's order — the order they play in.
 *  Rows drag to reorder under Custom sort (and into collections) through
 *  the page's shared drag context, like the music list's.
 *
 *  Windowed like the track list: only rows near the viewport mount. */
export function PlaylistVideoList({
  entries,
  getCoverUrl,
  onPlayFrom,
  onNavigate,
  onRemoveLink,
  onAddToPlaylist,
  onRenameCollection,
  onCollectionCover,
  onDeleteCollection,
  onCreateCollection,
}: PlaylistVideoListProps) {
  // State (not a ref): the menu's items branch on the row's entry type.
  const [menuEntry, setMenuEntry] = useState<MediaEntry | null>(null);
  // Selection keyed by sortable id (an item linked twice = two rows).
  const [selectedRowId, setSelectedRowId] = useState<string | number | null>(null);
  useDeselectOnBackgroundClick(useCallback(() => setSelectedRowId(null), []));

  const playable = useMemo(() => entries.filter(isPlayable), [entries]);

  const listRef = useRef<HTMLDivElement | null>(null);
  useFlipList(listRef, {
    skip: () => !!listRef.current?.querySelector('[data-track-row][style*="transform"]'),
  });
  const { active } = useDndContext();
  const listWindow = useListWindow({
    listRef,
    count: entries.length,
    estimateRowHeight: 52,
    frozen: active != null,
  });

  // Everything playable on show, in view order, starting from the row.
  const playFrom = useCallback(
    (clicked: MediaEntry) => {
      const startIndex = playable.indexOf(clicked);
      if (startIndex < 0) return;
      onPlayFrom(
        playable.map((e) => ({
          kind: e.entry_type === "episode" ? ("episode" as const) : ("movie" as const),
          id: e.id,
          title: playTitle(e),
        })),
        startIndex,
      );
    },
    [playable, onPlayFrom],
  );

  const open = useCallback(
    (e: MediaEntry) => {
      const target = e.entry_type === "episode" ? showOf(e) : e;
      if (target) onNavigate(target);
    },
    [onNavigate],
  );
  const selectRow = useCallback((e: MediaEntry) => setSelectedRowId(sortableIdFor(e)), []);
  const menuRow = useCallback((e: MediaEntry) => {
    setSelectedRowId(sortableIdFor(e));
    setMenuEntry(e);
  }, []);
  const menuCollection = useCallback((e: MediaEntry) => setMenuEntry(e), []);

  const menuIsItem = menuEntry != null && isPlayable(menuEntry);

  return (
    <ContextMenu>
      <ContextMenuTrigger
        render={
          <div
            ref={listRef}
            // The rows that aren't mounted are this padding.
            style={{ paddingTop: listWindow.padTop, paddingBottom: listWindow.padBottom }}
            // A right-click that isn't on a row is about the playlist, not
            // about the row the menu was last opened on.
            onContextMenu={(ev) => {
              if (!(ev.target as Element).closest?.("[data-track-row]")) setMenuEntry(null);
            }}
          />
        }
      >
        {entries.slice(listWindow.start, listWindow.end).map((e) =>
          e.entry_type === "playlist_collection" ? (
            <CollectionRow
              key={sortableIdFor(e)}
              entry={e}
              getCoverUrl={getCoverUrl}
              onNavigate={onNavigate}
              onMenu={menuCollection}
            />
          ) : (
            <VideoRow
              key={sortableIdFor(e)}
              entry={e}
              selected={selectedRowId === sortableIdFor(e)}
              getCoverUrl={getCoverUrl}
              onSelectRow={selectRow}
              onPlayFrom={playFrom}
              onOpen={open}
              onMenu={menuRow}
            />
          ),
        )}
      </ContextMenuTrigger>
      <ContextMenuContent>
        {menuEntry == null && onCreateCollection && (
          <ContextMenuItem onClick={onCreateCollection}>
            <FolderPlus size={14} />
            Create collection here
          </ContextMenuItem>
        )}
        {menuIsItem && menuEntry && (
          <>
            <ContextMenuItem onClick={() => playFrom(menuEntry)}>
              <Play size={14} />
              Play from here
            </ContextMenuItem>
            <ContextMenuItem onClick={() => open(menuEntry)}>
              {menuEntry.entry_type === "episode" ? <Tv size={14} /> : <Film size={14} />}
              {menuEntry.entry_type === "episode" ? "Go to show" : "Go to movie"}
            </ContextMenuItem>
            {onAddToPlaylist && (
              <ContextMenuItem
                onClick={() =>
                  onAddToPlaylist({
                    id: menuEntry.id,
                    title: menuEntry.title,
                    targets: [{ kind: menuEntry.entry_type === "episode" ? "episode" : "entry", id: menuEntry.id }],
                  })
                }
              >
                <ListPlus size={14} />
                Add to playlist
              </ContextMenuItem>
            )}
            {menuEntry.link_id != null && (
              <ContextMenuItem
                variant="destructive"
                onClick={() => menuEntry.link_id != null && onRemoveLink(menuEntry.link_id)}
              >
                <ListX size={14} />
                Remove from playlist
              </ContextMenuItem>
            )}
          </>
        )}
        {menuEntry?.entry_type === "playlist_collection" && (
          <>
            {onRenameCollection && (
              <ContextMenuItem onClick={() => onRenameCollection(menuEntry)}>
                <Pencil size={14} />
                Rename
              </ContextMenuItem>
            )}
            {onCollectionCover && (
              <ContextMenuItem onClick={() => onCollectionCover(menuEntry)}>
                <ImageIcon size={14} />
                {menuEntry.covers.length > 0 ? "Change cover" : "Add cover"}
              </ContextMenuItem>
            )}
            {onDeleteCollection && (
              <ContextMenuItem variant="destructive" onClick={() => onDeleteCollection(menuEntry)}>
                <ListX size={14} />
                Delete collection
              </ContextMenuItem>
            )}
          </>
        )}
      </ContextMenuContent>
    </ContextMenu>
  );
}
