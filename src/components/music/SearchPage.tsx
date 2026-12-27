import { memo, useCallback, useEffect, useMemo, useState, type ReactNode, type RefObject } from "react";
import { invoke } from "@tauri-apps/api/core";
import { Disc3 } from "lucide-react";
import {
  FEW_CHIPS,
  GenreChips,
  PlaylistChips,
  ResultCards,
  SearchShell,
  docsFor,
  genreDoc,
  playlistDoc,
  useSearchQuery,
  type ResultSection,
} from "../SearchShell";
import { ArtistCard, displayCover } from "./ArtistsGrid";
import { MbDot } from "./MbDot";
import { TrackList, useLibraryTracks } from "./TracksPage";
import { trackDisplayTitle } from "./musicQueue";
import { isLiked, likedSidebar, useLikedOnly, useLovedVersion } from "@/lib/likedFilter";
import { useMbHidden } from "@/lib/mbVisibility";
import { makeDoc, searchDocs } from "@/lib/searchMatch";
import type {
  GenreSummary,
  LibraryTrackRow,
  MediaEntry,
  MusicQueueItem,
  PlaylistSummary,
  SearchSection,
} from "../../types";

const CARD_ESTIMATE = 215;
/** Tracks shown while every section is; the cards show one row. */
const FEW_TRACKS = 6;

const albumDoc = (a: MediaEntry) => makeDoc(a, a.title, { rest: [a.collection_display, a.year] });
const trackDoc = (t: LibraryTrackRow) =>
  makeDoc(t, trackDisplayTitle(t.title, t.file_path), {
    rest: [t.artist_name, t.album_title, ...t.credits.map((c) => c.name)],
    weight: t.play_count,
  });

/** One album, sized like the artist cards beside it. */
const AlbumCard = memo(function AlbumCard({
  album,
  showMbDots,
  getCoverUrl,
  onOpen,
}: {
  album: MediaEntry;
  showMbDots: boolean;
  getCoverUrl: (filePath: string) => string;
  onOpen: (entry: MediaEntry) => void;
}) {
  const cover = displayCover(album);
  const subtitle = [album.collection_display, album.year].filter(Boolean).join(" · ");
  return (
    <button
      data-flip-id={String(album.id)}
      onClick={() => onOpen(album)}
      className="group flex w-full max-w-[184px] flex-col gap-2 rounded-md p-2 text-left transition-colors hover:bg-accent/40 focus:bg-accent/60 focus:outline-none"
    >
      <div className="flex aspect-square w-full items-center justify-center overflow-hidden rounded-[3px] bg-muted shadow-md ring-1 ring-foreground/10 transition-all duration-200 group-hover:ring-primary/50">
        {cover ? (
          <img
            src={getCoverUrl(cover)}
            alt=""
            loading="eager"
            decoding="async"
            className="size-full object-cover"
            draggable={false}
          />
        ) : (
          <Disc3 className="size-10 text-muted-foreground" />
        )}
      </div>
      <div className="min-w-0">
        <span className="line-clamp-2 text-sm font-medium leading-tight">
          {album.title}
          {showMbDots && <MbDot state={album.mb_state} className="ml-1.5 -translate-y-px" />}
        </span>
        {subtitle && <span className="mt-0.5 line-clamp-2 text-xs leading-tight text-muted-foreground">{subtitle}</span>}
      </div>
    </button>
  );
});

/** A music library's Search page: one box over its artists, albums, tracks,
 *  genres and playlists, all at once. The query and the section open belong
 *  to the visit (App keeps them), so Back returns to the same results. */
export function SearchPage({
  libraryId,
  query,
  onQueryChange,
  section,
  onSectionChange,
  loadEntries,
  genres: allGenres,
  playlists: allPlaylists,
  scrollRef,
  getCoverUrl,
  onOpenEntry,
  onOpenGenre,
  onOpenPlaylist,
  onPlayQueue,
  currentTrackId,
  playing,
  onEnqueue,
  onPlaylistsChanged,
}: {
  libraryId: string;
  query: string;
  onQueryChange: (q: string) => void;
  /** One kind of result on its own, all of it; null = every kind, a few each. */
  section: SearchSection | null;
  onSectionChange: (s: SearchSection | null) => void;
  /** The library's artists or albums, from the grids' cache when it's there. */
  loadEntries: (libraryId: string, what: "artists" | "albums") => Promise<MediaEntry[]>;
  genres: GenreSummary[] | undefined;
  playlists: PlaylistSummary[] | undefined;
  scrollRef: RefObject<HTMLDivElement | null>;
  getCoverUrl: (filePath: string) => string;
  onOpenEntry: (kind: "artist" | "album", id: number, title: string, entry?: MediaEntry) => void;
  onOpenGenre: (genre: string) => void;
  onOpenPlaylist: (playlist: PlaylistSummary) => void;
  onPlayQueue: (items: MusicQueueItem[], startIndex: number) => void;
  currentTrackId: number | null;
  playing: boolean;
  onEnqueue?: (items: MusicQueueItem[], mode: "next" | "last") => void;
  onPlaylistsChanged?: () => void;
}) {
  // ── The library ────────────────────────────────────────────────────────
  const { rows: tracks, reload: reloadTracks } = useLibraryTracks(libraryId);
  const [lists, setLists] = useState<{ artists: MediaEntry[]; albums: MediaEntry[] } | null>(null);
  const [aliases, setAliases] = useState<Map<number, string[]>>(() => new Map());
  const [failed, setFailed] = useState<string | null>(null);
  useEffect(() => {
    let cancelled = false;
    const load = () => {
      Promise.all([loadEntries(libraryId, "artists"), loadEntries(libraryId, "albums")])
        .then(([artists, albums]) => {
          if (cancelled) return;
          setLists({ artists, albums });
          setFailed(null);
        })
        .catch((e) => !cancelled && setFailed(String(e)));
      invoke<[number, string][]>("get_artist_aliases", { libraryId })
        .then((rows) => {
          if (cancelled) return;
          const map = new Map<number, string[]>();
          for (const [id, name] of rows) map.set(id, [...(map.get(id) ?? []), name]);
          setAliases(map);
        })
        .catch((e) => console.error("Failed to load artists' other names:", e));
    };
    load();
    window.addEventListener("waverunner:library-rescanned", load);
    return () => {
      cancelled = true;
      window.removeEventListener("waverunner:library-rescanned", load);
    };
  }, [libraryId, loadEntries]);

  const { likedOnly, scope } = useLikedOnly(libraryId);
  const hearts = useLovedVersion(likedOnly);
  const { genres, playlists } = useMemo(
    () =>
      likedOnly && scope
        ? likedSidebar(scope, allPlaylists ?? [])
        : { genres: allGenres, playlists: allPlaylists },
    [likedOnly, scope, allGenres, allPlaylists],
  );

  // ── Matching ───────────────────────────────────────────────────────────
  const artistDocs = useMemo(
    () =>
      (lists?.artists ?? []).map((a) => makeDoc(a, a.title, { aliases: aliases.get(a.id) })),
    [lists, aliases],
  );
  const albumDocs = useMemo(() => docsFor(lists?.albums, albumDoc), [lists]);
  const trackDocs = useMemo(() => docsFor(tracks, trackDoc), [tracks]);

  const search = useSearchQuery(libraryId, query);
  const { settled, parsed, remember } = search;
  const ready = lists !== null && tracks !== null && (!likedOnly || scope !== null);
  const found = useMemo(() => {
    if (!parsed || !ready) return null;
    const liked = likedOnly ? scope : null;
    return {
      artists: searchDocs(artistDocs, parsed, liked ? (a) => liked.artists.has(a.id) : undefined),
      albums: searchDocs(albumDocs, parsed, liked ? (a) => liked.albums.has(a.id) : undefined).map((h) => h.item),
      tracks: searchDocs(trackDocs, parsed, liked ? isLiked : undefined).map((h) => h.item),
      genres: searchDocs(docsFor(genres, genreDoc), parsed).map((h) => h.item),
      playlists: searchDocs(docsFor(playlists, playlistDoc), parsed).map((h) => h.item),
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [parsed, ready, likedOnly, scope, hearts, artistDocs, albumDocs, trackDocs, genres, playlists]);

  const openArtist = useCallback(
    (e: MediaEntry) => {
      remember();
      onOpenEntry("artist", e.id, e.title, e);
    },
    [remember, onOpenEntry],
  );
  const openAlbum = useCallback(
    (e: MediaEntry) => {
      remember();
      onOpenEntry("album", e.id, e.title, e);
    },
    [remember, onOpenEntry],
  );

  // ── Results ────────────────────────────────────────────────────────────
  const showMbDots = !useMbHidden(libraryId);
  const aliasOf = useMemo(
    () => new Map((found?.artists ?? []).filter((h) => h.alias).map((h) => [h.item.id, h.alias!])),
    [found],
  );
  const renderArtist = useCallback(
    (a: MediaEntry) => {
      const alias = aliasOf.get(a.id);
      return (
        <ArtistCard
          key={a.id}
          artist={a}
          subtitle={alias ? `also “${alias}”` : a.role_display}
          showMbDots={showMbDots}
          getCoverUrl={getCoverUrl}
          onNavigate={openArtist}
        />
      );
    },
    [aliasOf, showMbDots, getCoverUrl, openArtist],
  );
  const renderAlbum = useCallback(
    (a: MediaEntry) => (
      <AlbumCard key={a.id} album={a} showMbDots={showMbDots} getCoverUrl={getCoverUrl} onOpen={openAlbum} />
    ),
    [showMbDots, getCoverUrl, openAlbum],
  );
  const artists = useMemo(() => (found?.artists ?? []).map((h) => h.item), [found]);

  const cards = (id: SearchSection, label: string, items: MediaEntry[], renderItem: (e: MediaEntry) => ReactNode): ResultSection => ({
    id,
    label,
    count: items.length,
    render: (shown) => (
      <ResultCards
        items={items}
        renderItem={renderItem}
        shown={shown}
        rowHeight={CARD_ESTIMATE}
        resetKey={`${id}|${settled}`}
        scrollRef={scrollRef}
      />
    ),
  });

  const sections: ResultSection[] | null = found && [
    cards("artists", "Artists", artists, renderArtist),
    cards("albums", "Albums", found.albums, renderAlbum),
    {
      id: "tracks",
      label: "Tracks",
      count: found.tracks.length,
      few: FEW_TRACKS,
      render: ({ open }) => (
        <TrackList
          libraryId={libraryId}
          rows={found.tracks}
          limit={open ? undefined : FEW_TRACKS}
          resetKey={`${settled}|${open}`}
          onChanged={reloadTracks}
          onPlayQueue={(items, start) => {
            remember();
            onPlayQueue(items, start);
          }}
          currentTrackId={currentTrackId}
          playing={playing}
          onEnqueue={onEnqueue}
          onPlaylistsChanged={onPlaylistsChanged}
          getCoverUrl={getCoverUrl}
          onNavigateToArtist={(id, title) => {
            remember();
            onOpenEntry("artist", id, title);
          }}
          onNavigateToAlbum={(id, title) => {
            remember();
            onOpenEntry("album", id, title);
          }}
        />
      ),
    },
    {
      id: "genres",
      label: "Genres",
      count: found.genres.length,
      few: FEW_CHIPS,
      render: ({ open }) => (
        <GenreChips
          genres={found.genres}
          open={open}
          onOpen={(genre) => {
            remember();
            onOpenGenre(genre);
          }}
        />
      ),
    },
    {
      id: "playlists",
      label: "Playlists",
      count: found.playlists.length,
      few: FEW_CHIPS,
      render: ({ open }) => (
        <PlaylistChips
          playlists={found.playlists}
          open={open}
          onOpen={(playlist) => {
            remember();
            onOpenPlaylist(playlist);
          }}
        />
      ),
    },
  ];

  return (
    <SearchShell
      search={search}
      onQueryChange={onQueryChange}
      placeholder="Artists, albums, tracks, genres, playlists"
      section={section}
      onSectionChange={onSectionChange}
      sections={sections}
      failed={failed}
      nothing={likedOnly ? "Nothing liked matches" : undefined}
      scrollRef={scrollRef}
    />
  );
}
