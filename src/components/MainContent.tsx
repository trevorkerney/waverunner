import { useState, useCallback, useRef, useEffect, useLayoutEffect, useMemo, forwardRef, useImperativeHandle, memo, type RefObject, type ReactNode, type CSSProperties, type MouseEvent as ReactMouseEvent } from "react";
import {
  DndContext,
  closestCenter,
  PointerSensor,
  useSensor,
  useSensors,
  type DragEndEvent,
  type DragStartEvent,
  DragOverlay,
  useDroppable,
  pointerWithin,
  type CollisionDetection,
  type DropAnimation,
  type Over,
  defaultDropAnimationSideEffects,
} from "@dnd-kit/core";
import {
  SortableContext,
  rectSortingStrategy,
  verticalListSortingStrategy,
  useSortable,
} from "@dnd-kit/sortable";
import { CSS } from "@dnd-kit/utilities";
import { open as openDialog } from "@tauri-apps/plugin-dialog";
import { ConfirmDialog } from "@/components/ConfirmDialog";
import { useFlipList } from "@/hooks/useFlipList";
import type { GridWindow } from "@/hooks/useGridWindow";
import { WindowedGrid } from "@/components/WindowedGrid";
import { useMbHidden } from "@/lib/mbVisibility";
import { usePlaylistsOffered, useServerLibrary } from "@/lib/serverLibrary";
import { MbDot } from "@/components/music/MbDot";
import { Slider } from "@/components/ui/slider";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
  DropdownMenuSeparator,
} from "@/components/ui/dropdown-menu";
import {
  ContextMenu,
  ContextMenuTrigger,
  ContextMenuContent,
  ContextMenuItem,
  ContextMenuSeparator,
} from "@/components/ui/context-menu";
import { Button } from "@/components/ui/button";
import { Spinner } from "@/components/ui/spinner";
import {
  Search,
  Folder,
  ArrowUpDown,
  ArrowUp,
  Pencil,
  Play,
  Image as ImageIcon,
  FolderPlus,
  Film,
  Tv,
  Trash2,
  RefreshCw,
  ChevronDown,
  ChevronRight,
  User as UserIcon,
  ListMusic,
  Music2,
  ListPlus,
  Save,
  Clapperboard,
  GitBranch,
  RotateCcw,
  Eye,
  EyeOff,
  LayoutGrid,
  Layers,
  Disc3,
  ListStart,
  ListEnd,
  Check,
  ListChecks,
  UserMinus,
} from "lucide-react";
import { invoke, convertFileSrc } from "@tauri-apps/api/core";
import { toast } from "@/lib/toast";
import { Library, MediaEntry, BreadcrumbItem, MovieDetail, MovieDetailUpdate, SeasonInfo, EpisodeInfo, ShowDetail, SeasonDetailLocal, EpisodeDetailLocal, TmdbSeasonDetail, TmdbEpisodeDetail, TmdbShowFieldSelection, TmdbSeasonFieldSelection, TmdbEpisodeFieldSelection, CastUpdateInfo, CastInfo, RatingInfo, ViewSpec, PersonInfo, PersonDetail, PersonSummary, PersonRole, PlaylistSummary, GenreSummary, SortPreset, WatchState, EpisodeWatchInfo, ContinueTarget, ShowEpisodeFlat, MusicQueueItem, MusicAlbumCard, MusicAlbumDetail, PlaylistTarget, SearchSection } from "@/types";
import { queueFromRelease, defaultRelease } from "@/components/music/musicQueue";
import { scopeKeyFor, viewCacheKey } from "@/lib/complications";
import { isLiked, useLikedOnly, useLovedVersion } from "@/lib/likedFilter";
import { matchesAll, parseQuery } from "@/lib/searchMatch";
import { BAR_CONTROL, BarSearch, barToggle, LikedOnlyButton, TopBar } from "@/components/TopBar";
import { SearchPage } from "@/components/music/SearchPage";
import { VideoSearchPage } from "@/components/VideoSearchPage";
import { useSlowAction } from "@/hooks/useSlowAction";
import { ExtrasDialog } from "@/components/ExtrasDialog";
import { SortPresetSaveDialog } from "@/components/SortPresetSaveDialog";
import { TmdbMatchDialog } from "@/components/TmdbMatchDialog";
import { TmdbShowMatchDialog } from "@/components/TmdbShowMatchDialog";
import { CoversDialog, CoversMenuItem, type CoversTarget } from "@/components/CoversDialog";
import { TmdbEpisodeSourceDialog } from "@/components/TmdbEpisodeSourceDialog";
import { BackdropSelectDialog } from "@/components/BackdropSelectDialog";
import rtCriticsIcon from "@/assets/ratings/rt-critics.svg";
import rtAudienceIcon from "@/assets/ratings/rt-audience.svg";
import rtCriticsRottenIcon from "@/assets/ratings/rt-critics-rotten.svg";
import rtAudienceRottenIcon from "@/assets/ratings/rt-audience-rotten.svg";
import imdbIcon from "@/assets/ratings/imdb.svg";
import metacriticIcon from "@/assets/ratings/metacritic.svg";
import { PeoplePage } from "@/components/PeopleGrid";
import { ScrubberRail } from "@/components/ScrubberRail";
import { CreatePlaylistDialog } from "@/components/CreatePlaylistDialog";
import { CreatePlaylistCollectionDialog } from "@/components/CreatePlaylistCollectionDialog";
import { AddToPlaylistDialog } from "@/components/AddToPlaylistDialog";
import { RenameDialog } from "@/components/RenameDialog";
import { NameDialog } from "@/components/NameDialog";
import { ArtistDetailPage } from "@/components/music/ArtistDetailPage";
import { PlaylistTrackList } from "@/components/music/PlaylistTrackList";
import { PlaylistVideoList } from "@/components/PlaylistVideoList";
import type { PlayPlaylistArgs } from "@/hooks/usePlayer";
import { NoteBlock } from "@/components/NoteBlock";
import { HomePage } from "@/components/HomePage";
import { CombineSelectedDialog, type AlbumSelection, type DiscName, type DiscStart } from "@/components/music/CombineSelectedDialog";
import { ReleaseMatchDialog } from "@/components/music/ReleaseMatchDialog";
import { useHeldAlbums } from "@/lib/backgroundJobs";
import {
  ShapeHintPill,
  ShapeHintsBanner,
  ShapeHintsPage,
  type ShapeHint,
} from "@/components/music/ShapeHints";
import { isServerLibrary, type ServerPluginState, type ShapeHintLite } from "@/types";

/** Server libraries whose server has been asked about the waverunner plugin
 *  in this run of the app (see the effect beside `shapeLibraryId`). */
const pluginChecked = new Set<string>();

/** What the combine dialog holds while no selection is in progress. */
const EMPTY_ALBUM_SELECTION: AlbumSelection = {
  libraryId: "",
  picked: [],
  keeperId: null,
  mode: "merge",
  busy: false,
  configuring: false,
};
import { PendingWorkStrip } from "@/components/music/PendingWork";
import { EditCharacterNameDialog, type CharacterEditTarget } from "@/components/EditCharacterNameDialog";
import { TmdbPersonSearchDialog } from "@/components/TmdbPersonSearchDialog";
import { ArtistsGrid } from "@/components/music/ArtistsGrid";
import { AlbumDetailPage } from "@/components/music/AlbumDetailPage";
import { MusicIssuesPage } from "@/components/music/MusicIssuesPage";
import { MetadataPage } from "@/components/MetadataPage";
import type { CenterFocus } from "@/components/music/MetadataCenter";
import { TracksPage } from "@/components/music/TracksPage";
import { LooseTracksSection } from "@/components/music/LooseTracksSection";
import { LooseTracksPage } from "@/components/music/LooseTracksPage";
import { SoundsLibraryPage } from "@/components/music/SoundsLibraryPage";

function letterForTitle(title: string): string {
  // Mirrors the backend's generate_sort_title: grids sort with leading English
  // articles stripped ("The Office" files under O), so the scrubber letter must
  // come from the same key or T-jumps land on "The …" titles sorted elsewhere.
  // Accents fold to their base letter (Ænima → A, Björk → B) the way the
  // backend's sort key folds them, so the rail and the order agree.
  let t = title
    .trim()
    .toLowerCase()
    .replace(/æ/g, "ae")
    .replace(/œ/g, "oe")
    .replace(/ø/g, "o")
    .replace(/ß/g, "ss")
    .normalize("NFKD")
    .replace(/[̀-ͯ]/g, "");
  for (const article of ["the ", "a ", "an "]) {
    if (t.startsWith(article)) {
      t = t.slice(article.length).trim();
      break;
    }
  }
  const c = t.charAt(0).toUpperCase();
  return c >= "A" && c <= "Z" ? c : "#";
}

// Granularity of the date jump rail. Smaller = finer markers (1 = every year,
// 5 = half-decades). Buckets a 4-digit year string to its group's start year.
const YEAR_RAIL_STEP = 5;
// The rail's entry for the undated group that leads a date sort.
const UNDATED_RAIL_LABEL = "—";
function yearBucket(year: string | null | undefined): string | null {
  if (!year || year.length < 4) return null;
  const y = parseInt(year.slice(0, 4), 10);
  if (Number.isNaN(y)) return null;
  return String(Math.floor(y / YEAR_RAIL_STEP) * YEAR_RAIL_STEP);
}

function getDisplayCover(entry: MediaEntry): string | null {
  if (entry.selected_cover && entry.covers.includes(entry.selected_cover)) {
    return entry.selected_cover;
  }
  return entry.covers[0] || null;
}

/** Stable, collision-free sortable id for a grid entry.
 *  - Playlist links use their `link_id` (distinct across playlists).
 *  - Nested playlist_collections use `pc-<id>` so they don't collide with real
 *    media_entry ids (both id spaces AUTOINCREMENT from 1).
 *  - Everything else (movies, shows, media_collections, artists) keeps its numeric
 *    media_entry id so existing library drag-and-drop, key-by-id, and
 *    update_sort_order flows keep working unchanged. */
function sortableIdFor(entry: MediaEntry): string | number {
  if (entry.link_id != null) return `link-${entry.link_id}`;
  if (entry.entry_type === "playlist_collection") return `pc-${entry.id}`;
  return entry.id;
}

function formatReleaseDate(date: string | null | undefined): string | null {
  if (!date) return null;
  if (/^\d{4}$/.test(date)) return date;
  if (/^\d{4}-\d{2}$/.test(date)) {
    const [y, m] = date.split("-");
    return new Date(+y, +m - 1).toLocaleString("en-US", { month: "long", year: "numeric" });
  }
  if (/^\d{4}-\d{2}-\d{2}$/.test(date)) {
    const [y, m, d] = date.split("-");
    return new Date(+y, +m - 1, +d).toLocaleString("en-US", { month: "long", day: "numeric", year: "numeric" });
  }
  return date;
}

interface MainContentProps {
  entries: MediaEntry[];
  people: PersonSummary[] | null;
  playlists: PlaylistSummary[] | null;
  genres: GenreSummary[] | null;
  onSelectGenre: (libraryId: string, genre: string) => void;
  activeView: ViewSpec | null;
  selectedEntry: MediaEntry | null;
  loading: boolean;
  breadcrumbs: BreadcrumbItem[];
  coverSize: number;
  onCoverSizeChange: (size: number) => void;
  search: string;
  onSearchChange: (search: string) => void;
  /** Search page: open one kind of result on its own (null = all of them). */
  onSearchSectionChange: (section: SearchSection | null) => void;
  /** Search page: all of one kind of entry in the library, or of one role's
   *  people. */
  loadSearchEntries: (
    libraryId: string,
    what: "artists" | "albums" | "movies" | "shows" | "collections",
  ) => Promise<MediaEntry[]>;
  loadSearchPeople: (libraryId: string, role: PersonRole) => Promise<PersonSummary[]>;
  /** The selected library's genres and playlists, as the sidebar has them. */
  libraryGenres: GenreSummary[] | undefined;
  libraryPlaylists: PlaylistSummary[] | undefined;
  onNavigate: (entry: MediaEntry) => void;
  onNavigateToPerson: (person: PersonInfo, role: PersonRole) => void;
  onTogglePersonFavorite: (person: PersonSummary) => void;
  peopleMode: "top" | "all";
  onPeopleModeChange: (mode: "top" | "all") => void;
  onNavigateToPlaylist: (playlist: PlaylistSummary) => void;
  onPlaylistChanged: (libraryId: string) => void;
  /** Open the Loose-tracks page for a music library. */
  onOpenLooseTracks?: (libraryId: string) => void;
  /** Loose-track count for the Albums header button — rides the grid
   *  payload/cache so the button renders in the same commit as the grid. */
  looseCount?: number | null;
  /** Music Albums view: the shape hints from the grid payload (null while
   *  the grid loads, or on any other view). */
  shapeHints?: ShapeHintLite[] | null;
  selectedLibrary: Library | null;
  sortMode: string;
  onSortModeChange: (mode: string) => void;
  presets: SortPreset[];
  selectedPresetId: number | null;
  onChangePreset: (presetId: number | null) => Promise<void> | void;
  onSavePreset: (name: string, overwrite: boolean) => Promise<void>;
  onDeletePreset: (presetId: number) => Promise<void> | void;
  onSortOrderChange: (reordered: MediaEntry[]) => void;
  onRenameEntry: (entryId: number, newTitle: string) => Promise<string | null>;
  onTitleChanged: (entryId: number, newTitle: string) => void;
  /** Playlist collections' one cover (add = replace). Library entries and
   *  playlist links manage covers through the Covers dialog instead. */
  onAddCover: (entryId: number, opts?: { playlistCollection?: boolean }) => Promise<void>;
  onMoveEntry: (entryId: number, newParentId: number | null, insertBeforeId: number | null, anchor?: { id: number; viewportTop: number }) => Promise<void>;
  onCreateCollection: (name: string) => Promise<number | null>;
  onDeleteEntry: (entryId: number) => Promise<void>;
  onEntryChanged: () => void;
  getCoverUrl: (filePath: string) => string;
  getCoverAspect: (filePath: string) => number | undefined;
  getFullCoverUrl: (filePath: string) => string;
  scrollContainerRef: RefObject<HTMLDivElement | null>;
  onPlayFile?: (path: string, title: string, opts?: { watch?: { kind: "movie" | "episode"; id: number }; startSecs?: number }) => void | Promise<void>;
  onPlayInteractive?: (args: { libraryId: string; entryId: number; title: string; fresh?: boolean }) => void;
  onPlayEpisode?: (args: { libraryId: string; showId: number; showTitle: string; startEpisodeId: number; startSecs?: number }) => void | Promise<void>;
  /** A video playlist played through, starting from one of its items. */
  onPlayPlaylist?: (args: PlayPlaylistArgs) => void | Promise<void>;
  onPlayMusicQueue?: (items: MusicQueueItem[], startIndex: number) => void;
  /** "Play next" / "Add to queue" from music context menus. */
  onEnqueueMusic?: (items: MusicQueueItem[], mode: "next" | "last") => void;
  /** Playlist-row links — the now-playing bar's navigation handlers. */
  onOpenMusicAlbum?: (albumId: number, albumTitle: string, trackId?: number) => void;
  onOpenMusicArtist?: (artistId: number, artistName: string) => void;
  /** Home-card "Go to page" — cross-library detail navigation (App-owned).
   *  focusTrackId (albums): scroll to and highlight that track on arrival. */
  onOpenLibraryEntry?: (libraryId: string, entry: MediaEntry, focusTrackId?: number) => void;
  /** Album-less Home tiles → the Tracks page, scrolled to the track. */
  onOpenLibraryTrack?: (libraryId: string, trackId: number) => void;
  /** One-shot scroll-to-track request for the Tracks page. */
  musicTracksFocusRequest?: { trackId: number; nonce: number } | null;
  /** Track id in the now-playing bar, for album-page row highlighting. */
  musicCurrentTrackId?: number | null;
  /** Whether that track is actively playing (false = paused) — freezes the
   *  row equalizer bars. */
  musicPlaying?: boolean;
  /** One-shot request for the album page: scroll to a track (now-playing bar
   *  title link) and/or switch onto a release (metadata center link). The
   *  nonce distinguishes repeat clicks. */
  musicFocusRequest?: { albumId: number; trackId?: number; releaseId?: number; nonce: number } | null;
  /** Metadata page: one-shot landing target (pane + card). */
  metadataFocus?: CenterFocus | null;
  /** Metadata page: a match/undo landed — the host drops caches and refreshes. */
  onMetadataChanged?: (libraryId: string) => void;
  /** Metadata page album links: open the album, switched onto a release. */
  onOpenMusicAlbumFromMetadata?: (albumId: number, title: string, releaseId: number | null, trackId?: number) => void;
  /** Open a music library's suggested-combines page — the Albums banner's
   *  Review, a card's pill (with its hint's key, to land on that card) and
   *  the Metadata guide's "Fix the library's shape" Go. */
  onOpenCombines?: (libraryId: string, focusKey?: string) => void;
  /** Suggested-combines page: the one-shot card to land on. */
  combinesFocus?: { key: string; nonce: number } | null;
  /** Any library exists — Home shows the "create one" landing otherwise. */
  hasLibraries: boolean;
}

// Artists page: hide artists whose only presence is feature credits on other
// artists' albums. An implicit in-app pref (instant apply, persisted in the
// background), cached module-wide so later mounts don't flash the default
// before the settings load — the ArtistDetailPage view/sort pattern.
const HIDE_FEATURE_ONLY_KEY = "artists_hide_feature_only";
let cachedHideFeatureOnly: boolean | null = null;
// Feature-only = the credits-mode subtitle is nothing but "N feature(s)"
// — no albums/EPs/singles/compilations, no loose tracks. The backend bakes
// that breakdown into collection_display for the sort-mode subtitles, so
// the same string tells us the shape of an artist's presence without a
// refetch (the hearts subtitle is read the same way in ArtistsGrid).
const isFeatureOnlyArtist = (e: MediaEntry) => /^\d+ features?$/.test(e.collection_display ?? "");

/** A MediaEntry with only what navigating to an artist or album needs. */
function musicEntryStub(entryType: "artist" | "album", id: number, title: string): MediaEntry {
  return {
    id,
    title,
    year: null,
    end_year: null,
    folder_path: "",
    parent_id: null,
    entry_type: entryType,
    covers: [],
    selected_cover: null,
    child_count: 0,
    season_display: null,
    collection_display: null,
    tmdb_id: null,
    link_id: null,
    interactive: false,
    watched: false,
    watch_progress: null,
    unwatched: false,
    has_progress: false,
  };
}

export function MainContent({
  entries,
  people,
  playlists,
  genres,
  onSelectGenre,
  activeView,
  selectedEntry,
  loading: loadingEntries,
  breadcrumbs,
  coverSize,
  onCoverSizeChange,
  search,
  onSearchChange,
  onSearchSectionChange,
  loadSearchEntries,
  loadSearchPeople,
  libraryGenres,
  libraryPlaylists,
  onNavigate,
  onNavigateToPerson,
  onTogglePersonFavorite,
  peopleMode,
  onPeopleModeChange,
  onNavigateToPlaylist,
  onPlaylistChanged,
  onOpenLooseTracks,
  looseCount,
  shapeHints,
  selectedLibrary,
  sortMode,
  onSortModeChange,
  presets,
  selectedPresetId,
  onChangePreset,
  onSavePreset,
  onDeletePreset,
  onSortOrderChange,
  onRenameEntry,
  onTitleChanged,
  onAddCover,
  onMoveEntry,
  onCreateCollection,
  onDeleteEntry,
  onEntryChanged,
  getCoverUrl,
  getCoverAspect,
  getFullCoverUrl,
  scrollContainerRef,
  onPlayFile,
  onPlayInteractive,
  onPlayEpisode,
  onPlayPlaylist,
  onPlayMusicQueue,
  onEnqueueMusic,
  onOpenMusicAlbum,
  onOpenMusicArtist,
  onOpenLibraryEntry,
  onOpenLibraryTrack,
  musicTracksFocusRequest,
  musicCurrentTrackId,
  musicPlaying,
  musicFocusRequest,
  metadataFocus,
  onMetadataChanged,
  onOpenMusicAlbumFromMetadata,
  onOpenCombines,
  combinesFocus,
  hasLibraries,
}: MainContentProps) {
  // Album SELECTION MODE — entered from a card's context menu, exited with
  // Escape or Done. Cards grow checkboxes and clicking toggles instead of
  // navigating; bulk actions live in the toolbar strip (no overlay panel).
  // Built generic so other bulk actions can join later.
  const [albumSelect, setAlbumSelect] = useState<AlbumSelection | null>(null);
  // The bar's box while picking: narrows the grid to an album or artist, so
  // two that are far apart can both be picked. Gone with the selection.
  const [pickFilter, setPickFilter] = useState("");
  const picking = albumSelect !== null;
  useEffect(() => {
    if (!picking) setPickFilter("");
  }, [picking]);
  // "Match as one release…" on a selection (user's ask, 2026-10-18): the
  // release is picked first and the combine's disc numbers come from it.
  const [releaseMatchOpen, setReleaseMatchOpen] = useState(false);
  // Albums a queued combine holds (user's call, 2026-10-19: combines run
  // behind a sidebar line): their cards dim and can't join another pick
  // until the job lands.
  const heldAlbumIds = useHeldAlbums();
  // Shape hints — albums that look like one album (see ShapeHints.tsx).
  // They ride the grid payload (`shapeHints` prop, null while it loads), so
  // the banner and the card pills render in the grid's own commit and the
  // page never shifts under a late arrival; the suggestions page (a view
  // of its own, "combines") hydrates the members itself.
  // A card's pill opens that page AT its hint (user's call, 2026-10-18 —
  // it used to open the combine dialog straight away): the hint's key,
  // which the page scrolls to and outlines.
  const selectedLibraryId = selectedLibrary?.id ?? null;
  const openHintReview = useCallback(
    (hint: ShapeHintLite) => {
      if (selectedLibraryId) onOpenCombines?.(selectedLibraryId, hint.key);
    },
    [selectedLibraryId, onOpenCombines],
  );
  // The library whose shape hints this page deals in: its Albums page (the
  // banner and the pills) or its suggestions page.
  const shapeLibraryId =
    selectedLibrary?.format === "music" &&
    ((activeView?.kind === "albums" && !selectedEntry) || activeView?.kind === "combines")
      ? selectedLibrary.id
      : null;
  // A server library's hints are shown only where its server has the
  // waverunner plugin and the account may change what it holds — which the
  // app otherwise learns at a refresh. So the first time a server library's
  // Albums page is opened in a run, the server is asked, and the page
  // reloads if the answer changed (the plugin was installed or removed, or
  // the account's rights changed, since the last refresh). Quiet either
  // way: a server that can't be reached leaves things as they were.
  const shapeLibraryOnServer = isServerLibrary(selectedLibrary);
  useEffect(() => {
    if (!shapeLibraryId || !shapeLibraryOnServer || pluginChecked.has(shapeLibraryId)) return;
    const libraryId = shapeLibraryId;
    pluginChecked.add(libraryId);
    void (async () => {
      try {
        const before = await invoke<ServerPluginState>("server_plugin_state", { libraryId });
        const now = await invoke<ServerPluginState>("server_plugin_check", { libraryId });
        if (before.release_groups !== now.release_groups || before.can_edit !== now.can_edit) {
          onMetadataChanged?.(libraryId);
        }
      } catch {
        // Not reached: asked again the next time the app runs.
      }
    })();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [shapeLibraryId, shapeLibraryOnServer]);
  // An album can sit in two hints (a split pair inside a box): the pill
  // shows the first — the list comes likely-first, then smaller groups.
  const hintByAlbum = useMemo(() => {
    const m = new Map<number, ShapeHintLite>();
    for (const h of shapeHints ?? []) {
      for (const id of h.member_ids) if (!m.has(id)) m.set(id, h);
    }
    return m;
  }, [shapeHints]);
  // A hint's Combine: selection mode with the group picked, the mode and the
  // suggested artist set, and NO keeper chosen (user's call, 2026-10-17: a
  // suggestion doesn't preselect one) — the dialog opens at once, over the
  // suggestions page, which is still there when the combine lands or is
  // cancelled. `as` "release": the group goes to Match as one release
  // instead, straight from its card (their go, 2026-12-23).
  const openHint = useCallback(
    (hint: ShapeHint, as: "combine" | "release") => {
      if (!shapeLibraryId) return;
      const picked = hint.members.map((m) => ({ id: m.album_id, title: m.title }));
      setReleaseMatchOpen(as === "release");
      setAlbumSelect({
        libraryId: shapeLibraryId,
        picked,
        keeperId: null,
        mode: hint.mode,
        busy: false,
        configuring: as === "combine",
        suggestedArtist: hint.album_artist,
        discBySource: hint.disc_map
          ? Object.fromEntries(hint.disc_map.map((d) => [d.album_id, d.disc_no]))
          : null,
        hintReason: hint.reason,
        suggestedFolder: hint.folder,
      });
    },
    [shapeLibraryId],
  );
  const [gridMenuOpen, setGridMenuOpen] = useState(false);
  // ONE context menu for the whole grid. Cards don't carry their own menu
  // root (a menu root is a stack of floating-ui hooks — hundreds of them
  // was a measurable slice of a big grid's mount); a right-click captures
  // which card it landed on and the shared menu shows that card's items.
  // The target sticks until the next right-click so the items don't swap
  // under the close animation.
  const [menuEntry, setMenuEntry] = useState<MediaEntry | null>(null);
  // Inline-rename target (was per-card state; the menu that starts it is
  // grid-level now). Keyed by sortable id, like the cards.
  const [renamingId, setRenamingId] = useState<string | number | null>(null);
  const endRename = useCallback(() => setRenamingId(null), []);
  // Optimistic watched/unwatched from the menu: entry lists are cached
  // upstream, so the card corrects itself locally until the next real fetch
  // (a new entries array) replaces the flags.
  const [watchOverrides, setWatchOverrides] = useState<Map<number, "watched" | "unwatched">>(() => new Map());
  useEffect(() => {
    setWatchOverrides((m) => (m.size ? new Map() : m));
  }, [entries]);
  const toggleAlbumSelect = useCallback((entry: MediaEntry) => {
    if (heldAlbumIds.has(entry.id)) return;
    setAlbumSelect((s) => {
      if (!s) return s;
      const has = s.picked.some((p) => p.id === entry.id);
      const picked = has
        ? s.picked.filter((p) => p.id !== entry.id)
        : [...s.picked, { id: entry.id, title: entry.title }];
      // Keeper defaults to the first pick and re-homes if it's unchecked.
      let keeperId = s.keeperId;
      if (has && keeperId === entry.id) keeperId = picked[0]?.id ?? null;
      if (!has && keeperId == null) keeperId = entry.id;
      return { ...s, picked, keeperId };
    });
  }, [heldAlbumIds]);
  // Context-menu entrance: "Select" enters the mode with THAT album picked;
  // used again while the mode is live it just toggles, like a card click.
  const startAlbumSelect = useCallback(
    (entry: MediaEntry) => {
      if (!selectedLibrary) return;
      if (albumSelect && albumSelect.libraryId === selectedLibrary.id) {
        toggleAlbumSelect(entry);
        return;
      }
      setAlbumSelect({
        libraryId: selectedLibrary.id,
        picked: [{ id: entry.id, title: entry.title }],
        keeperId: entry.id,
        mode: "merge",
        busy: false,
        configuring: false,
      });
    },
    [selectedLibrary, albumSelect, toggleAlbumSelect],
  );
  const combineSelected = useCallback(async (
    targetReleaseFolder: string | null,
    title: string | null,
    discs: DiscName[],
    albumArtist: string | null,
    discStarts: DiscStart[],
  ) => {
    if (!albumSelect || albumSelect.keeperId == null || albumSelect.picked.length < 2) return;
    const { libraryId, picked, keeperId, mode } = albumSelect;
    setAlbumSelect((s) => (s ? { ...s, busy: true } : s));
    try {
      // Queued (user's call, 2026-10-19): the dialog closes now, the job
      // runs behind its sidebar line — the title write, then the combine
      // (identity token, release membership, disc numbers and names, the
      // album-artist answer in one write, and the scoped rescan). The
      // landing refreshes the grid through music-job-done; a failure is a
      // persistent toast. No success toast: the cards folding is the
      // confirmation, undo lives in History.
      await invoke("enqueue_combine_job", {
        libraryId,
        sourceIds: picked.filter((p) => p.id !== keeperId).map((p) => p.id),
        targetId: keeperId,
        mode,
        targetReleaseFolder,
        albumArtist,
        discNames: discs.map((d) => ({ disc_no: d.discNo, title: d.title })),
        discBySource: mode === "merge" && discStarts.length > 0 ? discStarts : null,
        trackSlots: null,
        title,
        label:
          mode === "merge"
            ? `Combining ${picked.length} albums into one track list`
            : `Combining ${picked.length} albums as separate releases`,
        matching: null,
      });
      setAlbumSelect(null);
    } catch (err) {
      toast.error(String(err));
      setAlbumSelect((s) => (s ? { ...s, busy: false } : s));
    }
  }, [albumSelect]);
  useEffect(() => {
    if (!albumSelect || albumSelect.busy) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape" && !albumSelect.configuring) setAlbumSelect(null);
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [albumSelect]);

  // Character-name edit (person filmography cards + detail-page cast cards).
  const [characterEdit, setCharacterEdit] = useState<{
    personId: number;
    personName: string;
    target: CharacterEditTarget;
  } | null>(null);
  const [savePresetOpen, setSavePresetOpen] = useState(false);

  // The unified covers menu. Music albums are release-scoped (grid = the
  // default release); everything else manages the entry's covers.
  // The dialog's open/target state lives in CoversHost (below), reached
  // through a ref: setting state HERE re-rendered every card in the grid
  // before the dialog could mount — a visible lag between the menu click
  // and the modal on big libraries.
  const coversHostRef = useRef<CoversHostHandle | null>(null);
  const openCoversMenu = useCallback((entry: MediaEntry) => {
    if (!selectedLibrary) return;
    // Inside a playlist the row is a link: same pool as the target, but the
    // pick is the link's own (the grid shows the link's current cover).
    const link = entry.link_id != null ? { linkId: entry.link_id, selectedCover: entry.selected_cover } : undefined;
    // A track link's covers are its album's (releases pool the art).
    const albumId =
      selectedLibrary.format === "music"
        ? entry.entry_type === "album"
          ? entry.id
          : entry.entry_type === "track"
            ? entry.parent_id
            : null
        : null;
    coversHostRef.current?.open(
      albumId != null
        ? {
            kind: "release",
            libraryId: selectedLibrary.id,
            albumId,
            releaseId: null,
            title: entry.title,
            link,
          }
        : {
            kind: "entry",
            libraryId: selectedLibrary.id,
            entryId: entry.id,
            entryType: entry.entry_type,
            title: entry.title,
            link,
          },
    );
  }, [selectedLibrary]);

  const deletePlaylistCollection = useCallback(async (collectionId: number) => {
    try {
      await invoke("delete_playlist_collection", { collectionId });
      if (selectedLibrary) onPlaylistChanged(selectedLibrary.id);
    } catch (err) {
      toast.error(String(err));
    }
  }, [selectedLibrary, onPlaylistChanged]);

  // The library's liked-only filter (the bar's button). These pages wait for
  // what it leaves rather than show everything first.
  const { likedOnly, scope: likedScope } = useLikedOnly(selectedLibrary?.id);
  const lovedVersion = useLovedVersion(likedOnly);
  const loading =
    loadingEntries || (likedOnly && !likedScope && !selectedEntry && activeView?.kind !== "playlists");

  // A spinner the instant loading starts flashes on every fast fetch, and
  // on the one-frame yield App takes before committing a cached grid. A
  // load has to last 150ms before it earns one; until then the region is
  // simply blank.
  const [spinnerDue, setSpinnerDue] = useState(false);
  useEffect(() => {
    if (!loading) {
      setSpinnerDue(false);
      return;
    }
    const t = window.setTimeout(() => setSpinnerDue(true), 150);
    return () => window.clearTimeout(t);
  }, [loading]);

  // The music Artists view mirrors People pages: its own two-mode sort
  // (alphabetical / most credited), letter sections, no presets, no size
  // slider, and instant (unanimated) sort switches.
  const isArtistsView =
    selectedLibrary?.format === "music" && activeView?.kind === "library-root";
  // Match-state dots on music cards (artists, albums): only while "Show
  // MusicBrainz outside this page" is on for the library.
  const gridMbHidden = useMbHidden(selectedLibrary?.format === "music" ? selectedLibrary.id : null);
  const showMbDots = selectedLibrary?.format === "music" && !gridMbHidden;
  // A server library is browse-and-play: the grid offers no rename, select
  // (which exists for combining) or two-tier heart sorts on it. Playlists
  // are offered where the library has them (the server's own), without
  // what a server playlist can't hold or isn't given here: folders, saved
  // orders, a description.
  const serverLibrary = useServerLibrary();
  const playlistsOffered = usePlaylistsOffered();

  // Artists-page "hide feature-only" toggle (see isFeatureOnlyArtist).
  const [hideFeatureOnly, setHideFeatureOnlyState] = useState(cachedHideFeatureOnly ?? false);
  useEffect(() => {
    if (cachedHideFeatureOnly !== null) return;
    invoke<Record<string, string>>("get_settings")
      .then((s) => {
        if (cachedHideFeatureOnly !== null) return;
        cachedHideFeatureOnly = s[HIDE_FEATURE_ONLY_KEY] === "true";
        setHideFeatureOnlyState(cachedHideFeatureOnly);
      })
      .catch(() => {});
  }, []);
  const setHideFeatureOnly = (v: boolean) => {
    cachedHideFeatureOnly = v;
    setHideFeatureOnlyState(v);
    invoke("set_setting", { key: HIDE_FEATURE_ONLY_KEY, value: v ? "true" : "false" }).catch(() => {});
  };

  // Folders in a playlist stay under the liked-only filter: their contents
  // are filtered once opened.
  const filteredEntries = useMemo(
    () => {
      const shown =
        isArtistsView && hideFeatureOnly ? entries.filter((e) => !isFeatureOnlyArtist(e)) : entries;
      const picked = picking ? parseQuery(pickFilter) : null;
      const among = picked ? shown.filter((e) => matchesAll(picked, [e.title, e.collection_display])) : shown;
      if (!likedOnly) return among;
      return among.filter((e) =>
        e.entry_type === "artist"
          ? likedScope?.artists.has(e.id)
          : e.entry_type === "album"
            ? likedScope?.albums.has(e.id)
            : e.entry_type === "track"
              ? isLiked({ id: e.id, loved: likedScope?.tracks.has(e.id) ? "liked" : null })
              : true,
      );
    },
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [isArtistsView, hideFeatureOnly, entries, picking, pickFilter, likedOnly, likedScope, lovedVersion],
  );

  // A video playlist's page is a plain list of movies and episodes. It has
  // no jump rail: an episode files under its show's name, not its own title,
  // so the rail's letters wouldn't be the list's.
  const isVideoPlaylistList =
    selectedLibrary?.format === "video" && activeView?.kind === "playlist-detail";

  // Jump rail for big grids — letters in alphabetical sort, decades in date sort.
  // Hidden for grids small enough to scan.
  const gridScrubber = useMemo(() => {
    if (selectedEntry || loading || isVideoPlaylistList) return null;
    if (sortMode === "alpha") {
      const seen = new Set<string>();
      for (const e of filteredEntries) seen.add(letterForTitle(e.title));
      if (seen.size < 2) return null;
      const labels = [...seen].sort((a, b) => (a === "#" ? -1 : b === "#" ? 1 : a.localeCompare(b)));
      return { labels, find: (l: string) => filteredEntries.find((e) => letterForTitle(e.title) === l) };
    }
    if (sortMode === "date" || sortMode === "date-desc" || sortMode === "year") {
      // Year buckets (YEAR_RAIL_STEP) in encounter order so the rail follows
      // the sort direction. Undated entries lead the grid in both
      // directions, so when there are any the rail starts with a dash for
      // them.
      const labels: string[] = [];
      const seen = new Set<string>();
      let undated = false;
      for (const e of filteredEntries) {
        const b = yearBucket(e.year);
        if (!b) {
          undated = true;
          continue;
        }
        if (!seen.has(b)) {
          seen.add(b);
          labels.push(b);
        }
      }
      if (undated) labels.unshift(UNDATED_RAIL_LABEL);
      if (labels.length < 2) return null;
      return {
        labels,
        find: (l: string) =>
          l === UNDATED_RAIL_LABEL
            ? filteredEntries.find((e) => !yearBucket(e.year))
            : filteredEntries.find((e) => yearBucket(e.year) === l),
      };
    }
    return null;
  }, [selectedEntry, loading, isVideoPlaylistList, filteredEntries, sortMode]);

  // Whether a jump rail applies to THIS entry set in *any* scrubbable mode (≥2
  // letters or ≥2 decades) — deliberately independent of the current sort. The
  // rail floats (absolute), so the only thing that changes the grid width is the
  // reserved right gutter; keying it off this (not `gridScrubber`) keeps the
  // gutter stable when toggling custom sort, which never shows a rail, so the
  // grid no longer reflows on the switch. Views with no grid rail at all
  // (detail/loading) reserve nothing.
  const scrubberApplies = useMemo(() => {
    if (selectedEntry || loading || isVideoPlaylistList) return false;
    const letters = new Set<string>();
    for (const e of filteredEntries) {
      letters.add(letterForTitle(e.title));
      if (letters.size >= 2) return true;
    }
    const buckets = new Set<string>();
    for (const e of filteredEntries) {
      const b = yearBucket(e.year);
      if (b) buckets.add(b);
      if (buckets.size >= 2) return true;
    }
    return false;
  }, [selectedEntry, loading, isVideoPlaylistList, filteredEntries]);

  const [dragId, setDragId] = useState<string | number | null>(null);
  const gridRef = useRef<HTMLDivElement | null>(null);
  // Navigation (switching All/Movies/TV, entering/leaving collections) and the
  // album picker's filter show the same entries at unrelated positions — FLIP
  // would send them flying across the grid. Rebaseline without animating on
  // those renders.
  const navKey = `${activeView ? viewCacheKey(activeView) : "none"}|${breadcrumbs[breadcrumbs.length - 1]?.id ?? "root"}|${pickFilter}`;

  // Inside a video collection: the last crumb is the collection itself — a
  // plain id + title crumb (detail pages carry `entry`, roots carry `view`).
  // Its note sits at the top of the grid, which has no title header.
  const lastCrumb = breadcrumbs[breadcrumbs.length - 1];
  const videoCollectionId =
    selectedLibrary?.format === "video" && lastCrumb && lastCrumb.id != null && !lastCrumb.view && !lastCrumb.entry
      ? lastCrumb.id
      : null;

  // Row windowing for the cover grid: only rows near the viewport mount
  // (the grid pads itself to full height for the rows that don't). This is
  // what makes an 800-album page mount like a 40-album one. Off for the
  // lists that share gridRef but aren't card grids (artists, music
  // playlists) and while a card is being dragged (it must stay mounted).
  // The window itself lives in WindowedGrid (its slice is that component's
  // state, so a scrolled row re-renders the grid, not this page); this is
  // the page's handle on it, for the scrubber and scroll restore.
  const gridWindowRef = useRef<GridWindow | null>(null);
  const scrollToIndex = useCallback(
    (index: number, delta?: number) => gridWindowRef.current?.scrollToIndex(index, delta),
    [],
  );
  const gridWindowEnabled =
    !selectedEntry &&
    !isArtistsView &&
    activeView?.kind !== "playlist-detail";

  const jumpToGridEntry = useCallback(
    (label: string) => {
      const target = gridScrubber?.find(label);
      const container = scrollContainerRef.current;
      if (!target || !container) return;
      // window.CSS — the bare `CSS` identifier is dnd-kit's transform helper here.
      const sel = `[data-flip-id="${window.CSS.escape(String(sortableIdFor(target)))}"]`;
      // Land the row where a row rests at the top of the page: under the
      // scroller's own padding, not against its edge. Scrolled by hand
      // (scrollTop arithmetic on THIS container) rather than scrollIntoView,
      // which aligns to the scrollport edge, ignores the padding, and is
      // free to move ancestor scrollers too — the jump sat visibly off.
      const padTop = parseFloat(getComputedStyle(container).paddingTop) || 0;
      const offset = (el: Element) =>
        el.getBoundingClientRect().top - (container.getBoundingClientRect().top + padTop);
      // The artists grid windows per letter section: its cards may not be
      // mounted, but every section header is — land on the header.
      const header = isArtistsView
        ? gridRef.current?.querySelector(`[data-letter="${window.CSS.escape(label)}"]`)
        : null;
      if (header) {
        container.scrollTop += offset(header);
        return;
      }
      const first = gridRef.current?.querySelector(sel);
      if (first) {
        container.scrollTop += offset(first);
      } else {
        // Not mounted (the window hasn't reached that row): scroll by the
        // row arithmetic, then let the settle loop below find the real card.
        scrollToIndex(filteredEntries.indexOf(target), padTop);
      }
      // Rows above the target are ESTIMATES until they render (windowing),
      // so the first jump can land off. Re-align over a few frames until the target stops moving —
      // each pass renders the surroundings and tightens the layout.
      let attempts = 0;
      const settle = () => {
        const el = gridRef.current?.querySelector(sel);
        if (!el) {
          if (attempts++ < 8) requestAnimationFrame(settle);
          return;
        }
        const delta = offset(el);
        if (Math.abs(delta) > 1 && attempts < 8) {
          attempts++;
          container.scrollTop += delta;
          requestAnimationFrame(settle);
        }
      };
      requestAnimationFrame(settle);
    },
    [gridScrubber, scrollContainerRef, scrollToIndex, filteredEntries, isArtistsView],
  );

  // Scroll restore (App) anchors on the card that sat at the top of the
  // viewport. With windowing that card may not be mounted when the page
  // comes back — App asks the grid to bring its row in first, then aligns
  // against the real element once it exists.
  useEffect(() => {
    const c = scrollContainerRef.current;
    if (!c) return;
    const onAnchor = (e: Event) => {
      const d = (e as CustomEvent<{ id: string; delta: number; handled: boolean }>).detail;
      // No windowed cover grid mounted (the artists view, a playlist's
      // track list): leave the event unhandled, and App restores the raw
      // offset — those pages pad themselves to full height too.
      if (!gridWindowRef.current) return;
      const idx = filteredEntries.findIndex((en) => String(sortableIdFor(en)) === d.id);
      if (idx < 0) return;
      scrollToIndex(idx, d.delta);
      d.handled = true;
    };
    c.addEventListener("waverunner:scroll-to-anchor", onAnchor);
    return () => c.removeEventListener("waverunner:scroll-to-anchor", onAnchor);
  }, [scrollContainerRef, filteredEntries, scrollToIndex]);
  const [newCollectionOpen, setNewCollectionOpen] = useState(false);
  const [deleteTarget, setDeleteTarget] = useState<MediaEntry | null>(null);
  const [deletingId, setDeletingId] = useState<number | null>(null);
  // Confirm-before-delete targets (empty/cheap ones skip confirmation entirely).
  const [deletePlaylistCollectionTarget, setDeletePlaylistCollectionTarget] = useState<MediaEntry | null>(null);
  const [deletePresetTarget, setDeletePresetTarget] = useState<SortPreset | null>(null);

  // Playlist-related dialog state (id/title is all the dialog needs — track
  // rows on the music pages funnel in here alongside full grid entries).
  // What "Add to playlist" was opened for: an entry (a movie, a track, or a
  // show — which goes in as its episodes), or explicit targets (an episode,
  // a season).
  const [addToPlaylistFor, setAddToPlaylistFor] = useState<{ id: number; title: string; targets?: PlaylistTarget[] } | null>(null);
  const [createCollectionOpen, setCreateCollectionOpen] = useState(false);
  const [renameCollectionFor, setRenameCollectionFor] = useState<MediaEntry | null>(null);

  const handleDelete = useCallback(async (entryId: number) => {
    setDeletingId(entryId);
    try {
      await onDeleteEntry(entryId);
    } finally {
      setDeletingId(null);
    }
  }, [onDeleteEntry]);

  // Album-card "Play next" / "Add to queue": the whole default release, in order.
  const enqueueAlbum = useCallback(
    async (entry: MediaEntry, mode: "next" | "last") => {
      if (!onEnqueueMusic) return;
      try {
        const detail = await invoke<MusicAlbumDetail>("get_album_detail", { entryId: entry.id });
        const release = defaultRelease(detail);
        if (!release || release.tracks.length === 0) return;
        onEnqueueMusic(queueFromRelease(detail, release), mode);
      } catch (err) {
        toast.error(String(err));
      }
    },
    [onEnqueueMusic]
  );

  const sensors = useSensors(
    useSensor(PointerSensor, { activationConstraint: { delay: 500, tolerance: 5 } })
  );

  const handleDragStart = useCallback((event: DragStartEvent) => {
    setDragId(event.active.id as string | number);
  }, []);

  // ── Drop-into-container animation support ─────────────────────────
  // When a card is dropped into a collection / the move-up zone, the overlay
  // "absorbs" into the target (see dropAnimation) and the source card stays
  // hidden until the refreshed entry list arrives — without this it would pop
  // back at its old spot and then vanish.
  const absorbTargetRef = useRef<{ x: number; y: number } | null>(null);
  const [pendingRemovalId, setPendingRemovalId] = useState<string | number | null>(null);

  const beginAbsorb = useCallback((over: Over, activeId: string | number) => {
    const r = over.rect;
    absorbTargetRef.current = { x: r.left + r.width / 2, y: r.top + r.height / 2 };
    setPendingRemovalId(activeId);
    // Safety net: if the move fails and the grid never changes, unhide the card.
    window.setTimeout(() => {
      setPendingRemovalId((cur) => (cur === activeId ? null : cur));
    }, 2000);
  }, []);

  // Clear the hide as soon as the entry has actually left the list.
  useEffect(() => {
    if (pendingRemovalId == null) return;
    if (!filteredEntries.some((e) => sortableIdFor(e) === pendingRemovalId)) {
      setPendingRemovalId(null);
    }
  }, [filteredEntries, pendingRemovalId]);

  // ── FLIP layout animation for the grid ────────────────────────────
  // When cards change layout position between renders (entry moved into a
  // collection, deleted, reordered), slide them from their previous spot
  // instead of teleporting. Positions use offsetLeft/Top, which ignore both
  // scrolling and dnd-kit's live drag transforms. The render that ends a drag
  // is skipped so optimistic reorders don't double-animate.
  const flipPositionsRef = useRef<Map<string, { x: number; y: number; w: number; h: number }>>(new Map());
  const wasDraggingRef = useRef(false);
  // Cover resizes are animated by CSS width transitions on the cards themselves;
  // FLIP sits those renders out (it would fight the transition).
  const prevCoverSizeRef = useRef(coverSize);
  const prevNavKeyRef = useRef(navKey);
  // List identity comes from the FULL entry list, not the mounted cards: the
  // window mounts and unmounts cards as you scroll, and that must never
  // read as "the list changed" (it would animate every card that scrolled
  // in as a newcomer).
  const flipListKeys = useMemo(() => filteredEntries.map((e) => String(sortableIdFor(e))), [filteredEntries]);
  const prevFlipListKeysRef = useRef<string[]>([]);

  useLayoutEffect(() => {
    const grid = gridRef.current;
    const dragging = dragId != null;
    const justDropped = wasDraggingRef.current && !dragging;
    wasDraggingRef.current = dragging;
    const resized = prevCoverSizeRef.current !== coverSize;
    prevCoverSizeRef.current = coverSize;
    const navigated = prevNavKeyRef.current !== navKey;
    prevNavKeyRef.current = navKey;
    if (!grid) {
      // No grid mounted (spinner, detail page, a non-grid view): forget the
      // baseline, so the next grid to appear populates without animating —
      // its cards have no prior positions to move from and no prior list to
      // be new against.
      flipPositionsRef.current = new Map();
      prevFlipListKeysRef.current = [];
      return;
    }
    // Query by [data-flip-id] rather than direct children: ArtistsGrid nests its
    // cards under letter-section wrappers, and direct-children scanning finds
    // zero cards there. For flat grids this matches grid.children exactly.
    const children = Array.from(grid.querySelectorAll<HTMLElement>("[data-flip-id]"));

    // ── List-change FLIP (drops, deletes, reorders): layout positions ──
    const prev = flipPositionsRef.current;
    const next = new Map<string, { x: number; y: number; w: number; h: number }>();
    for (const child of children) {
      const key = child.dataset.flipId;
      if (!key) continue;
      next.set(key, { x: child.offsetLeft, y: child.offsetTop, w: child.offsetWidth, h: child.offsetHeight });
    }

    // Only animate when the list composition/order actually changed. Positions can
    // also drift between renders without any list change (cover images finish
    // loading and grow their cards, window resizes, the window's padding
    // re-estimating a row) — the baseline is stale then, and animating
    // against it makes cards jump on otherwise-benign re-renders.
    const prevKeys = prevFlipListKeysRef.current;
    prevFlipListKeysRef.current = flipListKeys;
    const listChanged =
      prevKeys.length !== flipListKeys.length || flipListKeys.some((k, i) => prevKeys[i] !== k);
    const prevKeySet = new Set(prevKeys);
    // Artists view: sort-mode switches snap instantly (People-page behavior) —
    // no FLIP choreography, just the new order.
    if (!dragging && !justDropped && !resized && !navigated && listChanged && !isArtistsView) {
      // Animate only movers whose old OR new box crosses the viewport (plus a
      // margin). A full re-sort moves nearly every card; the offscreen ones can
      // land instantly — animating them wastes compositor work and drags cards
      // through the viewport, forcing paints mid-animation. This is what
      // keeps big-grid sort switches smooth.
      const sc = scrollContainerRef.current;
      const viewTop = (sc?.scrollTop ?? 0) - 200;
      const viewBottom = (sc?.scrollTop ?? 0) + (sc?.clientHeight ?? window.innerHeight) + 200;
      const inView = (r: { y: number; h: number }) => r.y + r.h > viewTop && r.y < viewBottom;
      // Counts only cards that actually move, so the stagger cascades across
      // the movers rather than indexing the whole grid.
      let animated = 0;
      for (const child of children) {
        const key = child.dataset.flipId;
        if (!key) continue;
        const old = prev.get(key);
        if (!old) continue;
        const now = next.get(key)!;
        const dx = old.x - now.x;
        const dy = old.y - now.y;
        if ((dx !== 0 || dy !== 0) && (inView(old) || inView(now))) {
          child.animate(
            [
              { transform: `translate(${dx}px, ${dy}px)` },
              { transform: "translate(0px, 0px)" },
            ],
            {
              duration: 280,
              easing: "cubic-bezier(0.2, 0, 0, 1)",
              // Stagger for a choreographed cascade; fill backwards holds the
              // starting keyframe while a card waits its turn.
              delay: Math.min(animated * 8, 160),
              fill: "backwards",
            },
          );
          animated++;
        }
      }
      // Brand-new cards (not in the previous LIST — a card that merely
      // scrolled into the window isn't new) fall into place: a brief
      // slide-down + fade so an added collection reads as "dropping in"
      // while the existing cards shift past it. Gated on a non-empty prior
      // list so the initial populate of a view doesn't animate every card.
      if (prevKeys.length > 0) {
        for (const child of children) {
          const key = child.dataset.flipId;
          if (!key || prevKeySet.has(key)) continue; // movers handled above; only new cards here
          child.animate(
            [
              { transform: "translateY(-12px) scale(0.96)", opacity: 0 },
              { transform: "translateY(0px) scale(1)", opacity: 1 },
            ],
            { duration: 280, easing: "cubic-bezier(0.2, 0, 0, 1)", fill: "backwards" },
          );
        }
      }
    }
    flipPositionsRef.current = next;
  });

  // Creating a collection scrolls it into view if it sorted below the fold, so
  // there's feedback (and the fall-in animation is seen) instead of it silently
  // appearing off-screen. We stash the new id, then scroll once the refreshed
  // grid actually contains the card.
  const [pendingNewCollectionId, setPendingNewCollectionId] = useState<number | null>(null);
  const handleCreateCollection = useCallback(async (name: string) => {
    const id = await onCreateCollection(name);
    if (id != null) setPendingNewCollectionId(id);
  }, [onCreateCollection]);
  useEffect(() => {
    if (pendingNewCollectionId == null) return;
    const idx = filteredEntries.findIndex((e) => e.id === pendingNewCollectionId);
    if (idx < 0) return;
    setPendingNewCollectionId(null);
    const container = scrollContainerRef.current;
    const el = gridRef.current?.querySelector<HTMLElement>(
      `[data-flip-id="${window.CSS.escape(String(pendingNewCollectionId))}"]`,
    );
    if (!container) return;
    if (!el) {
      // Below the window: bring its row to the middle of the viewport.
      scrollToIndex(idx, container.clientHeight / 2);
      return;
    }
    // Only scroll when it's not already fully in view — no jolt when the new
    // collection sorts into the visible region.
    const elRect = el.getBoundingClientRect();
    const cRect = container.getBoundingClientRect();
    if (elRect.top < cRect.top || elRect.bottom > cRect.bottom) {
      el.scrollIntoView({ behavior: "smooth", block: "center" });
    }
  }, [pendingNewCollectionId, filteredEntries, scrollContainerRef, scrollToIndex]);

  const handleDragEnd = useCallback(
    async (event: DragEndEvent) => {
      setDragId(null);
      const { active, over } = event;
      if (!over || active.id === over.id) return;
      const overId = String(over.id);

      // Resolve the active card back to the underlying entry so we know whether
      // it's a library media_entry, a playlist link, or a nested playlist_collection.
      const activeEntry = filteredEntries.find((e) => sortableIdFor(e) === active.id);
      if (!activeEntry) return;

      const inPlaylist = activeView?.kind === "playlist-detail";

      // ── Playlist moves ────────────────────────────────────────────
      if (inPlaylist && activeView.kind === "playlist-detail") {
        // Dropping onto a nested playlist_collection card.
        if (overId.startsWith("pc-drop-")) {
          const targetPcId = Number(overId.slice("pc-drop-".length));
          if (activeEntry.entry_type === "playlist_collection" && activeEntry.id === targetPcId) return;
          beginAbsorb(over, active.id);
          try {
            if (activeEntry.link_id != null) {
              await invoke("move_media_link", {
                linkId: activeEntry.link_id,
                parentPlaylistId: null,
                parentCollectionId: targetPcId,
              });
            } else if (activeEntry.entry_type === "playlist_collection") {
              await invoke("move_playlist_collection", {
                collectionId: activeEntry.id,
                parentPlaylistId: null,
                parentCollectionId: targetPcId,
              });
            } else {
              return;
            }
            if (selectedLibrary) onPlaylistChanged(selectedLibrary.id);
          } catch (e) {
            toast.error(String(e));
          }
          return;
        }

        // Dropping onto the move-up zone — re-parent to whatever is one level above us.
        if (overId === "move-up-zone" && activeView.collectionId !== null) {
          // The parent of the current nested collection: find its row in the DB via
          // the second-to-last view-carrying breadcrumb. That breadcrumb's view is
          // either the root playlist (collectionId === null) or another collection.
          const parentCrumb = breadcrumbs[breadcrumbs.length - 2];
          const parentView = parentCrumb?.view;
          let parentPlaylistId: number | null = null;
          let parentCollectionId: number | null = null;
          if (parentView && parentView.kind === "playlist-detail") {
            if (parentView.collectionId === null) {
              parentPlaylistId = parentView.playlistId;
            } else {
              parentCollectionId = parentView.collectionId;
            }
          } else {
            // No clean parent breadcrumb — fall back to the root of the current playlist.
            parentPlaylistId = activeView.playlistId;
          }
          beginAbsorb(over, active.id);
          try {
            if (activeEntry.link_id != null) {
              await invoke("move_media_link", {
                linkId: activeEntry.link_id,
                parentPlaylistId,
                parentCollectionId,
              });
            } else if (activeEntry.entry_type === "playlist_collection") {
              await invoke("move_playlist_collection", {
                collectionId: activeEntry.id,
                parentPlaylistId,
                parentCollectionId,
              });
            } else {
              return;
            }
            if (selectedLibrary) onPlaylistChanged(selectedLibrary.id);
          } catch (e) {
            toast.error(String(e));
          }
          return;
        }

        // In-level sortable reorder inside a playlist. over.id is another item's
        // sortable id ("link-N" or "pc-N"); onSortOrderChange routes to
        // update_playlist_sort_order in App.tsx because activeView is playlist-detail.
        if (sortMode !== "custom") return;
        const oldIndex = filteredEntries.findIndex((e) => sortableIdFor(e) === active.id);
        const newIndex = filteredEntries.findIndex((e) => sortableIdFor(e) === over.id);
        if (oldIndex === -1 || newIndex === -1) return;
        const reordered = [...filteredEntries];
        const [moved] = reordered.splice(oldIndex, 1);
        reordered.splice(newIndex, 0, moved);
        onSortOrderChange(reordered);
        return;
      }

      // ── Library moves (unchanged) ─────────────────────────────────
      const entryId = Number(active.id);
      if (overId === "move-up-zone") {
        const currentParentId = breadcrumbs[breadcrumbs.length - 1]?.id ?? null;
        const grandparentId = breadcrumbs.length >= 3 ? breadcrumbs[breadcrumbs.length - 2].id : null;
        beginAbsorb(over, active.id);
        await onMoveEntry(entryId, grandparentId, currentParentId);
      } else if (overId.startsWith("collection-")) {
        const targetId = Number(overId.replace("collection-", ""));
        if (targetId !== entryId) {
          beginAbsorb(over, active.id);
          // Pin the scroll to the collection we just dropped onto: record where its
          // card sits in the viewport now, so the post-move reload can keep it there
          // instead of snapping back to the (possibly far-away) source row.
          const container = scrollContainerRef.current;
          const targetEl = gridRef.current?.querySelector<HTMLElement>(`[data-flip-id="${window.CSS.escape(String(targetId))}"]`);
          const anchor = container && targetEl
            ? { id: targetId, viewportTop: targetEl.getBoundingClientRect().top - container.getBoundingClientRect().top }
            : undefined;
          await onMoveEntry(entryId, targetId, null, anchor);
        }
      } else {
        // Sortable reorder (over.id is the numeric entry id from useSortable)
        if (sortMode !== "custom") return;
        const targetId = over.id as number;
        const oldIndex = filteredEntries.findIndex((e) => e.id === entryId);
        const newIndex = filteredEntries.findIndex((e) => e.id === targetId);
        if (oldIndex === -1 || newIndex === -1) return;
        const reordered = [...filteredEntries];
        const [moved] = reordered.splice(oldIndex, 1);
        reordered.splice(newIndex, 0, moved);
        onSortOrderChange(reordered);
      }
    },
    [breadcrumbs, onMoveEntry, sortMode, filteredEntries, onSortOrderChange, activeView, selectedLibrary, onPlaylistChanged, beginAbsorb]
  );

  const dragEntry = dragId != null
    ? filteredEntries.find((e) => sortableIdFor(e) === dragId) ?? null
    : null;

  // A playlist's contents render as a LIST — the order is the point: a
  // music playlist's tracks (a cover grid of near-identical album art reads
  // terribly), a video playlist's movies and episodes. Everything else keeps
  // the grid. The same DndContext/SortableContext drives both — only the
  // strategy and the rendered children change.
  const isPlaylistList = activeView?.kind === "playlist-detail";
  const isMusicPlaylist = isPlaylistList && selectedLibrary?.format === "music";

  // Default drops animate the overlay back to the source card. When the drop
  // went into a container (collection / move-up zone), fly into the target and
  // shrink away instead.
  const dropAnimation: DropAnimation = useMemo(
    () => ({
      duration: 280,
      easing: "cubic-bezier(0.2, 0, 0, 1)",
      keyframes({ dragOverlay, transform }) {
        const absorb = absorbTargetRef.current;
        absorbTargetRef.current = null;
        if (absorb && dragOverlay.rect) {
          const r = dragOverlay.rect;
          const dx = absorb.x - (r.left + r.width / 2);
          const dy = absorb.y - (r.top + r.height / 2);
          return [
            {
              transform: `translate3d(${transform.initial.x}px, ${transform.initial.y}px, 0) scale(1)`,
              opacity: "1",
            },
            {
              transform: `translate3d(${transform.initial.x + dx}px, ${transform.initial.y + dy}px, 0) scale(0.15)`,
              opacity: "0",
            },
          ];
        }
        return [
          { transform: CSS.Transform.toString(transform.initial) ?? "translate3d(0, 0, 0)" },
          { transform: CSS.Transform.toString(transform.final) ?? "translate3d(0, 0, 0)" },
        ];
      },
      sideEffects: defaultDropAnimationSideEffects({
        styles: { active: { opacity: "0" } },
      }),
    }),
    [],
  );

  // Prefer collection/move-up droppables (pointerWithin), fall back to closestCenter for sort
  const collisionDetection: CollisionDetection = useCallback((args) => {
    const pointerCollisions = pointerWithin(args);
    // Filter for our special droppables (collection-* and move-up-zone)
    const specialCollisions = pointerCollisions.filter((c) => {
      const id = String(c.id);
      return (
        id === "move-up-zone" ||
        id.startsWith("collection-") ||
        id.startsWith("pc-drop-")
      );
    });
    if (specialCollisions.length > 0) return specialCollisions;
    return closestCenter(args);
  }, []);

  // Show the move-up droppable whenever dragging something up one level is meaningful.
  // Library-root nests via collection breadcrumbs (breadcrumbs.length > 1).
  // Playlist-detail is "inside" only when the active view points at a nested
  // playlist_collection — at the playlist root there's nothing above us.
  const isInsideCollection =
    activeView?.kind === "playlist-detail"
      ? activeView.collectionId !== null
      : breadcrumbs.length > 1;

  // Drag only where a drop or reorder can land: custom-sort reorders,
  // playlists (links move between collections), and a video library's root
  // grid (cards drop into collections / the move-up zone). Everything else
  // — the Albums page above all — renders static cards and no drag context
  // at all.
  // (A server library has no collections to drop into.)
  // Never under the liked-only filter: a drop saves the order of what's on
  // show, which would lose the place of everything it hides.
  const dragEnabled =
    !likedOnly &&
    (sortMode === "custom" ||
      activeView?.kind === "playlist-detail" ||
      (activeView?.kind === "library-root" && selectedLibrary?.format === "video" && !serverLibrary));
  const Card = dragEnabled ? SortableCoverCard : CoverCard;

  // Which card a right-click landed on, for the shared grid menu. Captured
  // on the way down so it's known before the menu opens. Music playlists
  // are a track list with its own row menus — nothing to capture there.
  const entryBySortableId = useMemo(
    () => new Map(filteredEntries.map((e) => [String(sortableIdFor(e)), e] as const)),
    [filteredEntries],
  );
  const cardSelectMode = (entry: MediaEntry) =>
    !!albumSelect &&
    entry.entry_type === "album" &&
    entry.link_id == null &&
    selectedLibrary?.id === albumSelect.libraryId;
  const cardSelected = (entry: MediaEntry) => !!albumSelect?.picked.some((p) => p.id === entry.id);
  // One card of the windowed grid. A callback so the grid can render its
  // slice without this page rendering: the deps are everything a card
  // shows, and a change to any of them re-renders the grid through a new
  // callback, as before.
  const renderCard = useCallback(
    (entry: MediaEntry) => (
      <Card
        key={sortableIdFor(entry)}
        sortableId={sortableIdFor(entry)}
        entry={entry}
        size={coverSize}
        onNavigate={onNavigate}
        onRename={onRenameEntry}
        isRenaming={renamingId != null && renamingId === sortableIdFor(entry)}
        onRenameEnd={endRename}
        watchOverride={watchOverrides.get(entry.id) ?? null}
        selectMode={cardSelectMode(entry)}
        selected={cardSelected(entry)}
        onToggleSelect={toggleAlbumSelect}
        deletingId={deletingId}
        getCoverUrl={getCoverUrl}
        getCoverAspect={getCoverAspect}
        isDragActive={dragId != null}
        pendingRemoval={pendingRemovalId != null && pendingRemovalId === sortableIdFor(entry)}
        held={heldAlbumIds.has(entry.id)}
        sortMode={sortMode}
        mbState={showMbDots ? entry.mb_state ?? null : null}
        shapeHint={hintByAlbum.get(entry.id) ?? null}
        onShapeHint={openHintReview}
      />
    ),
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [
      Card, coverSize, onNavigate, onRenameEntry, renamingId, endRename, watchOverrides,
      albumSelect, selectedLibrary, toggleAlbumSelect, deletingId, getCoverUrl, getCoverAspect,
      dragId, pendingRemovalId, heldAlbumIds, sortMode, showMbDots, hintByAlbum, openHintReview,
    ],
  );
  const captureMenuTarget = (e: ReactMouseEvent) => {
    if (isPlaylistList) return;
    const el = (e.target as Element).closest?.("[data-flip-id]") as HTMLElement | null;
    const entry = el?.dataset.flipId != null ? entryBySortableId.get(el.dataset.flipId) ?? null : null;
    // File-manager behavior: right-clicking an UNSELECTED card while
    // selecting adds it first, so the menu can't act on a set that
    // excludes what the pointer is on.
    if (entry && cardSelectMode(entry) && !cardSelected(entry)) toggleAlbumSelect(entry);
    setMenuEntry(entry);
  };

  // The per-card items of the shared menu (selection mode is handled by
  // the caller — it acts on the selection, not the card).
  const cardMenuItems = (entry: MediaEntry) => {
    const inPlaylist = activeView?.kind === "playlist-detail";
    if (entry.entry_type === "playlist_collection") {
      return (
        <>
          {inPlaylist && (
            <ContextMenuItem onClick={() => setRenameCollectionFor(entry)}>
              <Pencil size={14} />
              Rename
            </ContextMenuItem>
          )}
          {/* One cover per collection, like a playlist: adding replaces
              it; it goes with the collection. */}
          <ContextMenuItem onClick={() => onAddCover(entry.id, { playlistCollection: true })}>
            <ImageIcon size={14} />
            {entry.covers.length > 0 ? "Change cover" : "Add cover"}
          </ContextMenuItem>
          {inPlaylist && (
            <ContextMenuItem
              onClick={() => {
                // Empty groups delete straight away; ones with content confirm first.
                if (entry.child_count === 0) {
                  void deletePlaylistCollection(entry.id);
                } else {
                  setDeletePlaylistCollectionTarget(entry);
                }
              }}
              className="text-destructive focus:text-destructive"
            >
              <Trash2 size={14} />
              Delete collection
            </ContextMenuItem>
          )}
        </>
      );
    }
    const isVideoItem = entry.entry_type === "movie" || entry.entry_type === "show";
    const watchOverride = watchOverrides.get(entry.id) ?? null;
    // In-progress counts as unwatched for the menu pivot (offer Mark watched),
    // but only the explicit no-progress flag ever badges.
    const offerMarkWatched = watchOverride
      ? watchOverride === "unwatched"
      : entry.unwatched || entry.has_progress;
    return (
      <>
        {entry.link_id == null && !serverLibrary && (
          <ContextMenuItem onClick={() => setRenamingId(sortableIdFor(entry))}>
            <Pencil size={14} />
            Rename
          </ContextMenuItem>
        )}
        {/* One covers menu — add (local/remote), set, and delete live in
            the dialog. For a playlist link the dialog works the same
            pool but sets the link's own pick (see openCoversMenu). */}
        <CoversMenuItem onOpen={() => openCoversMenu(entry)} />
        {/* A show goes into a playlist as its episodes. */}
        {selectedLibrary && playlistsOffered && entry.link_id == null && isVideoItem && (
          <ContextMenuItem onClick={() => setAddToPlaylistFor(entry)}>
            <ListPlus size={14} />
            Add to playlist
          </ContextMenuItem>
        )}
        {selectedLibrary?.format === "music" && onEnqueueMusic && entry.link_id == null && entry.entry_type === "album" && (
          <>
            <ContextMenuItem onClick={() => void enqueueAlbum(entry, "next")}>
              <ListStart size={14} />
              Play next
            </ContextMenuItem>
            <ContextMenuItem onClick={() => void enqueueAlbum(entry, "last")}>
              <ListEnd size={14} />
              Add to queue
            </ContextMenuItem>
          </>
        )}
        {selectedLibrary?.format === "music" && !serverLibrary && entry.link_id == null && entry.entry_type === "album" && (
          <ContextMenuItem onClick={() => startAlbumSelect(entry)}>
            <ListChecks size={14} />
            Select
          </ContextMenuItem>
        )}
        {activeView?.kind === "person-detail" && activeView.role === "actor" && isVideoItem && !serverLibrary && (
          <ContextMenuItem
            onClick={() =>
              setCharacterEdit({
                personId: activeView.personId,
                personName: activeView.personName,
                target: { entryId: entry.id, entryType: entry.entry_type as "movie" | "show", title: entry.title },
              })
            }
          >
            <UserIcon size={14} />
            Edit character name
          </ContextMenuItem>
        )}
        {isVideoItem && (
          // Watched is the default; flagged-unwatched and in-progress
          // items offer Mark watched. Shows flip every episode at once.
          <ContextMenuItem
            onClick={async () => {
              try {
                if (entry.entry_type === "show") {
                  await invoke("mark_show_watched", { showId: entry.id, watched: offerMarkWatched });
                } else {
                  await invoke("mark_watched", { kind: "movie", id: entry.id, watched: offerMarkWatched });
                }
                setWatchOverrides((m) => new Map(m).set(entry.id, offerMarkWatched ? "watched" : "unwatched"));
              } catch (e) {
                toast.error(String(e));
              }
            }}
          >
            {offerMarkWatched ? <Eye size={14} /> : <EyeOff size={14} />}
            {offerMarkWatched ? "Mark watched" : "Mark unwatched"}
          </ContextMenuItem>
        )}
        {inPlaylist && entry.link_id != null && (
          <ContextMenuItem
            onClick={async () => {
              try {
                await invoke("remove_media_link", { linkId: entry.link_id });
                if (selectedLibrary) onPlaylistChanged(selectedLibrary.id);
              } catch (err) {
                toast.error(String(err));
              }
            }}
            className="text-destructive focus:text-destructive"
          >
            <Trash2 size={14} />
            Remove from playlist
          </ContextMenuItem>
        )}
        {/* Only collections are deletable — movies/shows mirror the filesystem
            and leave the library via rescan. */}
        {entry.link_id == null && entry.entry_type === "collection" && (
          <ContextMenuItem
            onClick={() => {
              // Empty collections delete immediately; non-empty ones confirm
              // (their items move back to the parent, nothing touches disk).
              if (entry.child_count === 0) {
                void handleDelete(entry.id);
              } else {
                setDeleteTarget(entry);
              }
            }}
            className="text-destructive focus:text-destructive"
          >
            <Trash2 size={14} />
            Delete collection
          </ContextMenuItem>
        )}
      </>
    );
  };

  // The drag context only exists on grids that can drag (see dragEnabled).
  const withDnd = (body: ReactNode) =>
    dragEnabled ? (
      <DndContext
        sensors={sensors}
        collisionDetection={collisionDetection}
        onDragStart={handleDragStart}
        onDragEnd={handleDragEnd}
        onDragCancel={() => setDragId(null)}
      >
        {isInsideCollection && <MoveUpDropZone isActive={dragId != null} />}
        <SortableContext
          items={filteredEntries.map(sortableIdFor)}
          strategy={isPlaylistList ? verticalListSortingStrategy : rectSortingStrategy}
        >
          {body}
        </SortableContext>
        <DragOverlay dropAnimation={dropAnimation}>
          {dragEntry &&
            (isPlaylistList ? (
              <div className="rounded-md border bg-background px-3 py-1.5 text-sm shadow-lg">
                {dragEntry.title}
              </div>
            ) : (
              <DragOverlayCard entry={dragEntry} size={coverSize} getCoverUrl={getCoverUrl} />
            ))}
        </DragOverlay>
      </DndContext>
    ) : (
      body
    );

  // No breadcrumb bar (removed 2026-09-20). The `breadcrumbs` path still
  // drives navigation state — parent ids for drill-ins, view keys, history
  // snapshots — it just isn't displayed.

  // The bar on the pages that add nothing of their own to it. A video
  // library's pages that have none yet still go without.
  const musicBar =
    selectedLibrary?.format === "music" ? (
      <TopBar>
        <LikedOnlyButton libraryId={selectedLibrary.id} />
      </TopBar>
    ) : null;

  if (activeView?.kind === "search" && selectedLibrary?.format === "video") {
    const libraryId = activeView.libraryId;
    return (
      <main className="flex flex-1 flex-col overflow-hidden bg-background">
        <VideoSearchPage
          key={libraryId}
          libraryId={libraryId}
          query={search}
          onQueryChange={onSearchChange}
          section={activeView.section ?? null}
          onSectionChange={onSearchSectionChange}
          loadEntries={loadSearchEntries}
          loadPeople={loadSearchPeople}
          genres={libraryGenres}
          playlists={libraryPlaylists}
          scrollRef={scrollContainerRef}
          getCoverUrl={getCoverUrl}
          onOpenEntry={onNavigate}
          onOpenPerson={onNavigateToPerson}
          onOpenGenre={(genre) => onSelectGenre(libraryId, genre)}
          onOpenPlaylist={onNavigateToPlaylist}
          onPlayEpisode={(args) => onPlayEpisode?.(args)}
          onPlaylistsChanged={playlistsOffered ? () => onPlaylistChanged(libraryId) : undefined}
        />
      </main>
    );
  }

  if (activeView?.kind === "search") {
    const libraryId = activeView.libraryId;
    return (
      <main className="flex flex-1 flex-col overflow-hidden bg-background">
        {musicBar}
        <SearchPage
          key={libraryId}
          libraryId={libraryId}
          query={search}
          onQueryChange={onSearchChange}
          section={activeView.section ?? null}
          onSectionChange={onSearchSectionChange}
          loadEntries={loadSearchEntries}
          genres={libraryGenres}
          playlists={libraryPlaylists}
          scrollRef={scrollContainerRef}
          getCoverUrl={getCoverUrl}
          onOpenEntry={(kind, id, title, entry) => onNavigate(entry ?? musicEntryStub(kind, id, title))}
          onOpenGenre={(genre) => onSelectGenre(libraryId, genre)}
          onOpenPlaylist={onNavigateToPlaylist}
          onPlayQueue={(items, startIndex) => onPlayMusicQueue?.(items, startIndex)}
          currentTrackId={musicCurrentTrackId ?? null}
          playing={musicPlaying ?? false}
          onEnqueue={onEnqueueMusic}
          onPlaylistsChanged={() => onPlaylistChanged(libraryId)}
        />
      </main>
    );
  }

  if (activeView?.kind === "people-list" || activeView?.kind === "people-all") {
    const role: PersonRole = activeView.kind === "people-all" ? "all" : activeView.role;
    return (
      <main className="flex flex-1 flex-col overflow-hidden bg-background">
        {loading && (
          <div className="flex flex-1 items-center justify-center">
            <Spinner className="size-6" />
          </div>
        )}
        {!loading && people && people.length === 0 && (
          <p className="p-4 text-sm text-muted-foreground">No people found.</p>
        )}
        {!loading && people && people.length > 0 && (
          <PeoplePage
            // Keyed per view: the mode is per-page state and must not bleed
            // between e.g. Actors and Composers when React reuses the instance.
            key={viewCacheKey(activeView)}
            people={people}
            libraryId={activeView.libraryId}
            role={role}
            initialMode={peopleMode}
            onModeChange={onPeopleModeChange}
            onSelectPerson={(p) => onNavigateToPerson(p, role)}
            onToggleFavorite={onTogglePersonFavorite}
            scrollContainerRef={scrollContainerRef}
          />
        )}
      </main>
    );
  }

  if (activeView?.kind === "genres") {
    const genresShown = likedOnly ? likedScope?.genres ?? null : genres;
    // Intentionally basic — placement first, we'll iterate on the look.
    return (
      <main className="flex flex-1 flex-col overflow-hidden bg-background">
        {musicBar}
        {loading && (
          <div className="flex flex-1 items-center justify-center">
            <Spinner className="size-6" />
          </div>
        )}
        {!loading && genresShown && genresShown.length === 0 && (
          <p className="p-4 text-sm text-muted-foreground">
            {likedOnly ? "Nothing liked here" : "No genres found."}
          </p>
        )}
        {!loading && genresShown && genresShown.length > 0 && (
          <div ref={scrollContainerRef} className="flex flex-wrap content-start gap-2 overflow-y-auto p-4">
            {genresShown.map((g) => (
              <button
                key={g.name}
                onClick={() => onSelectGenre(activeView.libraryId, g.name)}
                className="flex items-center gap-2 rounded-md border bg-card px-3 py-2 text-sm transition-colors hover:bg-accent hover:text-accent-foreground"
              >
                <span>{g.name}</span>
                <span className="text-xs text-muted-foreground">{g.count}</span>
              </button>
            ))}
          </div>
        )}
      </main>
    );
  }

  // The combine dialog and Match as one release: the Albums grid's (a
  // hand-made selection) and the suggestions page's (a suggestion's group).
  // Always mounted on both (a closed selection is an empty, non-configuring
  // one) so the shell can play its exit when the combine lands and the
  // selection clears. Match as one release opens on its own, or over the
  // combine dialog, which is back when it is cancelled.
  const combineDialogs = (
    <>
      <CombineSelectedDialog
        selection={albumSelect ?? EMPTY_ALBUM_SELECTION}
        onKeeper={(id) => setAlbumSelect((s) => (s ? { ...s, keeperId: id } : s))}
        onMode={(mode) => setAlbumSelect((s) => (s ? { ...s, mode } : s))}
        // Cancelling a combine that a shape hint opened drops the whole
        // selection (nothing was picked by hand); a hand-made selection
        // keeps its picks and returns to the grid's selection mode.
        onOpenChange={(o) =>
          setAlbumSelect((s) =>
            s ? (o ? { ...s, configuring: true } : s.hintReason != null ? null : { ...s, configuring: false }) : s,
          )
        }
        onMatchRelease={() => setReleaseMatchOpen(true)}
        onConfirm={(targetReleaseFolder, title, discs, albumArtist, discStarts) =>
          void combineSelected(targetReleaseFolder, title, discs, albumArtist, discStarts)
        }
      />
      <ReleaseMatchDialog
        open={releaseMatchOpen && !!albumSelect}
        libraryId={albumSelect?.libraryId ?? null}
        picked={albumSelect?.picked ?? []}
        onOpenChange={(o) => {
          if (o) return;
          setReleaseMatchOpen(false);
          // Opened from a suggestion's card: nothing was picked by hand.
          setAlbumSelect((s) => (s && s.hintReason != null && !s.configuring ? null : s));
        }}
        onDone={() => {
          // The job is queued; music-job-done refreshes the grid when it
          // lands, so there's nothing to refresh yet.
          setReleaseMatchOpen(false);
          setAlbumSelect(null);
        }}
      />
    </>
  );

  if (activeView?.kind === "combines") {
    const libraryId = activeView.libraryId;
    return (
      <main className="flex flex-1 flex-col overflow-hidden bg-background">
        {/* p-4 matches the generic detail container the album/collection
            pages render in, so this page sits identically in the frame. */}
        <div ref={scrollContainerRef} className="relative flex min-h-0 flex-1 flex-col overflow-y-auto p-4">
          <ShapeHintsPage
            libraryId={libraryId}
            focus={combinesFocus ?? null}
            onCombine={(hint) => openHint(hint, "combine")}
            onMatchRelease={(hint) => openHint(hint, "release")}
            // A dismiss / restore / recompute changes what the Albums grid's
            // payload carries — the same refresh a metadata change gets.
            onChanged={() => onMetadataChanged?.(libraryId)}
            // A server library: albums linked as releases become one album
            // at its next refresh from the server (the scan view takes the
            // library's page meanwhile).
            onRefreshLibrary={(id) =>
              window.dispatchEvent(new CustomEvent("waverunner:open-rescan", { detail: { libraryId: id } }))
            }
            onOpenAlbum={(id, title) => onOpenMusicAlbum?.(id, title)}
            onOpenArtist={(id, name) => onOpenMusicArtist?.(id, name)}
          />
        </div>
        {combineDialogs}
      </main>
    );
  }

  if (activeView?.kind === "music-issues") {
    return (
      <main className="flex flex-1 flex-col overflow-hidden bg-background">
        {/* relative: the page's loading spinner centers absolutely over this box */}
        <div ref={scrollContainerRef} className="relative flex min-h-0 flex-1 flex-col overflow-y-auto">
          <MusicIssuesPage libraryId={activeView.libraryId} />
        </div>
      </main>
    );
  }

  if (activeView?.kind === "metadata") {
    // The center scrolls its own pane; the ref'd wrapper only keeps the
    // scroll save/restore plumbing pointed somewhere (it never scrolls).
    return (
      <main className="flex flex-1 flex-col overflow-hidden bg-background">
        <div ref={scrollContainerRef} className="relative flex min-h-0 flex-1 flex-col overflow-hidden">
          <MetadataPage
            libraryId={activeView.libraryId}
            library={selectedLibrary}
            focus={metadataFocus ?? null}
            onChanged={() => onMetadataChanged?.(activeView.libraryId)}
            onOpenAlbum={(albumId, title, releaseId, trackId) =>
              onOpenMusicAlbumFromMetadata?.(albumId, title, releaseId, trackId)
            }
            onOpenArtist={(artistId, name) => onOpenMusicArtist?.(artistId, name)}
            onOpenCombines={() => onOpenCombines?.(activeView.libraryId)}
          />
        </div>
      </main>
    );
  }

  if (activeView?.kind === "home") {
    return (
      <main className="flex flex-1 flex-col overflow-hidden bg-background">
        <div ref={scrollContainerRef} className="relative flex min-h-0 flex-1 flex-col overflow-y-auto">
          <HomePage
            getCoverUrl={getCoverUrl}
            onPlayFile={onPlayFile}
            onPlayEpisode={(args) => onPlayEpisode?.(args)}
            onOpenLibraryEntry={onOpenLibraryEntry}
            onOpenLibraryTrack={onOpenLibraryTrack}
            hasLibraries={hasLibraries}
          />
        </div>
      </main>
    );
  }

  if (activeView?.kind === "tracks") {
    return (
      <main className="flex flex-1 flex-col overflow-hidden bg-background">
        {musicBar}
        {/* relative: the page's loading spinner centers absolutely over this box.
            scrollbar-gutter: the bar's lane stays reserved, so the rows don't
            shift sideways when a search makes the bar come and go. */}
        <div ref={scrollContainerRef} className="relative flex min-h-0 flex-1 flex-col overflow-y-auto [scrollbar-gutter:stable]">
          <TracksPage
            libraryId={activeView.libraryId}
            onPlayQueue={(items, startIndex) => onPlayMusicQueue?.(items, startIndex)}
            currentTrackId={musicCurrentTrackId ?? null}
            playing={musicPlaying ?? false}
            onPlaylistsChanged={() => onPlaylistChanged(activeView.libraryId)}
            onEnqueue={onEnqueueMusic}
            getCoverUrl={getCoverUrl}
            focusRequest={musicTracksFocusRequest ?? null}
            onNavigateToArtist={(artistId, artistTitle) => onNavigate({
              id: artistId,
              title: artistTitle,
              year: null,
              end_year: null,
              folder_path: "",
              parent_id: null,
              entry_type: "artist",
              covers: [],
              selected_cover: null,
              child_count: 0,
              season_display: null,
              collection_display: null,
              tmdb_id: null,
              link_id: null,
              interactive: false,
              watched: false,
              watch_progress: null,
              unwatched: false,
              has_progress: false,
            })}
            onNavigateToAlbum={(albumId, albumTitle) => onNavigate({
              id: albumId,
              title: albumTitle,
              year: null,
              end_year: null,
              folder_path: "",
              parent_id: null,
              entry_type: "album",
              covers: [],
              selected_cover: null,
              child_count: 0,
              season_display: null,
              collection_display: null,
              tmdb_id: null,
              link_id: null,
              interactive: false,
              watched: false,
              watch_progress: null,
              unwatched: false,
              has_progress: false,
            })}
          />
        </div>
      </main>
    );
  }

  // A Sounds library's own page: every sound, by category. It fetches for
  // itself like the Tracks page — the library root's entry grid (artists,
  // for music) has nothing to show here.
  if (selectedLibrary?.sounds && activeView?.kind === "library-root" && activeView.libraryId === selectedLibrary.id) {
    return (
      <main className="flex flex-1 flex-col overflow-hidden bg-background">
        {musicBar}
        <div ref={scrollContainerRef} className="relative flex min-h-0 flex-1 flex-col overflow-y-auto [scrollbar-gutter:stable]">
          <SoundsLibraryPage
            libraryId={activeView.libraryId}
            onPlayQueue={(items, startIndex) => onPlayMusicQueue?.(items, startIndex)}
            currentTrackId={musicCurrentTrackId ?? null}
            playing={musicPlaying ?? false}
            onPlaylistsChanged={() => onPlaylistChanged(activeView.libraryId)}
            onEnqueue={onEnqueueMusic}
          />
        </div>
      </main>
    );
  }

  if (activeView?.kind === "loose-tracks") {
    return (
      <main className="flex flex-1 flex-col overflow-hidden bg-background">
        {musicBar}
        {/* relative: the page's loading spinner centers absolutely over this box */}
        {/* p-4 matches the generic detail container the album/collection
            pages render in, so this page sits identically in the frame. */}
        <div ref={scrollContainerRef} className="relative flex min-h-0 flex-1 flex-col overflow-y-auto p-4">
          <LooseTracksPage
            libraryId={activeView.libraryId}
            focusRequest={musicTracksFocusRequest ?? null}
            onPlayQueue={(items, startIndex) => onPlayMusicQueue?.(items, startIndex)}
            currentTrackId={musicCurrentTrackId ?? null}
            playing={musicPlaying ?? false}
            onPlaylistsChanged={() => onPlaylistChanged(activeView.libraryId)}
            onEnqueue={onEnqueueMusic}
            onNavigateToArtist={(artistId, artistTitle) => onNavigate({
              id: artistId,
              title: artistTitle,
              year: null,
              end_year: null,
              folder_path: "",
              parent_id: null,
              entry_type: "artist",
              covers: [],
              selected_cover: null,
              child_count: 0,
              season_display: null,
              collection_display: null,
              tmdb_id: null,
              link_id: null,
              interactive: false,
              watched: false,
              watch_progress: null,
              unwatched: false,
              has_progress: false,
            })}
          />
        </div>
      </main>
    );
  }

  if (activeView?.kind === "playlists") {
    return (
      <PlaylistsView
        libraryId={activeView.libraryId}
        music={selectedLibrary?.format === "music"}
        playlists={playlists}
        loading={loading}
        scrollContainerRef={scrollContainerRef}
        onNavigateToPlaylist={onNavigateToPlaylist}
        onPlaylistChanged={onPlaylistChanged}
        search={search}
        onSearchChange={onSearchChange}
        coverSize={coverSize}
        onCoverSizeChange={onCoverSizeChange}
        sortMode={sortMode}
        onSortModeChange={onSortModeChange}
        presets={presets}
        selectedPresetId={selectedPresetId}
        onChangePreset={onChangePreset}
        onSavePreset={onSavePreset}
        onDeletePreset={onDeletePreset}
      />
    );
  }

  return (
    <main className="flex flex-1 flex-col overflow-hidden bg-background">
      {selectedLibrary && (
        <>
  
          {/* Deferred-work strip: matches awaiting a pass, with its action —
              visible on every page of a music library so queued work is
              never a surprise. */}
          {selectedLibrary.format === "music" && (
            <PendingWorkStrip libraryId={selectedLibrary.id} />
          )}

          {/* Person-detail header */}
          {activeView?.kind === "person-detail" && !selectedEntry && (
            <PersonDetailHeader
              personId={activeView.personId}
              name={activeView.personName}
              imagePath={activeView.personImage}
              role={activeView.role}
              workCount={entries.length}
              onPersonChanged={onEntryChanged}
            />
          )}

          {/* Selection mode takes over the toolbar row: the everyday controls
              step aside for the selection's actions. Existing chrome, so the
              grid keeps its full width and nothing hovers over it. */}
          {!selectedEntry && albumSelect && selectedLibrary?.id === albumSelect.libraryId && (
            <TopBar>
              <LikedOnlyButton libraryId={albumSelect.libraryId} />
              {/* Picking albums that aren't near each other is the whole
                  point (select "Demo Magnetic", find "death", pick "Death
                  Magnetic"). The selection survives filter changes. */}
              <BarSearch
                value={pickFilter}
                onValueChange={(v) => {
                  setPickFilter(v);
                  if (scrollContainerRef.current) scrollContainerRef.current.scrollTop = 0;
                }}
                placeholder="Album or artist"
                className="w-56"
              />
              <p className="ml-auto shrink-0 text-xs font-medium">
                {albumSelect.picked.length} selected
              </p>
              <Button
                size="sm"
                variant="outline"
                className="h-6 gap-1.5 px-2 text-xs"
                disabled={albumSelect.picked.length < 2}
                onClick={() => setAlbumSelect((s) => (s ? { ...s, configuring: true } : s))}
              >
                <Layers size={13} />
                Combine…
              </Button>
              <Button
                size="sm"
                variant="outline"
                className="h-6 gap-1.5 px-2 text-xs"
                disabled={albumSelect.picked.length < 2}
                onClick={() => setReleaseMatchOpen(true)}
              >
                <Disc3 size={13} />
                Match as one release…
              </Button>
              <Button
                size="sm"
                variant="ghost"
                className="h-6 px-2 text-xs"
                onClick={() => setAlbumSelect(null)}
              >
                Done
              </Button>
            </TopBar>
          )}

          {/* An artist's or album's own page. */}
          {selectedEntry && musicBar}

          {/* Filters (a music library's), then sort and size. Hidden on
              person pages — the filmography is a small curated list, always
              alphabetical. */}
          {!selectedEntry && !albumSelect && activeView?.kind !== "person-detail" && <TopBar>
            {selectedLibrary.format === "music" ? (
              <div className="flex flex-1 items-center gap-1.5">
                <LikedOnlyButton libraryId={selectedLibrary.id} />
                {isArtistsView && (
                  <button
                    onClick={() => setHideFeatureOnly(!hideFeatureOnly)}
                    aria-pressed={hideFeatureOnly}
                    className={barToggle(hideFeatureOnly)}
                    title={
                      hideFeatureOnly
                        ? "Showing artists with their own releases or tracks — click to show feature-only artists too"
                        : "Hide artists who only appear as features on other artists' albums"
                    }
                  >
                    <UserMinus size={12} />
                    Hide feature-only
                  </button>
                )}
              </div>
            ) : null}
            <div className="ml-auto flex items-center gap-1.5">
            <DropdownMenu>
              <DropdownMenuTrigger className={BAR_CONTROL}>
                <ArrowUpDown size={12} />
                {(() => {
                  // Sort mode unknown while a fresh view load is in flight —
                  // a neutral placeholder beats flashing the wrong label.
                  if (!sortMode) return "—";
                  if (isArtistsView) {
                    return sortMode === "credits" ? "Most credited"
                      : sortMode === "loved" ? "Most loved"
                      : sortMode === "liked" ? "Most liked"
                      : "Alphabetical";
                  }
                  if (activeView?.kind === "albums") {
                    return sortMode === "date" ? "Oldest first"
                      : sortMode === "date-desc" ? "Newest first"
                      : "Alphabetical";
                  }
                  // When a preset is active the dropdown label shows the preset name — the
                  // underlying sort_mode is still 'custom' but the user's mental model is
                  // "I'm on the Chronological preset".
                  if (selectedPresetId != null) {
                    const p = presets.find((p) => p.id === selectedPresetId);
                    if (p) return p.name;
                  }
                  if (sortMode === "alpha") return "Alphabetical";
                  if (sortMode === "date-desc") return "Newest first";
                  if (sortMode === "date" || sortMode === "year") {
                    // Playlists only have the one date direction — keep its old name.
                    return activeView?.kind === "playlist-detail" ? "Date" : "Oldest first";
                  }
                  return "Custom";
                })()}
              </DropdownMenuTrigger>
              <DropdownMenuContent align="end">
                <DropdownMenuItem onClick={() => onSortModeChange("alpha")}>
                  Alphabetical
                </DropdownMenuItem>
                {isArtistsView && (
                  <>
                    <DropdownMenuItem onClick={() => onSortModeChange("credits")}>
                      Most credited
                    </DropdownMenuItem>
                    <DropdownMenuItem onClick={() => onSortModeChange("liked")}>
                      Most liked
                    </DropdownMenuItem>
                    {/* One heart tier on a server library: nothing is loved. */}
                    {!serverLibrary && (
                      <DropdownMenuItem onClick={() => onSortModeChange("loved")}>
                        Most loved
                      </DropdownMenuItem>
                    )}
                  </>
                )}
                {isArtistsView ? null : activeView?.kind === "albums" ? (
                  // Albums: both date directions, no custom order or
                  // presets — its sort is a settings key, not sort_orders.
                  <>
                    <DropdownMenuItem onClick={() => onSortModeChange("date")}>
                      Oldest first
                    </DropdownMenuItem>
                    <DropdownMenuItem onClick={() => onSortModeChange("date-desc")}>
                      Newest first
                    </DropdownMenuItem>
                  </>
                ) : (
                  <>
                    {activeView?.kind === "playlist-detail" ? (
                      // Playlist sort modes are validated backend-side to the old
                      // single-direction vocabulary; date-desc isn't one of them.
                      <DropdownMenuItem onClick={() => onSortModeChange("date")}>
                        Date
                      </DropdownMenuItem>
                    ) : (
                      <>
                        <DropdownMenuItem onClick={() => onSortModeChange("date")}>
                          Oldest first
                        </DropdownMenuItem>
                        <DropdownMenuItem onClick={() => onSortModeChange("date-desc")}>
                          Newest first
                        </DropdownMenuItem>
                      </>
                    )}
                    {/* Custom order (and presets — saved custom orders) is a
                        playlist-side concept only; library grids sort by rule.
                        (The playlists LIST never renders this toolbar — its own
                        dropdown in PlaylistsPage keeps its custom sort.) */}
                    {activeView?.kind === "playlist-detail" && (
                      <>
                        <DropdownMenuItem onClick={() => { onSortModeChange("custom"); onChangePreset(null); }}>
                          Custom
                        </DropdownMenuItem>
                        {presets.length > 0 && <DropdownMenuSeparator />}
                        {presets.map((p) => (
                          <DropdownMenuItem
                            key={p.id}
                            onClick={() => onChangePreset(p.id)}
                            className="flex items-center justify-between gap-2"
                          >
                            <span className="truncate">{p.name}</span>
                            <button
                              onClick={(e) => {
                                e.stopPropagation();
                                setDeletePresetTarget(p);
                              }}
                              className="text-muted-foreground hover:text-destructive"
                              aria-label={`Delete preset ${p.name}`}
                            >
                              <Trash2 size={12} />
                            </button>
                          </DropdownMenuItem>
                        ))}
                      </>
                    )}
                  </>
                )}
              </DropdownMenuContent>
            </DropdownMenu>
            {/* Save-preset button: visible only in pristine custom sort at a sortable scope
                with items to save. Clicking opens the name dialog. */}
            {activeView?.kind === "playlist-detail"
              // A server playlist's order is the server's one order: there
              // is nowhere to keep a second, saved one.
              && !serverLibrary
              // Nor half an order: the liked-only filter hides the rest.
              && !likedOnly
              && sortMode === "custom"
              && selectedPresetId === null
              && activeView
              && scopeKeyFor(activeView, breadcrumbs[breadcrumbs.length - 1]?.id ?? null) != null
              && filteredEntries.length > 0
              && (
                <button
                  onClick={() => setSavePresetOpen(true)}
                  className="flex h-6 w-6 items-center justify-center rounded-md text-muted-foreground hover:bg-accent hover:text-accent-foreground"
                  title="Save current order as a preset"
                >
                  <Save size={14} />
                </button>
              )
            }
            </div>
            {/* A playlist's page is a list: there are no cards to size. */}
            {!isArtistsView && activeView?.kind !== "playlist-detail" && (
              <div className="flex w-32 items-center gap-2">
                <Slider
                  value={[coverSize]}
                  onValueChange={(v) =>
                    onCoverSizeChange(Array.isArray(v) ? v[0] : v)
                  }
                  min={100}
                  max={400}
                  step={6}
                  className="w-full"
                />
              </div>
            )}
          </TopBar>}
        </>
      )}

      {/* Content. The jump rail floats inside the right edge (the scrollbar keeps
          the page edge); content gets extra right padding so it never sits under it. */}
      <div className="relative flex min-h-0 flex-1">
      <div ref={scrollContainerRef} className={`min-w-0 flex-1 overflow-y-auto overflow-x-hidden p-4 ${scrubberApplies ? "pr-10" : ""}`}>
      {selectedEntry ? (
        selectedEntry.entry_type === "show"
          ? <ShowDetailPage entry={selectedEntry} selectedLibrary={selectedLibrary!} getCoverUrl={getCoverUrl} getFullCoverUrl={getFullCoverUrl} onEntryChanged={onEntryChanged} onTitleChanged={onTitleChanged} onPlayEpisode={onPlayEpisode} onPlayFile={onPlayFile} onNavigateToPerson={onNavigateToPerson} onSelectGenre={onSelectGenre} onAddToPlaylist={playlistsOffered ? setAddToPlaylistFor : undefined} />
        : selectedEntry.entry_type === "artist"
          ? <ArtistDetailPage
              entryId={selectedEntry.id}
              libraryId={selectedLibrary!.id}
              getCoverUrl={getCoverUrl}
              getFullCoverUrl={getFullCoverUrl}
              onOpenAlbum={(album: MusicAlbumCard) => onNavigate({
                id: album.id,
                title: album.title,
                year: album.year,
                end_year: null,
                folder_path: "",
                parent_id: selectedEntry.id,
                entry_type: "album",
                covers: album.covers,
                selected_cover: album.selected_cover,
                child_count: album.track_count,
                season_display: null,
                collection_display: null,
                tmdb_id: null,
                link_id: null,
                interactive: false,
                watched: false,
                watch_progress: null,
                unwatched: false,
                has_progress: false,
              })}
              onNavigateToArtist={(artistId, artistTitle) => onNavigate({
                id: artistId,
                title: artistTitle,
                year: null,
                end_year: null,
                folder_path: "",
                parent_id: null,
                entry_type: "artist",
                covers: [],
                selected_cover: null,
                child_count: 0,
                season_display: null,
                collection_display: null,
                tmdb_id: null,
                link_id: null,
                interactive: false,
                watched: false,
                watch_progress: null,
                unwatched: false,
                has_progress: false,
              })}
              onPlayQueue={(items, startIndex) => onPlayMusicQueue?.(items, startIndex)}
              currentTrackId={musicCurrentTrackId ?? null}
              playing={musicPlaying ?? false}
              onMetadataChanged={onEntryChanged}
              onTitleChanged={onTitleChanged}
              onAddToPlaylist={playlistsOffered ? (t) => setAddToPlaylistFor(t) : undefined}
              onEnqueue={onEnqueueMusic}
            />
        : selectedEntry.entry_type === "album"
          ? <AlbumDetailPage
              entryId={selectedEntry.id}
              getFullCoverUrl={getFullCoverUrl}
              onNavigateToArtist={(artistId, artistTitle) => onNavigate({
                id: artistId,
                title: artistTitle,
                year: null,
                end_year: null,
                folder_path: "",
                parent_id: null,
                entry_type: "artist",
                covers: [],
                selected_cover: null,
                child_count: 0,
                season_display: null,
                collection_display: null,
                tmdb_id: null,
                link_id: null,
                interactive: false,
                watched: false,
                watch_progress: null,
                unwatched: false,
                has_progress: false,
              })}
              onPlayQueue={(items: MusicQueueItem[], startIndex: number) => onPlayMusicQueue?.(items, startIndex)}
              currentTrackId={musicCurrentTrackId ?? null}
              playing={musicPlaying ?? false}
              focusRequest={
                musicFocusRequest && musicFocusRequest.albumId === selectedEntry.id
                  ? musicFocusRequest
                  : null
              }
              onMetadataChanged={onEntryChanged}
              onTitleChanged={onTitleChanged}
              onAddToPlaylist={playlistsOffered ? (t) => setAddToPlaylistFor(t) : undefined}
              onEnqueue={onEnqueueMusic}
            />
          : <EntryDetailPage entry={selectedEntry} selectedLibrary={selectedLibrary!} getCoverUrl={getCoverUrl} getFullCoverUrl={getFullCoverUrl} onEntryChanged={onEntryChanged} onTitleChanged={onTitleChanged} onPlayFile={onPlayFile} onPlayInteractive={onPlayInteractive} onNavigateToPerson={onNavigateToPerson} onSelectGenre={onSelectGenre} />
      ) : selectedLibrary?.format === "music" && activeView?.kind === "library-root" ? (
        // Artists page — People-page styling (circles, centered names, works
        // subtitle) instead of the generic cover grid. Search results keep the
        // generic grid: they mix artists and albums.
        loading ? (
          // Anchored to the content region's `relative` wrapper — flex-1 does
          // nothing inside the block scroll container, so absolute centering
          // is what actually matches the People pages visually.
          spinnerDue ? (
            <div className="absolute inset-0 flex items-center justify-center">
              <Spinner className="size-6" />
            </div>
          ) : null
        ) : (
          <ArtistsGrid
            entries={filteredEntries}
            getCoverUrl={getCoverUrl}
            onNavigate={onNavigate}
            gridRef={gridRef}
            sortMode={sortMode}
            showMbDots={showMbDots}
            letterFor={letterForTitle}
          />
        )
      ) : (
      // Background menu — controlled for the same reason as the card menus
      // (toggling open between false and undefined breaks it permanently);
      // selection mode swaps its contents rather than silencing it.
      <ContextMenu open={gridMenuOpen} onOpenChange={setGridMenuOpen}>
        <ContextMenuTrigger render={<div className="flex min-h-full flex-col" onContextMenuCapture={captureMenuTarget} />}>
        {/* The page's own note or description, at the top: grid pages have
            no title header, so this is where it reads. Playlists and the
            collections inside them carry a description; a video collection
            carries a note. */}
        {activeView?.kind === "playlist-detail" && (
          activeView.collectionId != null ? (
            <NoteBlock
              kind="playlist_collection"
              subjectId={activeView.collectionId}
              // The collection's crumb carries its name (App pushes one per
              // collection drilled into); the playlist's is the fallback.
              subject={lastCrumb?.title ?? activeView.playlistName}
              label="description"
              className="mb-4"
            />
          ) : (
            <NoteBlock
              kind="playlist"
              subjectId={activeView.playlistId}
              subject={activeView.playlistName}
              label="description"
              // A server's playlist is a name and tracks: a description
              // written here would live nowhere a refresh keeps.
              editable={!serverLibrary}
              className="mb-4"
            />
          )
        )}
        {activeView?.kind !== "playlist-detail" && videoCollectionId != null && (
          <NoteBlock kind="entry" subjectId={videoCollectionId} subject={lastCrumb?.title} className="mb-4" />
        )}
        {/* Albums page: album-less tracks get a header button above the grid —
            their hidden containers never surface as cards, so this is their
            only album-side entrance. Hidden at zero. */}
        {/* The count arrives IN the grid payload (and its cache), so this
            renders in the exact same commit as the grid — no separate fetch,
            no pop-in either direction. */}
        {/* Shape hints: albums that look like one album, found at the last
            scan. A count and a way in; the pills on the cards are the
            other way in. */}
        {shapeLibraryId && (shapeHints?.length ?? 0) > 0 && (
          <ShapeHintsBanner count={shapeHints!.length} onReview={() => onOpenCombines?.(shapeLibraryId)} />
        )}
        {activeView?.kind === "albums" && selectedLibrary && (
          <LooseTracksSection
            count={likedOnly ? likedScope?.looseCount ?? 0 : looseCount ?? 0}
            onOpen={() => onOpenLooseTracks?.(activeView.libraryId)}
          />
        )}
        {!selectedLibrary ? (
          // "Nothing selected" is not a navigable state: launch lands on Home
          // (or the default library), deleting the last library goes Home.
          // It still exists for a frame between clearing a view and landing
          // on the next one, so it renders blank rather than a message that
          // would flash.
          <div className="min-h-full" />
        ) : loading ? (
          spinnerDue ? (
            <div className="flex flex-1 items-center justify-center">
              <Spinner className="size-6" />
            </div>
          ) : (
            <div className="min-h-full" />
          )
        ) : filteredEntries.length === 0 ? (
          <p className="text-sm text-muted-foreground">
            {pickFilter
              ? "No albums match"
              : likedOnly
                ? "Nothing liked here"
                : "Empty"}
          </p>
        ) : (
          withDnd(
              isMusicPlaylist ? (
                <div ref={gridRef}>
                  <PlaylistTrackList
                    entries={filteredEntries}
                    libraryId={selectedLibrary?.id}
                    getCoverUrl={getCoverUrl}
                    onPlayQueue={(items, startIndex) => onPlayMusicQueue?.(items, startIndex)}
                    currentTrackId={musicCurrentTrackId ?? null}
                    playing={musicPlaying ?? false}
                    onNavigate={onNavigate}
                    onRemoveLink={async (linkId) => {
                      try {
                        await invoke("remove_media_link", { linkId });
                        if (selectedLibrary) onPlaylistChanged(selectedLibrary.id);
                      } catch (err) {
                        toast.error(String(err));
                      }
                    }}
                    onAddToPlaylist={(t) => setAddToPlaylistFor(t)}
                    onEnqueue={onEnqueueMusic}
                    onMetadataChanged={onEntryChanged}
                    onOpenArtist={onOpenMusicArtist}
                    onOpenAlbum={onOpenMusicAlbum}
                    onRenameCollection={(e) => setRenameCollectionFor(e)}
                    onDeleteCollection={(e) => {
                      if (e.child_count === 0) {
                        void deletePlaylistCollection(e.id);
                      } else {
                        setDeletePlaylistCollectionTarget(e);
                      }
                    }}
                  />
                </div>
              ) : isPlaylistList ? (
                <div ref={gridRef}>
                  <PlaylistVideoList
                    entries={filteredEntries}
                    getCoverUrl={getCoverUrl}
                    onPlayFrom={(items, startIndex) => {
                      if (!selectedLibrary || activeView?.kind !== "playlist-detail") return;
                      void onPlayPlaylist?.({
                        libraryId: selectedLibrary.id,
                        playlistName: activeView.playlistName,
                        items,
                        startIndex,
                      });
                    }}
                    onNavigate={onNavigate}
                    onRemoveLink={async (linkId) => {
                      try {
                        await invoke("remove_media_link", { linkId });
                        if (selectedLibrary) onPlaylistChanged(selectedLibrary.id);
                      } catch (err) {
                        toast.error(String(err));
                      }
                    }}
                    onAddToPlaylist={(t) => setAddToPlaylistFor(t)}
                    onRenameCollection={(e) => setRenameCollectionFor(e)}
                    onCollectionCover={(e) => void onAddCover(e.id, { playlistCollection: true })}
                    onDeleteCollection={(e) => {
                      if (e.child_count === 0) {
                        void deletePlaylistCollection(e.id);
                      } else {
                        setDeletePlaylistCollectionTarget(e);
                      }
                    }}
                    onCreateCollection={serverLibrary ? undefined : () => setCreateCollectionOpen(true)}
                  />
                </div>
              ) : (
              // gap-2.5: cards carry 8px of their own padding per side, so the
              // visible cover-to-cover distance is gap + 16px. Cards span two
              // implicit rows and subgrid onto them, so every cover in a row
              // shares one (bottom-aligned) track and every title the next —
              // covers keep their natural heights but their bottoms line up.
              <WindowedGrid
                items={filteredEntries}
                renderItem={renderCard}
                gridRef={gridRef}
                scrollRef={scrollContainerRef}
                minColumnWidth={coverSize}
                // Square cover + two text lines; the first measured row replaces it.
                estimateRowHeight={coverSize + 56}
                overscan={3}
                resetKey={`${coverSize}|${navKey}`}
                enabled={gridWindowEnabled}
                frozen={dragId != null}
                className="grid gap-2.5"
                windowRef={gridWindowRef}
              />
              ),
          )
        )}
        </ContextMenuTrigger>
          <ContextMenuContent>
            {albumSelect && selectedLibrary?.id === albumSelect.libraryId ? (
              // Selection mode: background right-click acts on the selection.
              <>
                <ContextMenuItem
                  disabled={albumSelect.picked.length < 2}
                  onClick={() => setAlbumSelect((s) => (s ? { ...s, configuring: true } : s))}
                >
                  <Layers size={14} />
                  Combine {albumSelect.picked.length} albums…
                </ContextMenuItem>
                <ContextMenuItem
                  disabled={albumSelect.picked.length < 2}
                  onClick={() => setReleaseMatchOpen(true)}
                >
                  <Disc3 size={14} />
                  Match {albumSelect.picked.length} albums as one release…
                </ContextMenuItem>
                <ContextMenuSeparator />
                <ContextMenuItem
                  onClick={() =>
                    setAlbumSelect((s) => (s ? { ...s, picked: [], keeperId: null } : s))
                  }
                >
                  <RotateCcw size={14} />
                  Clear selection
                </ContextMenuItem>
                <ContextMenuItem onClick={() => setAlbumSelect(null)}>
                  <Check size={14} />
                  Done selecting
                </ContextMenuItem>
              </>
            ) : menuEntry ? (
              // A card: its items (one shared menu for the grid — see menuEntry).
              cardMenuItems(menuEntry)
            ) : (
              <>
            {/* A server's playlist has no folders: it is a name and tracks. */}
            {activeView?.kind === "playlist-detail" && !serverLibrary && (
              <ContextMenuItem onClick={() => setCreateCollectionOpen(true)}>
                <FolderPlus size={14} />
                Create collection here
              </ContextMenuItem>
            )}
            {activeView?.kind === "library-root" && selectedLibrary?.format === "video" && !serverLibrary && (
              <ContextMenuItem onClick={() => setNewCollectionOpen(true)}>
                <FolderPlus size={14} />
                New Collection
              </ContextMenuItem>
            )}
            {activeView?.kind !== "playlist-detail" && (
              <ContextMenuItem onClick={() => {
                if (!selectedLibrary) return;
                // The rescan shows in place of this library's page (App's run
                // controller owns it).
                window.dispatchEvent(
                  new CustomEvent("waverunner:open-rescan", {
                    detail: { libraryId: selectedLibrary.id },
                  }),
                );
              }}>
                <RefreshCw size={14} />
                {serverLibrary ? "Refresh from server" : "Rescan"}
              </ContextMenuItem>
            )}
              </>
            )}
          </ContextMenuContent>
      </ContextMenu>
      )}
      </div>
      {gridScrubber && <ScrubberRail labels={gridScrubber.labels} onJump={jumpToGridEntry} />}
      </div>

      {/* New (video) collection — the one name form. */}
      <NameDialog
        open={newCollectionOpen}
        onOpenChange={setNewCollectionOpen}
        title="New Collection"
        placeholder="Collection name"
        submitLabel="Create"
        onSubmit={(name) => handleCreateCollection(name)}
      />

      {/* Delete collection (collections are virtual — nothing on disk is
          touched; the items inside move back to the parent). */}
      <ConfirmDialog
        open={deleteTarget != null}
        onOpenChange={(open) => { if (!open) setDeleteTarget(null); }}
        title="Delete Collection"
        message={<>Delete &ldquo;{deleteTarget?.title}&rdquo;? The {deleteTarget?.child_count === 1 ? "item" : "items"} inside will move out of the collection. Nothing is deleted from disk.</>}
        lines={3}
        onConfirm={() => { if (deleteTarget) handleDelete(deleteTarget.id); }}
      />

      <ConfirmDialog
        open={deletePlaylistCollectionTarget != null}
        onOpenChange={(open) => { if (!open) setDeletePlaylistCollectionTarget(null); }}
        title="Delete Collection"
        message={<>Delete &ldquo;{deletePlaylistCollectionTarget?.title}&rdquo;? Its links and nested collections will be removed from the playlist.</>}
        lines={3}
        onConfirm={() => { if (deletePlaylistCollectionTarget) void deletePlaylistCollection(deletePlaylistCollectionTarget.id); }}
      />
      <ConfirmDialog
        open={deletePresetTarget != null}
        onOpenChange={(open) => { if (!open) setDeletePresetTarget(null); }}
        title="Delete Preset"
        message={<>Delete preset &ldquo;{deletePresetTarget?.name}&rdquo;?</>}
        lines={1}
        onConfirm={() => { if (deletePresetTarget) onDeletePreset(deletePresetTarget.id); }}
      />

      <SortPresetSaveDialog
        open={savePresetOpen}
        onOpenChange={setSavePresetOpen}
        onSave={onSavePreset}
      />

      {combineDialogs}

      <EditCharacterNameDialog
        open={characterEdit !== null}
        onOpenChange={(o) => {
          if (!o) setCharacterEdit(null);
        }}
        personId={characterEdit?.personId ?? null}
        personName={characterEdit?.personName ?? ""}
        target={characterEdit?.target ?? null}
        onSaved={onEntryChanged}
      />

      {/* The unified covers menu (grid entry point). */}
      <CoversHost ref={coversHostRef} getCoverUrl={getFullCoverUrl} onChanged={onEntryChanged} />

      {/* Add-to-playlist dialog (applies anywhere a media entry is right-clicked) */}
      <AddToPlaylistDialog
        open={addToPlaylistFor !== null}
        onOpenChange={(o) => { if (!o) setAddToPlaylistFor(null); }}
        libraryId={selectedLibrary?.id ?? null}
        entryId={addToPlaylistFor?.id ?? null}
        targets={addToPlaylistFor?.targets}
        entryTitle={addToPlaylistFor?.title ?? null}
        onAdded={() => {
          if (selectedLibrary) onPlaylistChanged(selectedLibrary.id);
        }}
      />

      {/* Create-collection-here dialog for right-click inside a playlist-detail view.
          Parented to the playlist root when collectionId is null, else to the nested collection. */}
      <CreatePlaylistCollectionDialog
        open={createCollectionOpen}
        onOpenChange={setCreateCollectionOpen}
        parentPlaylistId={
          activeView?.kind === "playlist-detail" && activeView.collectionId === null
            ? activeView.playlistId : null
        }
        parentCollectionId={
          activeView?.kind === "playlist-detail" ? activeView.collectionId : null
        }
        onCreated={() => {
          if (selectedLibrary) onPlaylistChanged(selectedLibrary.id);
        }}
      />

      {/* Rename-nested-playlist-collection dialog */}
      <RenameDialog
        open={renameCollectionFor !== null}
        onOpenChange={(o) => { if (!o) setRenameCollectionFor(null); }}
        title="Rename collection"
        initialValue={renameCollectionFor?.title ?? ""}
        onSubmit={async (newName) => {
          if (!renameCollectionFor) return;
          try {
            await invoke("rename_playlist_collection", {
              collectionId: renameCollectionFor.id,
              newTitle: newName,
            });
            if (selectedLibrary) onPlaylistChanged(selectedLibrary.id);
          } catch (e) {
            toast.error(String(e));
          }
        }}
      />
    </main>
  );
}

interface CoversHostHandle {
  open: (target: CoversTarget) => void;
}

/** Owns the Covers dialog's open state so opening it re-renders only this
 *  host, never the grid around it (see openCoversMenu). */
const CoversHost = forwardRef<
  CoversHostHandle,
  { getCoverUrl: (filePath: string) => string; onChanged: () => void }
>(function CoversHost({ getCoverUrl, onChanged }, ref) {
  const [target, setTarget] = useState<CoversTarget | null>(null);
  useImperativeHandle(ref, () => ({ open: setTarget }), []);
  return (
    <CoversDialog
      open={target !== null}
      onOpenChange={(o) => {
        if (!o) setTarget(null);
      }}
      target={target}
      getCoverUrl={getCoverUrl}
      onChanged={onChanged}
    />
  );
});

interface CoverCardProps {
  entry: MediaEntry;
  size: number;
  onNavigate: (entry: MediaEntry) => void;
  onRename: (entryId: number, newTitle: string) => Promise<string | null>;
  /** Inline rename is live on this card (the grid menu starts it). */
  isRenaming: boolean;
  onRenameEnd: () => void;
  /** Optimistic watched/unwatched from the grid menu (see watchOverrides). */
  watchOverride?: "watched" | "unwatched" | null;
  /** Selection mode (bulk actions): the card grows a checkbox, and clicking
   *  toggles selection instead of navigating. */
  selectMode?: boolean;
  selected?: boolean;
  onToggleSelect?: (entry: MediaEntry) => void;
  /** Overrides the sortable id. Playlist views need string ids so links and
   *  nested playlist_collections don't collide with each other or with real
   *  media_entry ids. Library views can omit this and the card falls back to entry.id. */
  sortableId?: string | number;
  getCoverUrl: (filePath: string) => string;
  getCoverAspect: (filePath: string) => number | undefined;
  isDragActive: boolean;
  sortMode: string;
  deletingId: number | null;
  /** True while this card's drop-into-container move is settling — keeps it
   *  hidden so it doesn't pop back at its old spot before the grid refreshes. */
  pendingRemoval?: boolean;
  /** A queued combine holds this album: dimmed and inert until it lands. */
  held?: boolean;
  /** MusicBrainz match-state dot after the title (music grids, when shown
   *  outside the metadata page); null = none. */
  mbState?: string | null;
  /** Albums page: this card is one of a group that looks like one album
   *  (a pill after the title opens the combine on the group). */
  shapeHint?: ShapeHintLite | null;
  onShapeHint?: (hint: ShapeHintLite) => void;
  /** Present when the grid can drag (SortableCoverCard wires it); a static
   *  grid renders the same card with none of dnd-kit's per-card cost. */
  drag?: {
    setRef: (node: HTMLElement | null) => void;
    attributes: ReturnType<typeof useSortable>["attributes"];
    listeners: ReturnType<typeof useSortable>["listeners"];
    style: CSSProperties | undefined;
    isDragging: boolean;
    isOver: boolean;
  };
}

/** The draggable card: dnd-kit's sortable + droppable registration on top of
 *  CoverCard. Only rendered where a drag can DO something (custom sort,
 *  playlists, a video library's collections) — every registration is a
 *  node the drag context measures, and a thousand of them for grids that
 *  can't reorder was a big slice of the mount. */
/** Memoized like CoverCard beneath it: a window slice move re-renders only
 *  the cards entering the grid. (The drag context still re-renders every
 *  sortable while a drag is live — that's dnd-kit's own subscription.) */
const SortableCoverCard = memo(function SortableCoverCard(props: CoverCardProps) {
  const { entry, sortableId, sortMode } = props;
  const {
    attributes,
    listeners,
    setNodeRef: setSortRef,
    transform,
    transition,
    isDragging,
  } = useSortable({ id: sortableId ?? entry.id });

  const isPlaylistCollection = entry.entry_type === "playlist_collection";
  const isDropTarget = entry.entry_type === "collection" || isPlaylistCollection;
  // Different prefixes so the drag-end handler knows which backend to call.
  const dropId = isPlaylistCollection
    ? `pc-drop-${entry.id}`
    : `collection-${entry.id}`;
  const { setNodeRef: setCollectionDropRef, isOver } = useDroppable({
    id: dropId,
    disabled: !isDropTarget || isDragging,
  });

  const setRef = useCallback(
    (node: HTMLElement | null) => {
      setSortRef(node);
      if (isDropTarget) setCollectionDropRef(node);
    },
    [setSortRef, setCollectionDropRef, isDropTarget]
  );

  // Only show sort shift animation in custom sort mode
  const style =
    sortMode === "custom"
      ? { transform: CSS.Transform.toString(transform), transition }
      : undefined;

  return (
    <CoverCard
      {...props}
      drag={{ setRef, attributes, listeners, style, isDragging, isOver }}
    />
  );
});

/** Memoized: a window slice move re-renders only the cards entering the
 *  grid; the cards staying keep their elements. Holds as long as the
 *  callbacks passed in are stable (see onRenameEnd in the grid). */
const CoverCard = memo(function CoverCard({
  entry,
  size,
  onNavigate,
  onRename,
  isRenaming,
  onRenameEnd,
  watchOverride,
  selectMode,
  selected,
  onToggleSelect,
  sortableId,
  getCoverUrl,
  getCoverAspect,
  isDragActive,
  deletingId,
  pendingRemoval,
  held,
  mbState,
  shapeHint,
  onShapeHint,
  drag,
}: CoverCardProps) {
  const isCollection = entry.entry_type === "collection";
  const isDragging = drag?.isDragging ?? false;
  const isUnwatched = watchOverride ? watchOverride === "unwatched" : entry.unwatched;

  // Inline rename: the input owns its text (defaultValue + select-on-focus)
  // so the card renders nothing rename-related until the grid menu turns it
  // on. `renamePending` shows the submitted title under a spinner.
  const [renamePending, setRenamePending] = useState<string | null>(null);
  const isDeleting = deletingId === entry.id;
  const renameInputRef = useRef<HTMLInputElement>(null);
  const submittedRef = useRef(false);
  useEffect(() => {
    if (isRenaming) submittedRef.current = false;
  }, [isRenaming]);

  const submitRename = async () => {
    if (submittedRef.current) return;
    const trimmed = (renameInputRef.current?.value ?? "").trim();
    if (!trimmed || trimmed === entry.title) {
      onRenameEnd();
      return;
    }
    submittedRef.current = true;
    setRenamePending(trimmed);
    const error = await onRename(entry.id, trimmed);
    setRenamePending(null);
    onRenameEnd();
    if (error) {
      toast.error(error);
    }
  };

  const coverPath = getDisplayCover(entry);
  const coverSrc = coverPath ? getCoverUrl(coverPath) : null;
  // If the cover's real aspect was captured during preload, reserve the exact box height
  // up front so the card doesn't resize when the image paints (no row shift).
  const coverAspect = coverPath ? getCoverAspect(coverPath) : undefined;

  return (
      <div
        ref={drag?.setRef}
        {...drag?.attributes}
        {...drag?.listeners}
        data-flip-id={String(sortableId ?? entry.id)}
        onClick={() =>
          !isRenaming &&
          !isDragging &&
          (selectMode && onToggleSelect ? onToggleSelect(entry) : onNavigate(entry))
        }
        // No permanent compositor layer per card (will-change removed
        // 2026-09-26). It had been kept so the list-change FLIP's transform
        // had no layer to drop at the end (the drop re-rasterized text at
        // its subpixel offset — a small end-of-landing snap). The cost was
        // worse: a cover that finished decoding inside an already-rasterized
        // layer was never repainted until a hover transform forced it —
        // grey covers that filled in on hover. The snap is cosmetic.
        className={`group grid justify-items-center rounded-md p-2 text-left ${
          isDragging || pendingRemoval ? "pointer-events-none opacity-0" : held ? "pointer-events-none" : ""
        } ${drag?.isOver && isDragActive ? "ring-2 ring-primary ring-offset-2 ring-offset-background" : ""}`}
        title={held ? "Being combined — the card updates when the job lands" : undefined}
        style={{ ...drag?.style, maxWidth: size, gridRow: "span 2", gridTemplateRows: "subgrid" }}
      >
        {/* No content-visibility on the cover box (removed 2026-09-26): the
            grid is row-windowed, so only the rows near the viewport are in
            the DOM and skipping offscreen boxes had nothing left to skip. */}
        <div
          className={`relative self-end overflow-hidden bg-muted shadow-md transition-[translate,scale] duration-200 group-hover:-translate-y-1 group-hover:scale-[1.04] group-hover:shadow-xl ${
            entry.entry_type === "artist" ? "rounded-full" : "rounded-[3px]"
          } ${
            selected
              ? "ring-2 ring-primary"
              : "ring-1 ring-foreground/10 group-hover:ring-foreground/25"
          } ${
            // Held by a queued combine: the art and badges dim, the spinner
            // over them doesn't (user's call, 2026-10-20).
            held ? "[&>*:not([data-held-spinner])]:opacity-40" : ""
          }`}
          style={
            // Artists render as circles: square box, image center-cropped.
            entry.entry_type === "artist"
              ? {
                  width: size - 16,
                  aspectRatio: "1",
                }
              : coverAspect
              ? {
                  // Known aspect → reserve the exact box so the image can't shift the row on load.
                  width: size - 16,
                  aspectRatio: String(coverAspect),
                }
              : entry.entry_type === "album" || entry.entry_type === "track"
              ? {
                  // Album art is square: reserve 1:1 (center-crop the rare
                  // non-square cover). A 2:3 poster estimate would collapse
                  // by a third on image load and shove the row — multiplied
                  // across a grid, that's a visible stutter.
                  width: size - 16,
                  aspectRatio: "1",
                }
              : {
                  // Video without a decoded aspect: the poster's own height.
                  width: size - 16,
                }
          }
        >
          {coverSrc ? (
            <img
              src={coverSrc}
              alt={entry.title}
              // Eager: the row windowing bounds how many covers are mounted,
              // and an explicit policy opts out of the webview's automatic
              // lazy-loading intervention (placeholders swapped in until
              // interaction). Decoded off the main thread: a row mounts
              // six covers at once, and decoding them during paint costs
              // the frame.
              loading="eager"
              decoding="async"
              // Covers cached before thumbnails existed for app-added images
              // 404 on the thumb path — fall back to the full-res original.
              onError={(e) => {
                const img = e.currentTarget;
                if (!img.dataset.fullFallback && coverPath) {
                  img.dataset.fullFallback = "1";
                  img.src = convertFileSrc(coverPath, "wrimg");
                }
              }}
              // With a reserved box the image fills it exactly (real aspect → no crop);
              // otherwise it keeps its natural height. Artists always fill their
              // circle (center crop).
              className={coverAspect || entry.entry_type === "artist" || entry.entry_type === "album" || entry.entry_type === "track" ? "pointer-events-none h-full w-full object-cover" : "pointer-events-none w-full"}
              style={coverAspect || entry.entry_type === "artist" || entry.entry_type === "album" || entry.entry_type === "track" ? undefined : { maxHeight: size * 2 }}
              draggable={false}
            />
          ) : (
            <div className={`flex w-full items-center justify-center ${entry.entry_type === "artist" || entry.entry_type === "album" || entry.entry_type === "track" ? "aspect-square" : "aspect-[2/3]"}`}>
              {entry.entry_type === "movie" ? (
                <Film size={size * 0.3} className="text-muted-foreground" />
              ) : entry.entry_type === "show" ? (
                <Tv size={size * 0.3} className="text-muted-foreground" />
              ) : entry.entry_type === "album" ? (
                <Disc3 size={size * 0.3} className="text-muted-foreground" />
              ) : entry.entry_type === "artist" || entry.entry_type === "track" ? (
                <Music2 size={size * 0.3} className="text-muted-foreground" />
              ) : (
                <Folder size={size * 0.3} className="text-muted-foreground" />
              )}
            </div>
          )}
          {/* Selection-mode checkbox — top-left, always visible while the
              mode is active so the affordance is unmissable. */}
          {selectMode && (
            <div
              className={`absolute left-1.5 top-1.5 flex size-5 items-center justify-center rounded-full border shadow ${
                selected
                  ? "border-primary bg-primary text-primary-foreground"
                  : "border-white/80 bg-black/45 text-transparent backdrop-blur-sm"
              }`}
            >
              <Check size={13} strokeWidth={3} />
            </div>
          )}
          {/* Top-right badge stack. Watched is the library default and goes
              unbadged; the notable state is DELIBERATELY unwatched. */}
          <div className="absolute right-1 top-1 flex flex-col items-end gap-1">
            {isCollection && (
              <div className="rounded-sm bg-black/70 p-1 text-white backdrop-blur-sm" title="Collection">
                <LayoutGrid size={12} />
              </div>
            )}
            {entry.interactive && (
              <div
                className="rounded-sm bg-black/70 p-1 text-white backdrop-blur-sm"
                title="Interactive — you make choices while it plays"
              >
                <GitBranch size={12} />
              </div>
            )}
            {isUnwatched && (
              <div className="rounded-sm bg-black/70 p-1 text-white backdrop-blur-sm" title="Marked unwatched">
                <EyeOff size={12} />
              </div>
            )}
          </div>
          {watchOverride == null && entry.watch_progress != null && (
            <div className="absolute inset-x-0 bottom-0 h-1 bg-black/50">
              <div
                className="h-full bg-primary"
                style={{ width: `${Math.round(Math.min(1, Math.max(0, entry.watch_progress)) * 100)}%` }}
              />
            </div>
          )}
          {held && (
            <div data-held-spinner className="absolute inset-0 flex items-center justify-center">
              <Spinner className="text-primary" style={{ width: size * 0.2, height: size * 0.2 }} />
            </div>
          )}
        </div>
        <div className={`w-full ${held ? "opacity-40" : ""}`}>
          {isDeleting ? (
            <div className="flex items-center gap-1.5 px-1">
              <Spinner className="size-3" />
              <span className="truncate text-sm text-muted-foreground">{entry.title}</span>
            </div>
          ) : renamePending != null ? (
            <div className="flex items-center gap-1.5 px-1">
              <Spinner className="size-3" />
              <span className="truncate text-sm text-muted-foreground">{renamePending}</span>
            </div>
          ) : isRenaming ? (
            <input
              ref={renameInputRef}
              defaultValue={entry.title}
              autoFocus
              onFocus={(e) => e.currentTarget.select()}
              onKeyDown={(e) => {
                if (e.key === "Enter") submitRename();
                if (e.key === "Escape") {
                  submittedRef.current = true;
                  onRenameEnd();
                }
              }}
              onBlur={submitRename}
              onClick={(e) => e.stopPropagation()}
              className="w-full rounded bg-transparent px-1 text-sm font-medium outline-none ring-1 ring-primary"
              style={{ userSelect: "text" }}
            />
          ) : (
            <>
              <p className="text-sm font-medium">
                <CardTitle entry={entry} mbState={mbState} shapeHint={shapeHint} onShapeHint={onShapeHint} />
              </p>
              {/* Person-page filmography shows the character ("as …") instead of the usual subtitle */}
              {entry.role_display ? (
                <p className="text-xs text-muted-foreground">{entry.role_display}</p>
              ) : entry.entry_type === "album" && (entry.collection_display || entry.year) ? (
                // Album cards: artist and year on their own lines.
                <p className="text-xs text-muted-foreground">
                  {entry.collection_display && <span className="block break-words">{entry.collection_display}</span>}
                  {entry.year && <span className="block">{entry.year}</span>}
                </p>
              ) : (entry.season_display || entry.collection_display || entry.year) && (
                <p className="text-xs text-muted-foreground">{[entry.season_display || entry.collection_display, entry.year && `${entry.year}${entry.end_year ? `–${entry.end_year}` : ""}`].filter(Boolean).join(", ")}</p>
              )}
            </>
          )}
        </div>
      </div>
  );
});

function MoveUpDropZone({ isActive }: { isActive: boolean }) {
  const { setNodeRef, isOver } = useDroppable({
    id: "move-up-zone",
    disabled: !isActive,
  });

  // Stays mounted so it can expand/collapse smoothly when a drag starts/ends
  // instead of popping in. grid-template-rows 0fr→1fr animates height-to-auto;
  // the overflow-hidden child is what lets the row actually collapse to zero.
  return (
    <div
      className="grid transition-[grid-template-rows] duration-200 ease-out"
      style={{ gridTemplateRows: isActive ? "1fr" : "0fr" }}
      aria-hidden={!isActive}
    >
      <div className={`overflow-hidden transition-opacity duration-200 ${isActive ? "opacity-100" : "opacity-0"}`}>
        <div
          ref={setNodeRef}
          className={`mb-4 flex items-center justify-center gap-2 rounded-lg border-2 border-dashed px-4 py-3 text-sm transition-colors ${
            isOver
              ? "border-primary bg-primary/10 text-primary"
              : "border-muted-foreground/30 text-muted-foreground"
          }`}
        >
          <ArrowUp size={16} />
          Move up a level
        </div>
      </div>
    </div>
  );
}

/** A card's title. An album with several releases gets the sidebar's
 *  record icon + the count after it, glued to the title's last word so the
 *  badge always wraps WITH that word instead of dangling alone on a line. */
/** A card's title, plus (albums with several releases) the sidebar's record
 *  icon + the count, and (music, "Show MusicBrainz outside" on) the match
 *  dot — both glued to the title's last word so they wrap WITH it instead
 *  of dangling alone on a line. `mbState` null = no dot. */
function CardTitle({
  entry,
  mbState,
  shapeHint,
  onShapeHint,
}: {
  entry: MediaEntry;
  mbState?: string | null;
  shapeHint?: ShapeHintLite | null;
  onShapeHint?: (hint: ShapeHintLite) => void;
}) {
  const n = entry.entry_type === "album" ? (entry.release_count ?? 0) : 0;
  const trailing = n > 1 || !!mbState || !!shapeHint;
  if (!trailing) return <>{entry.title}</>;
  const cut = entry.title.lastIndexOf(" ");
  const head = cut === -1 ? "" : entry.title.slice(0, cut + 1);
  const last = cut === -1 ? entry.title : entry.title.slice(cut + 1);
  return (
    <>
      {head}
      <span className="whitespace-nowrap">
        {last}
        {n > 1 && (
          <span
            // align-middle + a slight lift: centres the badge on the title's
            // x-height instead of sitting on its baseline.
            className="ml-1.5 inline-flex -translate-y-px items-center gap-0.5 align-middle text-xs font-normal text-muted-foreground"
            title={`${n} releases`}
          >
            <Disc3 size={12} />
            {n}
          </span>
        )}
        {mbState && <MbDot state={mbState} className="ml-1.5 -translate-y-px" />}
        {shapeHint && onShapeHint && (
          <ShapeHintPill
            size={shapeHint.member_ids.length}
            reason={shapeHint.reason}
            onClick={() => onShapeHint(shapeHint)}
          />
        )}
      </span>
    </>
  );
}

function DragOverlayCard({
  entry,
  size,
  getCoverUrl,
}: {
  entry: MediaEntry;
  size: number;
  getCoverUrl: (filePath: string) => string;
}) {
  const coverPath = getDisplayCover(entry);
  const coverSrc = coverPath ? getCoverUrl(coverPath) : null;

  return (
    <div className="flex rotate-1 scale-105 cursor-grabbing flex-col items-center gap-2 rounded-md bg-accent p-2 text-left shadow-2xl">
      <div
        className={`relative overflow-hidden bg-muted shadow-md ring-1 ring-foreground/10 transition-[translate,scale] duration-200 group-hover:-translate-y-1 group-hover:scale-[1.04] group-hover:shadow-xl group-hover:ring-foreground/25 ${
          entry.entry_type === "artist" ? "rounded-full" : "rounded-[3px]"
        }`}
        style={entry.entry_type === "artist" ? { width: size - 16, aspectRatio: "1" } : { width: size - 16 }}
      >
        {coverSrc ? (
          <img
            src={coverSrc}
            alt={entry.title}
            className={entry.entry_type === "artist" ? "pointer-events-none h-full w-full object-cover" : "pointer-events-none w-full"}
            style={entry.entry_type === "artist" ? undefined : { maxHeight: size * 2 }}
            draggable={false}
          />
        ) : (
          <div className={`flex w-full items-center justify-center ${entry.entry_type === "artist" || entry.entry_type === "album" || entry.entry_type === "track" ? "aspect-square" : "aspect-[2/3]"}`}>
            {entry.entry_type === "movie" ? (
              <Film size={size * 0.3} className="text-muted-foreground" />
            ) : entry.entry_type === "show" ? (
              <Tv size={size * 0.3} className="text-muted-foreground" />
            ) : entry.entry_type === "album" ? (
              <Disc3 size={size * 0.3} className="text-muted-foreground" />
            ) : entry.entry_type === "artist" || entry.entry_type === "track" ? (
              <Music2 size={size * 0.3} className="text-muted-foreground" />
            ) : (
              <Folder size={size * 0.3} className="text-muted-foreground" />
            )}
          </div>
        )}
      </div>
      <div className="w-full" style={{ maxWidth: size }}>
        <p className="text-sm font-medium"><CardTitle entry={entry} /></p>
        {entry.entry_type === "album" && (entry.collection_display || entry.year) ? (
          <p className="text-xs text-muted-foreground">
            {entry.collection_display && <span className="block break-words">{entry.collection_display}</span>}
            {entry.year && <span className="block">{entry.year}</span>}
          </p>
        ) : (entry.season_display || entry.collection_display || entry.year) && (
          <p className="text-xs text-muted-foreground">{[entry.season_display || entry.collection_display, entry.year && `${entry.year}${entry.end_year ? `–${entry.end_year}` : ""}`].filter(Boolean).join(", ")}</p>
        )}
      </div>
    </div>
  );
}

function fmtRuntime(minutes: number): string {
  return minutes >= 60 ? `${Math.floor(minutes / 60)}h ${minutes % 60}m` : `${minutes}m`;
}

/** Clock-style position for resume labels: 1:12:03 / 12:03. */
function fmtClock(seconds: number): string {
  const s = Math.max(0, Math.floor(seconds));
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  const sec = s % 60;
  return h > 0
    ? `${h}:${m.toString().padStart(2, "0")}:${sec.toString().padStart(2, "0")}`
    : `${m}:${sec.toString().padStart(2, "0")}`;
}

const RATING_ORDER = ["rotten_tomatoes", "rotten_tomatoes_audience", "imdb", "metacritic"];
const RATING_LABELS: Record<string, string> = {
  rotten_tomatoes_audience: "RT Audience",
  rotten_tomatoes: "RT Critics",
  imdb: "IMDb",
  metacritic: "Metacritic",
};
// Source icons replace the text labels as they're added to src/assets/ratings
// (svg and png both load as plain <img>); sources without one keep the label.
const RATING_ICONS: Record<string, string> = {
  rotten_tomatoes_audience: rtAudienceIcon,
  rotten_tomatoes: rtCriticsIcon,
  imdb: imdbIcon,
  metacritic: metacriticIcon,
};

// RT shows a "rotten" mark below 60%: a green splat for critics, a tipped-over green
// popcorn for the audience. Above that it's the regular fresh tomato/popcorn. Other
// sources never swap. parseInt copes with values like "85%" or "85".
const RT_ROTTEN_ICONS: Record<string, string> = {
  rotten_tomatoes: rtCriticsRottenIcon,
  rotten_tomatoes_audience: rtAudienceRottenIcon,
};
function ratingIconFor(source: string, value: string): string | undefined {
  const rotten = RT_ROTTEN_ICONS[source];
  if (rotten) {
    const pct = parseInt(value, 10);
    if (!Number.isNaN(pct) && pct < 60) return rotten;
  }
  return RATING_ICONS[source];
}

// Manual rating editor. Free-text values ("8.5", "85%") matching how ratings are
// fetched/stored/displayed. Order = how they read top-to-bottom in the form.
const RATING_EDIT_SOURCES = ["imdb", "rotten_tomatoes", "rotten_tomatoes_audience", "metacritic"] as const;

function ratingsToDraft(ratings: RatingInfo[]): Record<string, string> {
  const d: Record<string, string> = {};
  for (const s of RATING_EDIT_SOURCES) d[s] = ratings.find((r) => r.source === s)?.value ?? "";
  return d;
}

function draftToRatings(draft: Record<string, string>): RatingInfo[] {
  return RATING_EDIT_SOURCES.map((s) => ({ source: s, value: (draft[s] ?? "").trim() }));
}

/** Shared rating-value inputs for the movie/show edit forms. */
function RatingsEditFields({ draft, onChange }: { draft: Record<string, string>; onChange: (source: string, value: string) => void }) {
  return (
    <div className="flex flex-col gap-3 rounded-md border border-dashed p-3">
      <p className="text-xs font-semibold uppercase tracking-wide text-muted-foreground">Ratings</p>
      {RATING_EDIT_SOURCES.map((s) => (
        <EditField key={s} label={RATING_LABELS[s] ?? s} value={draft[s] ?? ""} onChange={(v) => onChange(s, v)} />
      ))}
    </div>
  );
}

/** The hero ratings row shared by movie and show detail pages. */
function RatingsLine({ ratings }: { ratings: RatingInfo[] }) {
  if (ratings.length === 0) return null;
  return (
    // Between the old mt-1.5 and the section gap-4 — gap-4 below LOOKS bigger
    // than it measures (the genres band is visually heavier), so true-equal
    // margins read lopsided.
    <div className="mt-3 flex flex-wrap items-center gap-x-3 gap-y-1 text-xs text-muted-foreground">
      {RATING_ORDER.filter((s) => ratings.some((r) => r.source === s)).map((source) => {
        const r = ratings.find((x) => x.source === source)!;
        const icon = ratingIconFor(source, r.value);
        const label = RATING_LABELS[source] ?? source;
        return (
          <span key={source} className="flex items-center gap-1" title={label}>
            {icon ? <img src={icon} alt={label} className="h-4 w-4" draggable={false} /> : <span>{label}</span>}
            <span className="font-medium text-foreground">{r.value}</span>
          </span>
        );
      })}
    </div>
  );
}

function PersonFace({ imagePath, className, iconSize }: { imagePath: string | null; className: string; iconSize: number }) {
  return (
    <span className={`flex shrink-0 items-center justify-center overflow-hidden rounded-full bg-muted ring-1 ring-foreground/10 ${className}`}>
      {imagePath ? (
        <img src={convertFileSrc(imagePath, "wrimg")} alt="" className="h-full w-full object-cover" draggable={false} />
      ) : (
        <UserIcon size={iconSize} className="text-muted-foreground" />
      )}
    </span>
  );
}

/** Vertical face card for people (cast grid, crew rows). Names and roles wrap
 *  to two lines so they rarely need to truncate. */
function CastCard({
  person,
  onClick,
  onEditCharacter,
  className = "w-full min-w-0",
}: {
  person: CastInfo;
  onClick?: () => void;
  /** When set, right-click offers "Edit character name". */
  onEditCharacter?: (person: CastInfo) => void;
  className?: string;
}) {
  const card = (
    <button
      onClick={onClick}
      className={`flex flex-col items-center gap-1.5 rounded-md p-1.5 text-center transition-colors hover:bg-accent/50 ${className}`}
    >
      <PersonFace imagePath={person.image_path} className="h-20 w-20" iconSize={28} />
      <span className="w-full text-xs font-medium leading-tight line-clamp-2">{person.name}</span>
      {person.role && (
        <span className="-mt-0.5 w-full text-[11px] leading-tight text-muted-foreground line-clamp-2">{person.role}</span>
      )}
    </button>
  );
  if (!onEditCharacter) return card;
  return (
    <ContextMenu>
      <ContextMenuTrigger render={card} />
      <ContextMenuContent>
        <ContextMenuItem onClick={() => onEditCharacter(person)}>
          <UserIcon size={14} />
          Edit character name
        </ContextMenuItem>
      </ContextMenuContent>
    </ContextMenu>
  );
}

/** Full-width cast grid (movie + show detail pages). Cast is now uncapped, so
 *  it collapses to ~2 rows with a "View all" toggle. The visible-when-collapsed
 *  count is derived from the measured column count so it's always whole rows. */
function CastBand({
  cast,
  onNavigateToPerson,
  onEditCharacter,
}: {
  cast: CastInfo[];
  onNavigateToPerson?: (person: PersonInfo, role: PersonRole) => void;
  onEditCharacter?: (person: CastInfo) => void;
}) {
  const CAST_MIN_W = 108; // matches the grid's minmax min
  const CAST_GAP_X = 4; // gap-x-1
  const COLLAPSED_ROWS = 2;
  const [expanded, setExpanded] = useState(false);
  const [cols, setCols] = useState(1);
  const gridRef = useRef<HTMLDivElement | null>(null);

  useLayoutEffect(() => {
    const el = gridRef.current;
    if (!el) return;
    const update = () =>
      setCols(Math.max(1, Math.floor((el.clientWidth + CAST_GAP_X) / (CAST_MIN_W + CAST_GAP_X))));
    update();
    const ro = new ResizeObserver(update);
    ro.observe(el);
    return () => ro.disconnect();
  }, []);

  const collapsedCount = cols * COLLAPSED_ROWS;
  const overflow = cast.length > collapsedCount;
  const shown = expanded || !overflow ? cast : cast.slice(0, collapsedCount);

  return (
    <div className="flex min-w-0 flex-col gap-1.5">
      <p className="text-xs font-semibold uppercase tracking-wide text-muted-foreground">Cast</p>
      <div
        ref={gridRef}
        className="grid gap-x-1 gap-y-3"
        style={{ gridTemplateColumns: "repeat(auto-fill, minmax(108px, 1fr))" }}
      >
        {shown.map((c) => (
          <CastCard
            key={c.id}
            person={c}
            onClick={() => onNavigateToPerson?.({ id: c.id, name: c.name, image_path: c.image_path }, "actor")}
            onEditCharacter={onEditCharacter}
          />
        ))}
      </div>
      {overflow && (
        <button
          onClick={() => setExpanded((v) => !v)}
          className="mt-0.5 w-fit text-xs font-medium text-muted-foreground underline-offset-2 hover:text-foreground hover:underline"
        >
          {expanded ? "show less" : `...view all ${cast.length} cast members`}
        </button>
      )}
    </div>
  );
}

/** Returns the cover src to render right now: the already-cached grid thumbnail
 *  paints in the same frame as the page text, then swaps to the full-res cover
 *  once it has decoded. Thumbnails (600×900) exceed the hero's 500px height cap,
 *  so both versions render at identical size and the swap is invisible. */
function useProgressiveCover(thumbSrc: string | null, fullSrc: string | null): string | null {
  const [readySrc, setReadySrc] = useState<string | null>(null);
  useEffect(() => {
    if (!fullSrc) return;
    let cancelled = false;
    const img = new Image();
    img.src = fullSrc;
    img.decode().then(() => {
      if (!cancelled) setReadySrc(fullSrc);
    }).catch(() => { /* keep showing the thumbnail */ });
    return () => {
      cancelled = true;
    };
  }, [fullSrc]);
  // Compare instead of resetting on src change — a stale readySrc from the
  // previous entry must not flash the old cover on the new page.
  return readySrc === fullSrc ? fullSrc : thumbSrc;
}

function EntryDetailPage({
  entry,
  selectedLibrary,
  getCoverUrl,
  getFullCoverUrl,
  onEntryChanged,
  onTitleChanged,
  onPlayFile,
  onPlayInteractive,
  onNavigateToPerson,
  onSelectGenre,
}: {
  entry: MediaEntry;
  selectedLibrary: Library;
  getCoverUrl: (filePath: string) => string;
  getFullCoverUrl: (filePath: string) => string;
  onEntryChanged: () => void;
  onTitleChanged: (entryId: number, newTitle: string) => void;
  onPlayFile?: (path: string, title: string, opts?: { watch?: { kind: "movie" | "episode"; id: number }; startSecs?: number }) => void | Promise<void>;
  onPlayInteractive?: (args: { libraryId: string; entryId: number; title: string; fresh?: boolean }) => void;
  onNavigateToPerson?: (person: PersonInfo, role: PersonRole) => void;
  onSelectGenre?: (libraryId: string, genre: string) => void;
}) {
  const [detail, setDetail] = useState<MovieDetail | null>(null);
  const [slowPlay, runSlowPlay] = useSlowAction();
  const [editing, setEditing] = useState(false);
  const [draft, setDraft] = useState<MovieDetailUpdate>({});
  const [saving, setSaving] = useState(false);
  const [tmdbDialogOpen, setTmdbDialogOpen] = useState(false);
  const [coversOpen, setCoversOpen] = useState(false);
  const [backdropDialogOpen, setBackdropDialogOpen] = useState(false);
  const [extrasOpen, setExtrasOpen] = useState(false);
  const [extrasCount, setExtrasCount] = useState(0);
  const [ratings, setRatings] = useState<RatingInfo[]>([]);
  const [omdbEnabled, setOmdbEnabled] = useState(false);
  const [watch, setWatch] = useState<WatchState | null>(null);
  // Cast member whose character name is being edited (right-click on a cast card).
  const [characterEditFor, setCharacterEditFor] = useState<CastInfo | null>(null);
  // Entry id everything below has finished loading for. Render is gated on it so
  // the page appears in one piece instead of sections popping in one by one.
  const [loadedId, setLoadedId] = useState<number | null>(null);
  // A server library's movie is the server's: played and marked watched
  // here, not edited, matched or re-covered.
  const serverLibrary = useServerLibrary();

  // Watch indicators refresh when the player closes — that's when the
  // session's progress recording has settled.
  useEffect(() => {
    const refresh = () => {
      invoke<WatchState>("get_watch_state", { entryId: entry.id })
        .then(setWatch)
        .catch(() => {});
    };
    window.addEventListener("waverunner:player-closed", refresh);
    // Also when watch state changed underneath (a server's marks arrived).
    window.addEventListener("waverunner:watch-synced", refresh);
    return () => {
      window.removeEventListener("waverunner:player-closed", refresh);
      window.removeEventListener("waverunner:watch-synced", refresh);
    };
  }, [entry.id]);

  useEffect(() => {
    let cancelled = false;
    (async () => {
      const [extras, cachedRatings, settings, d, w] = await Promise.all([
        invoke<unknown[]>("get_extras", { entryId: entry.id }).catch(() => [] as unknown[]),
        // Cached ratings only — fetching is always explicit (context menu / bulk match).
        invoke<RatingInfo[]>("get_ratings", { entryId: entry.id }).catch(() => [] as RatingInfo[]),
        invoke<Record<string, string>>("get_settings").catch(() => ({} as Record<string, string>)),
        invoke<MovieDetail | null>("get_movie_detail", { entryId: entry.id }).catch((e) => {
          console.error("Failed to load movie detail:", e);
          return null;
        }),
        invoke<WatchState>("get_watch_state", { entryId: entry.id }).catch(() => null),
      ]);
      // Decode the hero backdrop before the gate opens so it paints with the page.
      if (d?.backdrop) {
        try {
          const img = new Image();
          img.src = convertFileSrc(d.backdrop);
          await img.decode();
        } catch { /* paint will decode it instead */ }
      }
      if (cancelled) return;
      setExtrasCount(extras.length);
      setRatings(cachedRatings);
      setOmdbEnabled(settings["omdb_enabled"] === "true");
      setDetail(d);
      setWatch(w);
      setLoadedId(entry.id);
    })();
    return () => {
      cancelled = true;
    };
  }, [entry.id]);

  const fetchRatings = useCallback(async () => {
    try {
      const fetched = await invoke<RatingInfo[]>("fetch_ratings", { entryId: entry.id });
      setRatings(fetched);
      if (fetched.length > 0) toast.success("Ratings updated");
      else toast.info("No ratings found");
    } catch (e) {
      toast.error(String(e));
    }
  }, [entry.id]);

  // Re-fetch after saves / TMDB applies — initial load happens in the combined effect above.
  const loadDetail = useCallback(async () => {
    try {
      const d = await invoke<MovieDetail>("get_movie_detail", {
        entryId: entry.id,
      });
      setDetail(d);
    } catch (e) {
      console.error("Failed to load movie detail:", e);
    }
  }, [entry.id]);

  const [ratingsDraft, setRatingsDraft] = useState<Record<string, string>>({});
  const startEditing = () => {
    setRatingsDraft(ratingsToDraft(ratings));
    setDraft({
      title: entry.title,
      release_date: detail?.release_date ?? entry.year ?? "",
      tmdb_id: detail?.tmdb_id ?? null,
      imdb_id: detail?.imdb_id ?? null,
      rotten_tomatoes_id: detail?.rotten_tomatoes_id ?? null,
      plot: detail?.plot ?? null,
      tagline: detail?.tagline ?? null,
      runtime: detail?.runtime ?? null,
      maturity_rating: detail?.maturity_rating ?? null,
      genres: detail?.genres ?? [],
      directors: detail?.directors.map((d: { name: string }) => d.name) ?? [],
      cast: detail?.cast.map((c: { name: string; role: string | null }) => ({ name: c.name, role: c.role, tmdb_id: null, profile_path: null })) ?? [],
      composers: detail?.composers.map((p: { name: string }) => p.name) ?? [],
      studios: detail?.studios ?? [],
      keywords: detail?.keywords ?? [],
    });
    setEditing(true);
  };

  const saveDetail = async () => {
    setSaving(true);
    try {
      await invoke("update_movie_detail", {
        entryId: entry.id,
        detail: draft,
      });
      await invoke("set_manual_ratings", { entryId: entry.id, ratings: draftToRatings(ratingsDraft) });
      await loadDetail();
      setRatings(await invoke<RatingInfo[]>("get_ratings", { entryId: entry.id }).catch(() => [] as RatingInfo[]));
      if (draft.title && draft.title !== entry.title) {
        onTitleChanged(entry.id, draft.title);
      }
      onEntryChanged();
      setEditing(false);
    } catch (e) {
      console.error("Failed to save movie detail:", e);
      toast.error(String(e));
    } finally {
      setSaving(false);
    }
  };

  const coverPath = getDisplayCover(entry);
  const coverSrc = useProgressiveCover(
    coverPath ? getCoverUrl(coverPath) : null,
    coverPath ? getFullCoverUrl(coverPath) : null,
  );

  const updateDraft = (field: keyof MovieDetailUpdate, value: unknown) => {
    setDraft((prev: MovieDetailUpdate) => ({ ...prev, [field]: value }));
  };

  const updateListField = (field: keyof MovieDetailUpdate, value: string) => {
    updateDraft(field, value.split(",").map((s) => s.trim()).filter(Boolean));
  };

  // One menu shared by the cover image and the hero/content area — identical
  // items. Grouped: watch → artwork → metadata → destructive.
  const detailMenuItems = () => (
    <>
      {extrasCount > 0 && (
        <>
          <ContextMenuItem onClick={() => setExtrasOpen(true)}>
            <Clapperboard size={14} />
            View extras
          </ContextMenuItem>
          <ContextMenuSeparator />
        </>
      )}
      <CoversMenuItem onOpen={() => setCoversOpen(true)} />
      {/* A server library's artwork and details are the server's: nothing
          here picks, edits or matches them. Watched stays — it is this
          app's own record. */}
      {!serverLibrary && (
        <>
          <ContextMenuItem onClick={() => setBackdropDialogOpen(true)}>
            <ImageIcon size={14} />
            Backdrops
          </ContextMenuItem>
          <ContextMenuSeparator />
          <ContextMenuItem onClick={startEditing}>
            <Pencil size={14} />
            Edit
          </ContextMenuItem>
          <ContextMenuItem onClick={() => setTmdbDialogOpen(true)}>
            <Film size={14} />
            {detail?.tmdb_id ? "Rematch TMDB" : "Match TMDB"}
          </ContextMenuItem>
          {omdbEnabled && (
            <ContextMenuItem onClick={fetchRatings}>
              <RefreshCw size={14} />
              Get ratings
            </ContextMenuItem>
          )}
        </>
      )}
      {/* Watched is the default; flagged-unwatched and in-progress titles
          offer Mark watched. */}
      {(() => {
        const offerWatched = watch
          ? watch.unwatched || watch.position_secs != null
          : entry.unwatched || entry.has_progress;
        return (
          <ContextMenuItem
            onClick={async () => {
              try {
                await invoke("mark_watched", { kind: "movie", id: entry.id, watched: offerWatched });
                setWatch(await invoke<WatchState>("get_watch_state", { entryId: entry.id }));
                onEntryChanged();
              } catch (e) {
                toast.error(String(e));
              }
            }}
          >
            {offerWatched ? <Eye size={14} /> : <EyeOff size={14} />}
            {offerWatched ? "Mark watched" : "Mark unwatched"}
          </ContextMenuItem>
        );
      })()}
      {entry.interactive && (
        <ContextMenuItem
          onClick={async () => {
            try {
              await invoke("reset_interactive_story", { entryId: entry.id });
              setWatch(await invoke<WatchState>("get_watch_state", { entryId: entry.id }));
              toast.success("Story reset — the next playthrough starts fresh");
            } catch (e) {
              toast.error(String(e));
            }
          }}
        >
          <RotateCcw size={14} />
          Reset story
        </ContextMenuItem>
      )}
    </>
  );

  // Everything or nothing: a blank frame beats sections trickling in.
  if (loadedId !== entry.id) return null;

  return (
    <div className="relative isolate flex flex-wrap gap-8 p-6">
      {/* Hero backdrop: real backdrop art when one is downloaded; otherwise the
          cover blurred and washed out. Both fade into the page background. */}
      {(detail?.backdrop || coverSrc) && (
        // -inset-x-4/-top-4 cancel the scroll container's p-4 so the wash reaches the section borders.
        <div aria-hidden className="pointer-events-none absolute -inset-x-4 -top-4 -z-10 h-[490px] overflow-hidden">
          {detail?.backdrop ? (
            // Anchored 25% from the top: center-crop beheads top-composed art,
            // a hard top-anchor surfaces letterbox bars — upper-quarter splits it.
            <img src={convertFileSrc(detail.backdrop)} alt="" className="absolute inset-0 h-full w-full object-cover object-[50%_25%] opacity-15" />
          ) : (
            // Oversized by the blur radius (64px) on every side so the blur's
            // transparent falloff lands outside the visible box.
            <img src={coverSrc!} alt="" className="absolute -left-16 -top-16 h-[calc(100%+8rem)] w-[calc(100%+8rem)] max-w-none object-cover opacity-25 blur-3xl" />
          )}
          {/* via-35%: pulling the midpoint up stretches the fade-to-solid over
              the lower two-thirds of the band for a longer, cleaner falloff */}
          <div className="absolute inset-0 bg-linear-to-b from-transparent via-background/60 via-35% to-background" />
        </div>
      )}
      {coverSrc && (
        <ContextMenu>
          <ContextMenuTrigger
            render={
              <img
                src={coverSrc}
                alt={entry.title}
                className="h-auto max-h-[500px] w-auto shrink-0 rounded-lg object-contain shadow-2xl ring-1 ring-foreground/10"
              />
            }
          />
          <ContextMenuContent>{detailMenuItems()}</ContextMenuContent>
        </ContextMenu>
      )}
      <ContextMenu>
        <ContextMenuTrigger render={<div className="@container flex min-w-0 flex-1 flex-col gap-4" />}>
        <div className="flex items-start justify-between gap-4">
          <div className="min-w-0">
            {editing ? (
              <div className="flex flex-col gap-2">
                <input
                  value={draft.title ?? ""}
                  onChange={(e) => updateDraft("title", e.target.value)}
                  className="rounded border border-input bg-transparent px-2 py-1 text-2xl font-bold outline-none"
                />
                <input
                  value={draft.release_date ?? ""}
                  onChange={(e) => updateDraft("release_date", e.target.value)}
                  placeholder="YYYY, YYYY-MM, or YYYY-MM-DD"
                  className="w-36 rounded border border-input bg-transparent px-2 py-1 text-sm outline-none"
                />
              </div>
            ) : (
              <>
                <h1 className="text-3xl font-bold">{entry.title}</h1>
                <div className="mt-1.5 flex flex-wrap items-center gap-x-2 gap-y-1 text-sm text-muted-foreground">
                  {(() => {
                    const dateDisplay = formatReleaseDate(detail?.release_date) ?? (entry.year && `${entry.year}${entry.end_year ? `–${entry.end_year}` : ""}`);
                    return dateDisplay && <span>{dateDisplay}</span>;
                  })()}
                  {detail?.runtime != null && (
                    <>
                      <span className="text-muted-foreground/50">·</span>
                      <span>{fmtRuntime(detail.runtime)}</span>
                    </>
                  )}
                  {detail?.maturity_rating && (
                    <span className="rounded border border-border px-1.5 py-px text-xs">
                      {detail.maturity_rating}
                    </span>
                  )}
                  {entry.interactive && (
                    <span
                      className="inline-flex items-center gap-1 rounded border border-primary/40 bg-primary/10 px-1.5 py-px text-xs font-medium text-primary"
                      title="Branching title — you make choices while it plays"
                    >
                      <GitBranch size={11} />
                      Interactive
                    </span>
                  )}
                </div>
                {detail?.tagline && (
                  <p className="mt-2 italic text-muted-foreground">{detail.tagline}</p>
                )}
                <RatingsLine ratings={ratings} />
              </>
            )}
          </div>
          {/* Stacks vertically when the info column runs tight (narrow window /
              wide cover) so the title isn't smushed by a long button row. */}
          <div className="flex shrink-0 gap-2 @max-xl:flex-col @max-xl:items-stretch">
            {(() => {
              const playMovie = async (startSecs?: number) => {
                try {
                  const path = await invoke<string>("get_movie_file_path", { libraryId: selectedLibrary.id, entryId: entry.id });
                  await onPlayFile?.(path, entry.title, { watch: { kind: "movie", id: entry.id }, startSecs });
                } catch (e) {
                  toast.error(String(e));
                }
              };
              if (entry.interactive) {
                const canResume = watch?.interactive_resume ?? false;
                return (
                  <>
                    <Button
                      size="sm"
                      onClick={() => onPlayInteractive?.({ libraryId: selectedLibrary.id, entryId: entry.id, title: entry.title, fresh: false })}
                    >
                      <Play size={14} />
                      {canResume ? "Resume" : "Play"}
                    </Button>
                    {canResume && (
                      <Button
                        size="sm"
                        variant="outline"
                        onClick={() => onPlayInteractive?.({ libraryId: selectedLibrary.id, entryId: entry.id, title: entry.title, fresh: true })}
                      >
                        Play from beginning
                      </Button>
                    )}
                  </>
                );
              }
              const resumePos = watch?.position_secs ?? null;
              return (
                <>
                  {/* The file lookup can wait on a sleeping drive: past
                      200ms the button says so (useSlowAction). */}
                  <Button size="sm" onClick={() => void runSlowPlay("play", () => playMovie(resumePos ?? undefined))}>
                    {slowPlay === "play" ? <Spinner className="size-3.5" /> : <Play size={14} />}
                    {resumePos != null ? `Resume from ${fmtClock(resumePos)}` : "Play"}
                  </Button>
                  {resumePos != null && (
                    <Button size="sm" variant="outline" onClick={() => void runSlowPlay("restart", () => playMovie(undefined))}>
                      {slowPlay === "restart" && <Spinner className="size-3.5" />}
                      Play from beginning
                    </Button>
                  )}
                </>
              );
            })()}
            {extrasCount > 0 && (
              <Button size="sm" variant="outline" onClick={() => setExtrasOpen(true)}>
                <Clapperboard size={14} />
                Extras ({extrasCount})
              </Button>
            )}
            {editing && (
              <>
                <Button size="sm" variant="outline" onClick={() => setEditing(false)} disabled={saving}>
                  Cancel
                </Button>
                <Button size="sm" onClick={saveDetail} disabled={saving}>
                  {saving ? "Saving..." : "Save"}
                </Button>
              </>
            )}
          </div>
        </div>

        {detail && !editing && (
          <div className="flex min-w-0 flex-col gap-5">
            {detail.genres.length > 0 && (
              <div className="flex flex-wrap gap-1.5">
                {detail.genres.map((g) => (
                  <button
                    key={g}
                    onClick={() => onSelectGenre?.(selectedLibrary.id, g)}
                    className="cursor-pointer rounded-full bg-secondary px-2.5 py-1 text-xs font-medium text-secondary-foreground ring-1 ring-transparent transition-all hover:bg-primary/15 hover:text-foreground hover:ring-primary/50"
                  >
                    {g}
                  </button>
                ))}
              </div>
            )}

            {detail.plot && <p className="text-sm leading-relaxed">{detail.plot}</p>}

            {/* The user's own note on the movie — below the plot, above the
                credits; the edit form above has its own fields. Not taken
                on a server library (nothing is kept there that the server
                doesn't hold). */}
            <NoteBlock kind="entry" subjectId={entry.id} subject={entry.title} editable={!serverLibrary} />

            {(detail.directors.length > 0 || detail.composers.length > 0) && (
              <div className="flex flex-wrap gap-x-12 gap-y-4">
                {detail.directors.length > 0 && (
                  <div className="flex flex-col gap-1.5">
                    <p className="text-xs font-semibold uppercase tracking-wide text-muted-foreground">
                      {detail.directors.length === 1 ? "Director" : "Directors"}
                    </p>
                    <div className="-mx-1.5 flex flex-wrap gap-1">
                      {detail.directors.map((d) => (
                        <CastCard
                          key={d.id}
                          person={{ ...d, role: null }}
                          className="w-28"
                          onClick={() => onNavigateToPerson?.(d, "director_creator")}
                        />
                      ))}
                    </div>
                  </div>
                )}
                {detail.composers.length > 0 && (
                  <div className="flex flex-col gap-1.5">
                    <p className="text-xs font-semibold uppercase tracking-wide text-muted-foreground">
                      {detail.composers.length === 1 ? "Composer" : "Composers"}
                    </p>
                    <div className="-mx-1.5 flex flex-wrap gap-1">
                      {detail.composers.map((c) => (
                        <CastCard
                          key={c.id}
                          person={{ ...c, role: null }}
                          className="w-28"
                          onClick={() => onNavigateToPerson?.(c, "composer")}
                        />
                      ))}
                    </div>
                  </div>
                )}
              </div>
            )}

          </div>
        )}

        {editing && (
          <div className="flex flex-col gap-3 text-sm">
            <EditField label="Tagline" value={draft.tagline ?? ""} onChange={(v) => updateDraft("tagline", v || null)} />
            <EditField label="Plot" value={draft.plot ?? ""} onChange={(v) => updateDraft("plot", v || null)} multiline />
            <EditField label="Runtime (min)" value={draft.runtime != null ? String(draft.runtime) : ""} onChange={(v) => updateDraft("runtime", v ? Number(v) : null)} />
            <EditField label="Maturity Rating" value={draft.maturity_rating ?? ""} onChange={(v) => updateDraft("maturity_rating", v || null)} />
            <EditField label="Genres (comma-separated)" value={(draft.genres ?? []).join(", ")} onChange={(v) => updateListField("genres", v)} />
            <EditField label="Directors (comma-separated)" value={(draft.directors ?? []).join(", ")} onChange={(v) => updateListField("directors", v)} />
            <EditField label="Composers (comma-separated)" value={(draft.composers ?? []).join(", ")} onChange={(v) => updateListField("composers", v)} />
            <EditField label="Studios (comma-separated)" value={(draft.studios ?? []).join(", ")} onChange={(v) => updateListField("studios", v)} />
            <EditField label="Keywords (comma-separated)" value={(draft.keywords ?? []).join(", ")} onChange={(v) => updateListField("keywords", v)} />
            <EditField label="TMDB ID" value={draft.tmdb_id ?? ""} onChange={(v) => updateDraft("tmdb_id", v || null)} />
            <EditField label="IMDB ID" value={draft.imdb_id ?? ""} onChange={(v) => updateDraft("imdb_id", v || null)} />
            <EditField label="Rotten Tomatoes ID" value={draft.rotten_tomatoes_id ?? ""} onChange={(v) => updateDraft("rotten_tomatoes_id", v || null)} />
            <RatingsEditFields draft={ratingsDraft} onChange={(s, v) => setRatingsDraft((p) => ({ ...p, [s]: v }))} />
            <PeopleListEdit label="Cast" items={draft.cast ?? []} onChange={(items) => updateDraft("cast", items)} secondaryField="role" secondaryLabel="Role" />
          </div>
        )}
        </ContextMenuTrigger>
        <ContextMenuContent>{detailMenuItems()}</ContextMenuContent>
      </ContextMenu>
      {/* Full-width band below the hero row (w-full forces the wrap) */}
      {detail && !editing && (detail.cast.length > 0 || detail.studios.length > 0 || detail.tmdb_id || detail.imdb_id || detail.rotten_tomatoes_id) && (
        <div className="flex w-full min-w-0 flex-col gap-5">
          {detail.cast.length > 0 && (
            <CastBand cast={detail.cast} onNavigateToPerson={onNavigateToPerson} onEditCharacter={serverLibrary ? undefined : setCharacterEditFor} />
          )}

          {(detail.studios.length > 0 || detail.tmdb_id || detail.imdb_id || detail.rotten_tomatoes_id) && (
            <p className="text-xs text-muted-foreground/70">
              {[
                detail.studios.length > 0 ? detail.studios.join(", ") : null,
                detail.tmdb_id ? `TMDB ${detail.tmdb_id}` : null,
                detail.imdb_id ? `IMDB ${detail.imdb_id}` : null,
                detail.rotten_tomatoes_id ? `Rotten Tomatoes ${detail.rotten_tomatoes_id}` : null,
              ]
                .filter(Boolean)
                .join("  ·  ")}
            </p>
          )}
        </div>
      )}
      <ExtrasDialog
        open={extrasOpen}
        onOpenChange={setExtrasOpen}
        libraryId={selectedLibrary.id}
        entryId={entry.id}
        entryTitle={entry.title}
        isShow={false}
        onPlayFile={onPlayFile}
      />
      <TmdbMatchDialog
        open={tmdbDialogOpen}
        onOpenChange={setTmdbDialogOpen}
        entryId={entry.id}
        entryTitle={entry.title}
        entryYear={entry.year}
        currentDetail={detail}
        onApplied={() => { loadDetail(); onEntryChanged(); }}
      />
      <CoversDialog
        open={coversOpen}
        onOpenChange={setCoversOpen}
        target={{ kind: "entry", libraryId: selectedLibrary.id, entryId: entry.id, entryType: entry.entry_type, title: entry.title }}
        getCoverUrl={getFullCoverUrl}
        onChanged={() => { loadDetail(); onEntryChanged(); }}
      />
      <BackdropSelectDialog
        open={backdropDialogOpen}
        onOpenChange={setBackdropDialogOpen}
        libraryId={selectedLibrary.id}
        entryId={entry.id}
        entryType="movie"
        title={entry.title}
        getCoverUrl={getFullCoverUrl}
        onChanged={loadDetail}
      />
      <EditCharacterNameDialog
        open={characterEditFor !== null}
        onOpenChange={(o) => {
          if (!o) setCharacterEditFor(null);
        }}
        personId={characterEditFor?.id ?? null}
        personName={characterEditFor?.name ?? ""}
        target={{ entryId: entry.id, entryType: "movie", title: entry.title }}
        onSaved={() => { loadDetail(); onEntryChanged(); }}
      />
    </div>
  );
}

/** The episodes a show page has already scrolled to. */
const scrolledToFocus = new WeakSet<NonNullable<MediaEntry["focus_episode"]>>();

function ShowDetailPage({
  entry,
  selectedLibrary,
  getCoverUrl,
  getFullCoverUrl,
  onEntryChanged,
  onTitleChanged: _onTitleChanged,
  onPlayEpisode,
  onPlayFile,
  onNavigateToPerson,
  onSelectGenre,
  onAddToPlaylist,
}: {
  entry: MediaEntry;
  selectedLibrary: Library;
  getCoverUrl: (filePath: string) => string;
  getFullCoverUrl: (filePath: string) => string;
  onEntryChanged: () => void;
  onTitleChanged: (entryId: number, newTitle: string) => void;
  onPlayEpisode?: (args: { libraryId: string; showId: number; showTitle: string; startEpisodeId: number; startSecs?: number }) => void | Promise<void>;
  /** Plays a standalone file (used for extras — episodes go through onPlayEpisode). */
  onPlayFile?: (path: string, title: string) => void;
  onNavigateToPerson?: (person: PersonInfo, role: PersonRole) => void;
  onSelectGenre?: (libraryId: string, genre: string) => void;
  /** "Add to playlist" for the show, a season or one episode (the show and
   *  a season go in as their episodes). Absent where the library has no
   *  playlists. */
  onAddToPlaylist?: (item: { id: number; title: string; targets: PlaylistTarget[] }) => void;
}) {
  const [detail, setDetail] = useState<ShowDetail | null>(null);
  const [slowPlay, runSlowPlay] = useSlowAction();
  const [seasons, setSeasons] = useState<SeasonInfo[]>([]);
  const [selectedSeasonId, setSelectedSeasonId] = useState<number | null>(null);
  const [episodes, setEpisodes] = useState<EpisodeInfo[]>([]);
  const [tmdbDialogOpen, setTmdbDialogOpen] = useState(false);
  const [coversOpen, setCoversOpen] = useState(false);
  const [backdropDialogOpen, setBackdropDialogOpen] = useState(false);
  const [ratings, setRatings] = useState<RatingInfo[]>([]);
  const [omdbEnabled, setOmdbEnabled] = useState(false);
  const [extrasOpen, setExtrasOpen] = useState(false);
  const [extrasCount, setExtrasCount] = useState(0);
  const [seasonDetail, setSeasonDetail] = useState<SeasonDetailLocal | null>(null);
  const [episodeDetails, setEpisodeDetails] = useState<Map<number, EpisodeDetailLocal>>(new Map());
  const [expandedEpisodeId, setExpandedEpisodeId] = useState<number | null>(null);
  const [seasonTmdbLoading, setSeasonTmdbLoading] = useState(false);
  const [bulkEpisodesLoading, setBulkEpisodesLoading] = useState(false);
  const [episodeTmdbLoading, setEpisodeTmdbLoading] = useState<number | null>(null);
  const [bulkConfirmOpen, setBulkConfirmOpen] = useState(false);
  const [showEditing, setShowEditing] = useState(false);
  const [showDraft, setShowDraft] = useState<TmdbShowFieldSelection>({});
  const [showSaving, setShowSaving] = useState(false);
  const [seasonEditing, setSeasonEditing] = useState(false);
  const [seasonDraft, setSeasonDraft] = useState<TmdbSeasonFieldSelection>({});
  const [seasonSaving, setSeasonSaving] = useState(false);
  const [editingEpisodeId, setEditingEpisodeId] = useState<number | null>(null);
  const [episodeDraft, setEpisodeDraft] = useState<TmdbEpisodeFieldSelection>({});
  const [episodeSaving, setEpisodeSaving] = useState(false);
  // Cast member whose character name is being edited (right-click on a cast card).
  const [characterEditFor, setCharacterEditFor] = useState<CastInfo | null>(null);
  // Entry id everything below has finished loading for. Render is gated on it so
  // the page appears in one piece instead of sections popping in one by one.
  const [loadedId, setLoadedId] = useState<number | null>(null);
  // Opened for one of its episodes. Held from the first render of the show:
  // a refresh of its entry (after an edit, say) comes without it.
  const focusFor = useRef({ id: entry.id, episode: entry.focus_episode });
  if (focusFor.current.id !== entry.id || (entry.focus_episode && entry.focus_episode !== focusFor.current.episode)) {
    focusFor.current = { id: entry.id, episode: entry.focus_episode };
  }
  const focusEpisode = focusFor.current.episode;
  // A server library's show is the server's: played and marked watched
  // here, not edited, matched or re-covered.
  const serverLibrary = useServerLibrary();
  // Watch history: per-episode rows, the continue-watching target for the
  // header Play button, and the show's first episode (plain Play fallback).
  const [epWatch, setEpWatch] = useState<Map<number, EpisodeWatchInfo>>(new Map());
  const [continueTarget, setContinueTarget] = useState<ContinueTarget | null>(null);
  const [firstEpisodeId, setFirstEpisodeId] = useState<number | null>(null);
  const selectedSeason = seasons.find((s) => s.id === selectedSeasonId);

  const [episodeIds, setEpisodeIds] = useState<number[]>([]);
  const loadWatch = useCallback(async () => {
    try {
      const [rows, cont, flat] = await Promise.all([
        invoke<EpisodeWatchInfo[]>("get_show_watch", { showId: entry.id }),
        invoke<ContinueTarget | null>("get_show_continue", { showId: entry.id }),
        invoke<ShowEpisodeFlat[]>("get_show_episodes", { showId: entry.id }),
      ]);
      setEpWatch(new Map(rows.map((r) => [r.episode_id, r])));
      setContinueTarget(cont);
      setFirstEpisodeId(flat[0]?.episode_id ?? null);
      setEpisodeIds(flat.map((f) => f.episode_id));
    } catch {
      // Indicators degrade to absent.
    }
  }, [entry.id]);

  // Refresh indicators when the player closes (progress has settled by then).
  useEffect(() => {
    const refresh = () => {
      loadWatch();
    };
    window.addEventListener("waverunner:player-closed", refresh);
    // Also when watch state changed underneath (a server's marks arrived).
    window.addEventListener("waverunner:watch-synced", refresh);
    return () => {
      window.removeEventListener("waverunner:player-closed", refresh);
      window.removeEventListener("waverunner:watch-synced", refresh);
    };
  }, [loadWatch]);

  const loadDetail = useCallback(async () => {
    try {
      const d = await invoke<ShowDetail>("get_show_detail", {
        showId: entry.id,
      });
      setDetail(d);
    } catch (e) {
      console.error("Failed to load show detail:", e);
    }
  }, [entry.id]);

  const fetchRatings = useCallback(async () => {
    try {
      const fetched = await invoke<RatingInfo[]>("fetch_ratings", { entryId: entry.id });
      setRatings(fetched);
      if (fetched.length > 0) toast.success("Ratings updated");
      else toast.info("No ratings found");
    } catch (e) {
      toast.error(String(e));
    }
  }, [entry.id]);

  const loadSeasonDetail = useCallback(async (seasonId: number) => {
    try {
      const d = await invoke<SeasonDetailLocal>("get_season_detail_local", {
        seasonId,
      });
      setSeasonDetail(d);
    } catch (e) {
      console.error("Failed to load season detail:", e);
    }
  }, []);

  const loadEpisodeDetail = useCallback(async (episodeId: number) => {
    try {
      const d = await invoke<EpisodeDetailLocal>("get_episode_detail_local", {
        episodeId,
      });
      setEpisodeDetails((prev) => new Map(prev).set(episodeId, d));
    } catch (e) {
      console.error("Failed to load episode detail:", e);
    }
  }, []);

  useEffect(() => {
    // One combined load — detail, seasons, extras, and the first season's
    // episodes — applied in a single render. The page render is gated on
    // loadedId so nothing trickles in section by section.
    let cancelled = false;
    (async () => {
      const [d, s, extras, cachedRatings, settings] = await Promise.all([
        invoke<ShowDetail | null>("get_show_detail", { showId: entry.id }).catch((e) => {
          console.error("Failed to load show detail:", e);
          return null;
        }),
        invoke<SeasonInfo[]>("get_show_seasons", { showId: entry.id }).catch((e) => {
          console.error("Failed to load seasons:", e);
          return [] as SeasonInfo[];
        }),
        invoke<unknown[]>("get_extras", { entryId: entry.id }).catch(() => [] as unknown[]),
        // Cached ratings only — fetching is always explicit (context menu / bulk match).
        invoke<RatingInfo[]>("get_ratings", { entryId: entry.id }).catch(() => [] as RatingInfo[]),
        invoke<Record<string, string>>("get_settings").catch(() => ({} as Record<string, string>)),
      ]);
      let sd: SeasonDetailLocal | null = null;
      let eps: EpisodeInfo[] = [];
      let focused: EpisodeDetailLocal | null = null;
      const season = s.find((x) => x.id === focusEpisode?.season_id) ?? s[0];
      if (season) {
        try {
          [sd, eps, focused] = await Promise.all([
            invoke<SeasonDetailLocal>("get_season_detail_local", { seasonId: season.id }),
            invoke<EpisodeInfo[]>("get_season_episodes", { seasonId: season.id }),
            focusEpisode
              ? invoke<EpisodeDetailLocal>("get_episode_detail_local", { episodeId: focusEpisode.episode_id }).catch(
                  () => null,
                )
              : null,
          ]);
        } catch (e) {
          console.error("Failed to load season:", e);
        }
      }
      // Decode the hero backdrop before the gate opens so it paints with the page.
      if (d?.backdrop) {
        try {
          const img = new Image();
          img.src = convertFileSrc(d.backdrop);
          await img.decode();
        } catch { /* paint will decode it instead */ }
      }
      if (cancelled) return;
      setDetail(d);
      setSeasons(s);
      setExtrasCount(extras.length);
      setRatings(cachedRatings);
      setOmdbEnabled(settings["omdb_enabled"] === "true");
      setSelectedSeasonId(season?.id ?? null);
      setSeasonDetail(sd);
      setEpisodes(eps);
      setEpisodeDetails(new Map(focused && focusEpisode ? [[focusEpisode.episode_id, focused]] : []));
      setExpandedEpisodeId(focused && focusEpisode ? focusEpisode.episode_id : null);
      setLoadedId(entry.id);
      loadWatch();
    })();
    return () => {
      cancelled = true;
    };
  }, [entry.id, focusEpisode, loadWatch]);

  // Bring the episode the page was opened for into view, once: Back to the
  // page restores where it was left instead.
  const focusedRowRef = useRef<HTMLDivElement | null>(null);
  useLayoutEffect(() => {
    if (loadedId !== entry.id || !focusEpisode || scrolledToFocus.has(focusEpisode)) return;
    if (!focusedRowRef.current) return;
    scrolledToFocus.add(focusEpisode);
    focusedRowRef.current.scrollIntoView({ block: "center" });
  }, [loadedId, entry.id, focusEpisode]);

  // Pill click: keep the old season on screen and swap everything in one render
  // once both queries land — clearing eagerly (or setting the two results
  // separately) causes a visible two-phase jump when switching seasons. The
  // request counter keeps a slow response from clobbering a faster later click.
  const seasonReqRef = useRef(0);
  const selectSeason = useCallback(async (seasonId: number) => {
    setSelectedSeasonId(seasonId);
    const req = ++seasonReqRef.current;
    try {
      const [d, eps] = await Promise.all([
        invoke<SeasonDetailLocal>("get_season_detail_local", { seasonId }),
        invoke<EpisodeInfo[]>("get_season_episodes", { seasonId }),
      ]);
      if (seasonReqRef.current !== req) return;
      setSeasonDetail(d);
      setEpisodes(eps);
      setEpisodeDetails(new Map());
      setExpandedEpisodeId(null);
    } catch (e) {
      console.error("Failed to load season:", e);
    }
  }, []);

  const handleSeasonTmdb = useCallback(async () => {
    if (!detail?.tmdb_id || !selectedSeason || selectedSeason.season_number == null) return;
    setSeasonTmdbLoading(true);
    try {
      const tmdbSeason = await invoke<TmdbSeasonDetail>("get_tmdb_season_detail", {
        tmdbId: Number(detail.tmdb_id),
        seasonNumber: selectedSeason.season_number,
      });
      const fields: TmdbSeasonFieldSelection = {};
      if (tmdbSeason.overview) fields.plot = tmdbSeason.overview;
      if (tmdbSeason.credits?.cast && tmdbSeason.credits.cast.length > 0) {
        fields.cast = tmdbSeason.credits.cast.map((c) => ({
          name: c.name,
          role: c.character ?? null,
          tmdb_id: c.id,
          profile_path: c.profile_path,
        }));
      }
      // Any season-level director gets fanned out to every episode in the season by the backend.
      if (tmdbSeason.credits?.crew) {
        const directors = tmdbSeason.credits.crew
          .filter((c) => c.job === "Director")
          .map((c) => ({ name: c.name, tmdb_id: c.id, profile_path: c.profile_path }));
        if (directors.length > 0) fields.season_director = directors;
      }
      await invoke("apply_tmdb_season_metadata", {
        seasonId: selectedSeason.id,
        fields,
      });
      toast.success("Season metadata populated from TMDB");
      loadSeasonDetail(selectedSeason.id);
    } catch (e) {
      toast.error(String(e));
    } finally {
      setSeasonTmdbLoading(false);
    }
  }, [detail, selectedSeason, loadSeasonDetail]);

  // The episode list itself carries plot/runtime now, so anything that writes
  // episode metadata must reload it (not just the per-episode detail cache).
  const reloadEpisodes = useCallback(async () => {
    if (selectedSeasonId == null) return;
    try {
      setEpisodes(await invoke<EpisodeInfo[]>("get_season_episodes", { seasonId: selectedSeasonId }));
    } catch {
      // keep showing the stale list
    }
  }, [selectedSeasonId]);

  const handleBulkEpisodes = useCallback(async () => {
    if (!detail?.tmdb_id || !selectedSeason || selectedSeason.season_number == null) return;
    setBulkConfirmOpen(false);
    setBulkEpisodesLoading(true);
    try {
      const count = await invoke<number>("apply_tmdb_season_episodes", {
        seasonId: selectedSeason.id,
        tmdbId: Number(detail.tmdb_id),
        seasonNumber: selectedSeason.season_number,
      });
      toast.success(`Populated ${count} episode(s) from TMDB`);
      // Reload episode details
      setEpisodeDetails(new Map());
      setExpandedEpisodeId(null);
      reloadEpisodes();
      onEntryChanged();
    } catch (e) {
      toast.error(String(e));
    } finally {
      setBulkEpisodesLoading(false);
    }
  }, [detail, selectedSeason, selectedLibrary.id, onEntryChanged, reloadEpisodes]);

  // `source` overrides which TMDB season/episode the metadata is pulled FROM,
  // for the case where TMDB files content differently than the local layout
  // (e.g. a special the user keeps in Specials but TMDB lists inline). The local
  // episode is untouched structurally — only its metadata fields get written.
  const handleEpisodeTmdb = useCallback(async (ep: EpisodeInfo, source?: { season: number; episode: number }) => {
    const srcSeason = source?.season ?? selectedSeason?.season_number ?? null;
    const srcEpisode = source?.episode ?? ep.episode_number ?? null;
    if (!detail?.tmdb_id || srcSeason == null || srcEpisode == null) return;
    setEpisodeTmdbLoading(ep.id);
    try {
      const tmdbEp = await invoke<TmdbEpisodeDetail>("get_tmdb_episode_detail", {
        tmdbId: Number(detail.tmdb_id),
        seasonNumber: srcSeason,
        episodeNumber: srcEpisode,
      });
      const fields: TmdbEpisodeFieldSelection = {};
      if (tmdbEp.name) fields.title = tmdbEp.name;
      if (tmdbEp.overview) fields.plot = tmdbEp.overview;
      if (tmdbEp.runtime) fields.runtime = tmdbEp.runtime;
      if (tmdbEp.air_date) fields.release_date = tmdbEp.air_date;
      if (tmdbEp.guest_stars && tmdbEp.guest_stars.length > 0) {
        fields.cast = tmdbEp.guest_stars.map((c) => ({
          name: c.name,
          role: c.character ?? null,
          tmdb_id: c.id,
          profile_path: c.profile_path,
        }));
      }
      if (tmdbEp.crew && tmdbEp.crew.length > 0) {
        const directors = tmdbEp.crew
          .filter((c) => c.job === "Director")
          .map((c) => ({ name: c.name, tmdb_id: c.id, profile_path: c.profile_path }));
        const composers = tmdbEp.crew
          .filter((c) => c.job === "Composer" || c.job === "Original Music Composer")
          .map((c) => ({ name: c.name, tmdb_id: c.id, profile_path: c.profile_path }));
        if (directors.length > 0) fields.director = directors;
        if (composers.length > 0) fields.composer = composers;
      }
      await invoke("apply_tmdb_episode_metadata", {
        episodeId: ep.id,
        fields,
      });
      toast.success(source
        ? `Populated from TMDB S${srcSeason} E${srcEpisode}`
        : `Episode ${ep.episode_number} metadata populated`);
      loadEpisodeDetail(ep.id);
      reloadEpisodes();
      onEntryChanged();
    } catch (e) {
      toast.error(String(e));
    } finally {
      setEpisodeTmdbLoading(null);
    }
  }, [detail, selectedSeason, loadEpisodeDetail, onEntryChanged, reloadEpisodes]);

  // "Fetch from a specific TMDB episode" — pick which TMDB episode to pull from.
  const [tmdbSourceFor, setTmdbSourceFor] = useState<EpisodeInfo | null>(null);
  const openTmdbSource = useCallback((ep: EpisodeInfo) => setTmdbSourceFor(ep), []);

  const [showRaterDraft, setShowRaterDraft] = useState<{ imdb_id: string; rt_id: string }>({ imdb_id: "", rt_id: "" });
  const [ratingsDraft, setRatingsDraft] = useState<Record<string, string>>({});
  const startEditShow = useCallback(() => {
    if (!detail) return;
    setSeasonEditing(false);
    setEditingEpisodeId(null);
    setShowRaterDraft({ imdb_id: detail.imdb_id ?? "", rt_id: detail.rotten_tomatoes_id ?? "" });
    setRatingsDraft(ratingsToDraft(ratings));
    setShowDraft({
      plot: detail.plot ?? "",
      tagline: detail.tagline ?? "",
      maturity_rating: detail.maturity_rating ?? "",
      genres: [...detail.genres],
      creators: detail.creators.map((p) => ({ name: p.name, tmdb_id: null, profile_path: null })),
      cast: detail.cast.map((c) => ({ name: c.name, role: c.role, tmdb_id: null, profile_path: null })),
      composers: detail.composers.map((p) => ({ name: p.name, tmdb_id: null, profile_path: null })),
      studios: [...detail.studios],
      keywords: [...detail.keywords],
    });
    setShowEditing(true);
  }, [detail, ratings]);

  const saveShow = useCallback(async () => {
    setShowSaving(true);
    try {
      await invoke("apply_tmdb_show_metadata", {
        showId: entry.id,
        fields: showDraft,
      });
      await invoke("set_rater_ids", {
        entryId: entry.id,
        imdbId: showRaterDraft.imdb_id.trim() || null,
        rtId: showRaterDraft.rt_id.trim() || null,
      });
      await invoke("set_manual_ratings", { entryId: entry.id, ratings: draftToRatings(ratingsDraft) });
      await loadDetail();
      setRatings(await invoke<RatingInfo[]>("get_ratings", { entryId: entry.id }).catch(() => [] as RatingInfo[]));
      onEntryChanged();
      setShowEditing(false);
    } catch (e) {
      toast.error(String(e));
    } finally {
      setShowSaving(false);
    }
  }, [selectedLibrary.id, entry.id, showDraft, showRaterDraft, ratingsDraft, loadDetail, onEntryChanged]);

  const startEditSeason = useCallback(() => {
    if (!seasonDetail) return;
    setShowEditing(false);
    setEditingEpisodeId(null);
    setSeasonDraft({
      plot: seasonDetail.plot ?? "",
      cast: seasonDetail.cast.map((c) => ({ name: c.name, role: c.role, tmdb_id: null, profile_path: null })),
    });
    setSeasonEditing(true);
  }, [seasonDetail]);

  const saveSeason = useCallback(async () => {
    if (!selectedSeason) return;
    setSeasonSaving(true);
    try {
      await invoke("apply_tmdb_season_metadata", {
        seasonId: selectedSeason.id,
        fields: seasonDraft,
      });
      loadSeasonDetail(selectedSeason.id);
      setSeasonEditing(false);
    } catch (e) {
      toast.error(String(e));
    } finally {
      setSeasonSaving(false);
    }
  }, [selectedLibrary.id, selectedSeason, seasonDraft, loadSeasonDetail]);

  const startEditEpisode = useCallback((ep: EpisodeInfo) => {
    setShowEditing(false);
    setSeasonEditing(false);
    const d = episodeDetails.get(ep.id);
    setEpisodeDraft({
      title: ep.title,
      plot: d?.plot ?? "",
      runtime: d?.runtime ?? undefined,
      release_date: d?.release_date ?? "",
      cast: d?.cast.map((c) => ({ name: c.name, role: c.role, tmdb_id: null, profile_path: null })) ?? [],
      director: d?.directors.map((p) => ({ name: p.name, tmdb_id: null, profile_path: null })) ?? [],
      composer: d?.composers.map((p) => ({ name: p.name, tmdb_id: null, profile_path: null })) ?? [],
    });
    setEditingEpisodeId(ep.id);
  }, [episodeDetails]);

  const saveEpisode = useCallback(async () => {
    if (editingEpisodeId == null) return;
    setEpisodeSaving(true);
    try {
      await invoke("apply_tmdb_episode_metadata", {
        episodeId: editingEpisodeId,
        fields: episodeDraft,
      });
      loadEpisodeDetail(editingEpisodeId);
      reloadEpisodes();
      onEntryChanged();
      setEditingEpisodeId(null);
    } catch (e) {
      toast.error(String(e));
    } finally {
      setEpisodeSaving(false);
    }
  }, [selectedLibrary.id, editingEpisodeId, episodeDraft, loadEpisodeDetail, onEntryChanged, reloadEpisodes]);

  const toggleEpisode = useCallback((epId: number) => {
    if (expandedEpisodeId === epId) {
      setExpandedEpisodeId(null);
    } else {
      setExpandedEpisodeId(epId);
      if (!episodeDetails.has(epId)) {
        loadEpisodeDetail(epId);
      }
    }
  }, [expandedEpisodeId, episodeDetails, loadEpisodeDetail]);

  const coverPath = getDisplayCover(entry);
  const coverSrc = useProgressiveCover(
    coverPath ? getCoverUrl(coverPath) : null,
    coverPath ? getFullCoverUrl(coverPath) : null,
  );
  const hasTmdb = !!detail?.tmdb_id;
  const canSeasonTmdb = hasTmdb && selectedSeason?.season_number != null;

  const seasonLabel = (s: SeasonInfo) =>
    s.season_number === 0 ? "Specials" : s.season_number != null ? `Season ${s.season_number}` : s.title;

  // A whole season into a playlist, as its episodes in order (its pill's
  // menu and its header band's).
  const addSeasonToPlaylist = (s: SeasonInfo) =>
    onAddToPlaylist?.({
      id: s.id,
      title: `${entry.title} — ${seasonLabel(s)}`,
      targets: [{ kind: "season", id: s.id }],
    });

  // "Add to playlist" for one episode (its row's menu and its panel's).
  const episodePlaylistItem = (ep: EpisodeInfo) =>
    onAddToPlaylist && (
      <ContextMenuItem
        onClick={() => onAddToPlaylist({ id: ep.id, title: ep.title, targets: [{ kind: "episode", id: ep.id }] })}
      >
        <ListPlus size={14} />
        Add to playlist
      </ContextMenuItem>
    );

  // One menu shared by the cover image and the hero/content area — identical
  // items. Grouped: watch → artwork → metadata → destructive.
  const detailMenuItems = () => (
    <>
      {extrasCount > 0 && (
        <>
          <ContextMenuItem onClick={() => setExtrasOpen(true)}>
            <Clapperboard size={14} />
            View extras
          </ContextMenuItem>
          <ContextMenuSeparator />
        </>
      )}
      <CoversMenuItem onOpen={() => setCoversOpen(true)} />
      {/* The whole show, as its episodes in play order. */}
      {onAddToPlaylist && (
        <ContextMenuItem
          disabled={episodeIds.length === 0}
          onClick={() => onAddToPlaylist({ id: entry.id, title: entry.title, targets: [{ kind: "show", id: entry.id }] })}
        >
          <ListPlus size={14} />
          Add show to playlist
        </ContextMenuItem>
      )}
      {/* A server library's artwork and details are the server's (see the
          movie page). */}
      {!serverLibrary && (
        <>
          <ContextMenuItem onClick={() => setBackdropDialogOpen(true)}>
            <ImageIcon size={14} />
            Backdrops
          </ContextMenuItem>
          <ContextMenuSeparator />
          <ContextMenuItem onClick={startEditShow} disabled={!detail}>
            <Pencil size={14} />
            Edit
          </ContextMenuItem>
          <ContextMenuItem onClick={() => setTmdbDialogOpen(true)}>
            <Film size={14} />
            {detail?.tmdb_id ? "Rematch TMDB" : "Match TMDB"}
          </ContextMenuItem>
          {omdbEnabled && (
            <ContextMenuItem onClick={fetchRatings}>
              <RefreshCw size={14} />
              Get ratings
            </ContextMenuItem>
          )}
        </>
      )}
      {(() => {
        // Show-wide toggle. Fully flagged OR partway through (some episodes
        // watched/in progress, not all watched) offers Mark watched; an
        // untouched or fully watched show offers Mark unwatched.
        const allUnwatched =
          episodeIds.length > 0 &&
          episodeIds.every((id) => {
            const w = epWatch.get(id);
            return !!w && !w.watched && w.position_secs == null;
          });
        const watchedCount = episodeIds.filter((id) => epWatch.get(id)?.watched).length;
        const anyProgress = episodeIds.some((id) => {
          const w = epWatch.get(id);
          return !!w && (w.watched || w.position_secs != null);
        });
        const offerWatched = allUnwatched || (anyProgress && watchedCount < episodeIds.length);
        return (
          <ContextMenuItem
            disabled={episodeIds.length === 0}
            onClick={async () => {
              try {
                await invoke("mark_show_watched", { showId: entry.id, watched: offerWatched });
                loadWatch();
                onEntryChanged();
              } catch (e) {
                toast.error(String(e));
              }
            }}
          >
            {offerWatched ? <Eye size={14} /> : <EyeOff size={14} />}
            {offerWatched ? "Mark show watched" : "Mark show unwatched"}
          </ContextMenuItem>
        );
      })()}
    </>
  );

  // Everything or nothing: a blank frame beats sections trickling in.
  if (loadedId !== entry.id) return null;

  return (
    <div className="relative isolate flex flex-wrap gap-8 p-6">
      {/* Hero backdrop: real backdrop art when one is downloaded; otherwise the
          cover blurred and washed out. Both fade into the page background. */}
      {(detail?.backdrop || coverSrc) && (
        // -inset-x-4/-top-4 cancel the scroll container's p-4 so the wash reaches the section borders.
        <div aria-hidden className="pointer-events-none absolute -inset-x-4 -top-4 -z-10 h-[490px] overflow-hidden">
          {detail?.backdrop ? (
            // Anchored 25% from the top: center-crop beheads top-composed art,
            // a hard top-anchor surfaces letterbox bars — upper-quarter splits it.
            <img src={convertFileSrc(detail.backdrop)} alt="" className="absolute inset-0 h-full w-full object-cover object-[50%_25%] opacity-15" />
          ) : (
            // Oversized by the blur radius (64px) on every side so the blur's
            // transparent falloff lands outside the visible box.
            <img src={coverSrc!} alt="" className="absolute -left-16 -top-16 h-[calc(100%+8rem)] w-[calc(100%+8rem)] max-w-none object-cover opacity-25 blur-3xl" />
          )}
          {/* via-35%: pulling the midpoint up stretches the fade-to-solid over
              the lower two-thirds of the band for a longer, cleaner falloff */}
          <div className="absolute inset-0 bg-linear-to-b from-transparent via-background/60 via-35% to-background" />
        </div>
      )}
      {coverSrc && (
        <ContextMenu>
          <ContextMenuTrigger
            render={
              <img
                src={coverSrc}
                alt={entry.title}
                className="h-auto max-h-[500px] w-auto shrink-0 rounded-lg object-contain shadow-2xl ring-1 ring-foreground/10"
              />
            }
          />
          <ContextMenuContent>{detailMenuItems()}</ContextMenuContent>
        </ContextMenu>
      )}
      <ContextMenu>
        <ContextMenuTrigger render={<div className="@container flex min-w-0 flex-1 flex-col gap-4" />}>
        <div className="flex items-start justify-between gap-4">
          <div className="min-w-0">
            <h1 className="text-3xl font-bold">{entry.title}</h1>
            <div className="mt-1.5 flex flex-wrap items-center gap-x-2 gap-y-1 text-sm text-muted-foreground">
              {entry.year && (
                <span>{entry.year}{entry.end_year ? `–${entry.end_year}` : ""}</span>
              )}
              {/* Whole-show runtime — backend sends it only when every episode has one */}
              {detail?.total_runtime != null && (
                <>
                  <span className="text-muted-foreground/50">·</span>
                  <span>{fmtRuntime(detail.total_runtime)}</span>
                </>
              )}
              {detail?.maturity_rating && (
                <span className="rounded border border-border px-1.5 py-px text-xs">
                  {detail.maturity_rating}
                </span>
              )}
              {seasons.length > 0 && (() => {
                // Match the grid subtitle: count real seasons only (Specials = 0 is
                // never folded into the headline). A specials-only show reads "Specials".
                const real = seasons.filter((s) => s.season_number != null && s.season_number > 0).length;
                const label = real > 0
                  ? `${real} ${real === 1 ? "season" : "seasons"}`
                  : seasons.some((s) => s.season_number === 0)
                    ? "Specials"
                    : `${seasons.length} ${seasons.length === 1 ? "season" : "seasons"}`;
                return (
                  <>
                    <span className="text-muted-foreground/50">·</span>
                    <span>{label}</span>
                  </>
                );
              })()}
            </div>
            {detail?.tagline && (
              <p className="mt-2 italic text-muted-foreground">{detail.tagline}</p>
            )}
            <RatingsLine ratings={ratings} />
          </div>
          {/* Stacks vertically when the info column runs tight (narrow window /
              wide cover) so the title isn't smushed by a long button row. */}
          <div className="flex shrink-0 gap-2 @max-xl:flex-col @max-xl:items-stretch">
            {(continueTarget != null || firstEpisodeId != null) && !showEditing && (
              <Button
                size="sm"
                onClick={() => {
                  const targetId = continueTarget?.episode_id ?? firstEpisodeId;
                  if (targetId == null) return;
                  // The handler reports its own failures; the wait is on the
                  // episode's file (a sleeping drive) — see useSlowAction.
                  void runSlowPlay("show", () =>
                    onPlayEpisode?.({
                      libraryId: selectedLibrary.id,
                      showId: entry.id,
                      showTitle: entry.title,
                      startEpisodeId: targetId,
                      startSecs: continueTarget?.position_secs ?? undefined,
                    }),
                  );
                }}
              >
                {slowPlay === "show" ? <Spinner className="size-3.5" /> : <Play size={14} />}
                {(() => {
                  if (!continueTarget) return "Play";
                  const label =
                    continueTarget.season_number != null && continueTarget.episode_number != null
                      ? `Continue · S${continueTarget.season_number}E${continueTarget.episode_number}`
                      : "Continue";
                  // Mid-episode resume shows its timestamp, like the movie button.
                  return continueTarget.position_secs != null
                    ? `${label} from ${fmtClock(continueTarget.position_secs)}`
                    : label;
                })()}
              </Button>
            )}
            {extrasCount > 0 && (
              <Button size="sm" variant="outline" onClick={() => setExtrasOpen(true)}>
                <Clapperboard size={14} />
                Extras ({extrasCount})
              </Button>
            )}
            {showEditing && (
              <>
                <Button size="sm" variant="outline" onClick={() => setShowEditing(false)} disabled={showSaving}>
                  Cancel
                </Button>
                <Button size="sm" onClick={saveShow} disabled={showSaving}>
                  {showSaving ? "Saving..." : "Save"}
                </Button>
              </>
            )}
          </div>
        </div>

        {/* Show metadata */}
        {detail && !showEditing && (
          <div className="flex min-w-0 flex-col gap-5">
            {detail.genres.length > 0 && (
              <div className="flex flex-wrap gap-1.5">
                {detail.genres.map((g) => (
                  <button
                    key={g}
                    onClick={() => onSelectGenre?.(selectedLibrary.id, g)}
                    className="cursor-pointer rounded-full bg-secondary px-2.5 py-1 text-xs font-medium text-secondary-foreground ring-1 ring-transparent transition-all hover:bg-primary/15 hover:text-foreground hover:ring-primary/50"
                  >
                    {g}
                  </button>
                ))}
              </div>
            )}

            {detail.plot && <p className="text-sm leading-relaxed">{detail.plot}</p>}

            {/* The user's own note on the show — below the plot, above the
                credits. Show-level only; seasons and episodes carry none. */}
            <NoteBlock kind="entry" subjectId={entry.id} subject={entry.title} editable={!serverLibrary} />

            {(detail.creators.length > 0 || detail.composers.length > 0) && (
              <div className="flex flex-wrap gap-x-12 gap-y-4">
                {detail.creators.length > 0 && (
                  <div className="flex flex-col gap-1.5">
                    <p className="text-xs font-semibold uppercase tracking-wide text-muted-foreground">
                      Created by
                    </p>
                    <div className="-mx-1.5 flex flex-wrap gap-1">
                      {detail.creators.map((c) => (
                        <CastCard
                          key={c.id}
                          person={{ ...c, role: null }}
                          className="w-28"
                          onClick={() => onNavigateToPerson?.(c, "director_creator")}
                        />
                      ))}
                    </div>
                  </div>
                )}
                {detail.composers.length > 0 && (
                  <div className="flex flex-col gap-1.5">
                    <p className="text-xs font-semibold uppercase tracking-wide text-muted-foreground">
                      {detail.composers.length === 1 ? "Composer" : "Composers"}
                    </p>
                    <div className="-mx-1.5 flex flex-wrap gap-1">
                      {detail.composers.map((c) => (
                        <CastCard
                          key={c.id}
                          person={{ ...c, role: null }}
                          className="w-28"
                          onClick={() => onNavigateToPerson?.(c, "composer")}
                        />
                      ))}
                    </div>
                  </div>
                )}
              </div>
            )}
          </div>
        )}

        {showEditing && (
          <div className="flex flex-col gap-3 text-sm">
            <EditField label="Tagline" value={showDraft.tagline ?? ""} onChange={(v) => setShowDraft((p) => ({ ...p, tagline: v }))} />
            <EditField label="Plot" value={showDraft.plot ?? ""} onChange={(v) => setShowDraft((p) => ({ ...p, plot: v }))} multiline />
            <EditField label="Maturity Rating" value={showDraft.maturity_rating ?? ""} onChange={(v) => setShowDraft((p) => ({ ...p, maturity_rating: v }))} />
            <EditField label="Genres (comma-separated)" value={(showDraft.genres ?? []).join(", ")} onChange={(v) => setShowDraft((p) => ({ ...p, genres: v.split(",").map((s) => s.trim()).filter(Boolean) }))} />
            <EditField label="Creators (comma-separated)" value={(showDraft.creators ?? []).map((c) => c.name).join(", ")} onChange={(v) => setShowDraft((p) => ({ ...p, creators: v.split(",").map((s) => s.trim()).filter(Boolean).map((name) => ({ name, tmdb_id: null, profile_path: null })) }))} />
            <EditField label="Composers (comma-separated)" value={(showDraft.composers ?? []).map((c) => c.name).join(", ")} onChange={(v) => setShowDraft((p) => ({ ...p, composers: v.split(",").map((s) => s.trim()).filter(Boolean).map((name) => ({ name, tmdb_id: null, profile_path: null })) }))} />
            <PeopleListEdit label="Cast" items={showDraft.cast ?? []} onChange={(items) => setShowDraft((p) => ({ ...p, cast: items }))} secondaryField="role" secondaryLabel="Role" />
            <EditField label="Studios (comma-separated)" value={(showDraft.studios ?? []).join(", ")} onChange={(v) => setShowDraft((p) => ({ ...p, studios: v.split(",").map((s) => s.trim()).filter(Boolean) }))} />
            <EditField label="Keywords (comma-separated)" value={(showDraft.keywords ?? []).join(", ")} onChange={(v) => setShowDraft((p) => ({ ...p, keywords: v.split(",").map((s) => s.trim()).filter(Boolean) }))} />
            <EditField label="IMDB ID" value={showRaterDraft.imdb_id} onChange={(v) => setShowRaterDraft((p) => ({ ...p, imdb_id: v }))} />
            <EditField label="Rotten Tomatoes ID" value={showRaterDraft.rt_id} onChange={(v) => setShowRaterDraft((p) => ({ ...p, rt_id: v }))} />
            <RatingsEditFields draft={ratingsDraft} onChange={(s, v) => setRatingsDraft((p) => ({ ...p, [s]: v }))} />
          </div>
        )}

        </ContextMenuTrigger>
        <ContextMenuContent>{detailMenuItems()}</ContextMenuContent>
      </ContextMenu>

      {/* Seasons + episodes — full-width band below the hero (w-full forces the wrap) */}
      <div className="flex w-full min-w-0 flex-col gap-4">
        {seasons.length > 0 && (
          <div className="flex flex-col gap-3">
            {/* Season pills: the show's shape at a glance, one click to switch */}
            <div className="-mx-1 flex gap-1.5 overflow-x-auto px-1 pb-1">
              {seasons.map((s) => {
                const active = s.id === selectedSeasonId;
                const pillClass = `shrink-0 rounded-full px-3 py-1 text-sm transition-colors ${
                  active
                    ? "bg-primary font-medium text-primary-foreground"
                    : "bg-secondary text-secondary-foreground hover:bg-accent"
                }`;
                if (!onAddToPlaylist) {
                  return (
                    <button key={s.id} onClick={() => selectSeason(s.id)} className={pillClass}>
                      {seasonLabel(s)}
                    </button>
                  );
                }
                // Right-click a pill: that season (selected or not) into a playlist.
                return (
                  <ContextMenu key={s.id}>
                    <ContextMenuTrigger render={<button onClick={() => selectSeason(s.id)} className={pillClass} />}>
                      {seasonLabel(s)}
                    </ContextMenuTrigger>
                    <ContextMenuContent>
                      <ContextMenuItem onClick={() => addSeasonToPlaylist(s)}>
                        <ListPlus size={14} />
                        Add season to playlist
                      </ContextMenuItem>
                    </ContextMenuContent>
                  </ContextMenu>
                );
              })}
            </div>

            {/* Season metadata — borderless header band; the meta line always renders
                so there's a right-click target even when the season has no metadata */}
            {selectedSeason && !seasonEditing && (() => {
              const episodesNumbered = episodes.length > 0 && episodes.every((e) => e.episode_number != null);
              const totalRuntime = episodes.reduce((sum, e) => sum + (e.runtime ?? 0), 0);
              const years = [...new Set(episodes.map((e) => e.release_date?.slice(0, 4)).filter((y): y is string => !!y))].sort();
              const seasonMeta = [
                `${episodes.length} episode${episodes.length === 1 ? "" : "s"}`,
                totalRuntime > 0 ? fmtRuntime(totalRuntime) : null,
                years.length > 0 ? (years.length === 1 ? years[0] : `${years[0]}–${years[years.length - 1]}`) : null,
              ].filter(Boolean).join("  ·  ");
              return (
                <ContextMenu>
                  <ContextMenuTrigger render={<div className="flex flex-col gap-2" />}>
                    <div className="flex items-center gap-2 text-sm text-muted-foreground">
                      <span>{seasonMeta}</span>
                      {!seasonDetail && <Spinner className="h-3.5 w-3.5" />}
                    </div>
                    {/* Season cast intentionally not shown — per-season billing spoils
                        character exits. It's merged into the show-wide Cast band instead. */}
                    {seasonDetail?.plot && <p className="text-sm">{seasonDetail.plot}</p>}
                  </ContextMenuTrigger>
                  {/* Editing and TMDB are a local library's; a server
                      library's seasons and episodes get only "Add to
                      playlist" (here and below), or no menu at all. */}
                  {(!serverLibrary || onAddToPlaylist) && (
                  <ContextMenuContent>
                    {onAddToPlaylist && (
                      <ContextMenuItem
                        disabled={episodes.length === 0}
                        onClick={() => addSeasonToPlaylist(selectedSeason)}
                      >
                        <ListPlus size={14} />
                        Add season to playlist
                      </ContextMenuItem>
                    )}
                    {!serverLibrary && (
                      <>
                    <ContextMenuItem onClick={startEditSeason} disabled={!seasonDetail}>
                      <Pencil size={14} />
                      Edit
                    </ContextMenuItem>
                    <ContextMenuItem onClick={handleSeasonTmdb} disabled={!canSeasonTmdb || seasonTmdbLoading}>
                      <Tv size={14} />
                      {seasonTmdbLoading ? "Loading..." : "Populate season from TMDB"}
                    </ContextMenuItem>
                    <ContextMenuItem onClick={() => setBulkConfirmOpen(true)} disabled={!canSeasonTmdb || bulkEpisodesLoading || !episodesNumbered}>
                      <Film size={14} />
                      {bulkEpisodesLoading ? "Loading..." : "Fetch all episodes' details"}
                    </ContextMenuItem>
                      </>
                    )}
                  </ContextMenuContent>
                  )}
                </ContextMenu>
              );
            })()}

            {selectedSeason && seasonEditing && (
              <div className="flex flex-col gap-3 rounded-md border p-3 text-sm">
                <EditField label="Plot" value={seasonDraft.plot ?? ""} onChange={(v) => setSeasonDraft((p) => ({ ...p, plot: v }))} multiline />
                <EditField label="Season-wide Director (comma-separated — applied to every episode)" value={(seasonDraft.season_director ?? []).map((c) => c.name).join(", ")} onChange={(v) => setSeasonDraft((p) => ({ ...p, season_director: v.split(",").map((s) => s.trim()).filter(Boolean).map((name) => ({ name, tmdb_id: null, profile_path: null })) }))} />
                <PeopleListEdit label="Cast" items={seasonDraft.cast ?? []} onChange={(items) => setSeasonDraft((p) => ({ ...p, cast: items }))} secondaryField="role" secondaryLabel="Role" />
                <div className="flex gap-2">
                  <Button size="sm" variant="outline" onClick={() => setSeasonEditing(false)} disabled={seasonSaving}>Cancel</Button>
                  <Button size="sm" onClick={saveSeason} disabled={seasonSaving}>{seasonSaving ? "Saving..." : "Save"}</Button>
                </div>
              </div>
            )}

            {/* Episodes */}
            <div className="flex flex-col gap-1">
              {episodes.map((ep) => {
                const isExpanded = expandedEpisodeId === ep.id;
                const epDetail = episodeDetails.get(ep.id);
                const hasDetail = epDetail && (epDetail.release_date || epDetail.plot || epDetail.runtime || epDetail.cast.length > 0 || epDetail.directors.length > 0 || epDetail.composers.length > 0);
                const w = epWatch.get(ep.id);
                // Position is the sole in-progress signal — the sticky watched
                // flag doesn't hide a rewatch's bar.
                const epProgress =
                  w && w.position_secs != null && w.duration_secs && w.duration_secs > 0
                    ? Math.min(1, Math.max(0, w.position_secs / w.duration_secs))
                    : null;
                return (
                  <div
                    key={ep.id}
                    ref={ep.id === focusEpisode?.episode_id ? focusedRowRef : undefined}
                    className="flex flex-col"
                  >
                    <ContextMenu>
                      <ContextMenuTrigger
                        render={
                          <div
                            className="flex cursor-pointer items-start gap-3 rounded-md px-3 py-2 hover:bg-accent"
                            onClick={() => toggleEpisode(ep.id)}
                          />
                        }
                      >
                      {isExpanded ? <ChevronDown size={14} className="mt-1 shrink-0 text-muted-foreground" /> : <ChevronRight size={14} className="mt-1 shrink-0 text-muted-foreground" />}
                      <span className="mt-0.5 w-10 shrink-0 whitespace-nowrap text-right text-sm tabular-nums text-muted-foreground">
                        {ep.episode_number != null
                          ? (ep.episode_number_end != null && ep.episode_number_end > ep.episode_number
                              ? `${ep.episode_number}-${ep.episode_number_end}`
                              : ep.episode_number)
                          : "–"}
                      </span>
                      <div className="min-w-0 flex-1">
                        <div className="flex items-baseline gap-2">
                          <span className="truncate text-sm font-medium">{ep.title}</span>
                          {ep.runtime != null && (
                            <span className="shrink-0 text-xs text-muted-foreground">{fmtRuntime(ep.runtime)}</span>
                          )}
                        </div>
                        {/* Snippet hides while expanded — the panel below shows the full plot */}
                        {!isExpanded && ep.plot && (
                          <p className="mt-0.5 text-xs leading-snug text-muted-foreground line-clamp-2">{ep.plot}</p>
                        )}
                      </div>
                      {/* Watch indicator: mini bar on partially-watched rows.
                          Watched/unwatched marking lives at the show level. */}
                      {epProgress != null && (
                        <div className="h-1 w-12 self-center overflow-hidden rounded-full bg-muted" title={`${Math.round(epProgress * 100)}% watched`}>
                          <div className="h-full rounded-full bg-primary" style={{ width: `${Math.round(epProgress * 100)}%` }} />
                        </div>
                      )}
                      <Button
                        size="sm"
                        variant="ghost"
                        className="self-center"
                        title={
                          w?.position_secs != null ? `Resume from ${fmtClock(w.position_secs)}` : undefined
                        }
                        onClick={(e) => {
                          e.stopPropagation();
                          void runSlowPlay(`ep-${ep.id}`, () =>
                            onPlayEpisode?.({
                              libraryId: selectedLibrary.id,
                              showId: entry.id,
                              showTitle: entry.title,
                              startEpisodeId: ep.id,
                              startSecs: w?.position_secs ?? undefined,
                            }),
                          );
                        }}
                      >
                        {slowPlay === `ep-${ep.id}` ? <Spinner className="size-3.5" /> : <Play size={14} />}
                      </Button>
                      </ContextMenuTrigger>
                      {(!serverLibrary || onAddToPlaylist) && (
                      <ContextMenuContent>
                        {episodePlaylistItem(ep)}
                        {!serverLibrary && (
                          <>
                        <ContextMenuItem
                          onClick={() => handleEpisodeTmdb(ep)}
                          disabled={!canSeasonTmdb || ep.episode_number == null || episodeTmdbLoading === ep.id}
                        >
                          <Film size={14} />
                          {episodeTmdbLoading === ep.id ? "Loading..." : "Fetch from TMDB"}
                        </ContextMenuItem>
                        <ContextMenuItem
                          onClick={() => openTmdbSource(ep)}
                          disabled={!hasTmdb || episodeTmdbLoading === ep.id}
                        >
                          <Film size={14} />
                          Fetch from a specific TMDB episode…
                        </ContextMenuItem>
                          </>
                        )}
                      </ContextMenuContent>
                      )}
                    </ContextMenu>
                    {/* Expanded panel slides open via the 0fr→1fr grid-rows trick; loaded
                        panels stay mounted (height 0) so collapse animates instead of snapping */}
                    <div
                      className="grid transition-[grid-template-rows] duration-200 ease-out"
                      style={{ gridTemplateRows: isExpanded ? "1fr" : "0fr" }}
                    >
                    <div className="overflow-hidden">
                    {(isExpanded || epDetail) && editingEpisodeId !== ep.id && (
                      <ContextMenu>
                        <ContextMenuTrigger render={<div className="mb-2 ml-14 mt-1 flex flex-col gap-2 border-l-2 border-primary/40 bg-muted/30 py-2.5 pl-4 pr-3 text-sm" />}>
                          {!epDetail && <Spinner className="h-4 w-4" />}
                          {epDetail && !hasDetail && (
                            <p className="text-muted-foreground">No metadata</p>
                          )}
                          {epDetail && hasDetail && (
                            <>
                              {(epDetail.release_date || epDetail.runtime) && (
                                <p className="text-xs text-muted-foreground">
                                  {[
                                    formatReleaseDate(epDetail.release_date),
                                    epDetail.runtime ? fmtRuntime(epDetail.runtime) : null,
                                  ].filter(Boolean).join("  ·  ")}
                                </p>
                              )}
                              {epDetail.plot && (
                                <p>{epDetail.plot}</p>
                              )}
                              {(epDetail.directors.length > 0 || epDetail.composers.length > 0) && (
                                <div className="flex flex-wrap gap-x-10 gap-y-3">
                                  {epDetail.directors.length > 0 && (
                                    <div className="flex flex-col gap-1">
                                      <p className="text-xs font-semibold uppercase tracking-wide text-muted-foreground">
                                        {epDetail.directors.length === 1 ? "Director" : "Directors"}
                                      </p>
                                      <div className="-mx-1.5 flex flex-wrap gap-1">
                                        {epDetail.directors.map((d) => (
                                          <CastCard
                                            key={d.id}
                                            person={{ ...d, role: null }}
                                            className="w-24"
                                            onClick={() => onNavigateToPerson?.(d, "director_creator")}
                                          />
                                        ))}
                                      </div>
                                    </div>
                                  )}
                                  {epDetail.composers.length > 0 && (
                                    <div className="flex flex-col gap-1">
                                      <p className="text-xs font-semibold uppercase tracking-wide text-muted-foreground">
                                        {epDetail.composers.length === 1 ? "Composer" : "Composers"}
                                      </p>
                                      <div className="-mx-1.5 flex flex-wrap gap-1">
                                        {epDetail.composers.map((c) => (
                                          <CastCard
                                            key={c.id}
                                            person={{ ...c, role: null }}
                                            className="w-24"
                                            onClick={() => onNavigateToPerson?.(c, "composer")}
                                          />
                                        ))}
                                      </div>
                                    </div>
                                  )}
                                </div>
                              )}
                              {epDetail.cast.length > 0 && (
                                <div className="flex min-w-0 flex-col gap-1">
                                  <p className="text-xs font-semibold uppercase tracking-wide text-muted-foreground">Guest Stars</p>
                                  <div className="-mx-1.5 flex flex-wrap gap-1">
                                    {epDetail.cast.map((c) => (
                                      <CastCard
                                        key={c.id}
                                        person={c}
                                        className="w-24"
                                        onClick={() =>
                                          onNavigateToPerson?.(
                                            { id: c.id, name: c.name, image_path: c.image_path },
                                            "actor",
                                          )
                                        }
                                      />
                                    ))}
                                  </div>
                                </div>
                              )}
                            </>
                          )}
                        </ContextMenuTrigger>
                        {(!serverLibrary || onAddToPlaylist) && (
                        <ContextMenuContent>
                          {episodePlaylistItem(ep)}
                          {!serverLibrary && (
                            <>
                          <ContextMenuItem onClick={() => startEditEpisode(ep)} disabled={!epDetail}>
                            <Pencil size={14} />
                            Edit
                          </ContextMenuItem>
                          <ContextMenuItem
                            onClick={() => handleEpisodeTmdb(ep)}
                            disabled={!canSeasonTmdb || ep.episode_number == null || episodeTmdbLoading === ep.id}
                          >
                            <Film size={14} />
                            {episodeTmdbLoading === ep.id ? "Loading..." : "Fetch from TMDB"}
                          </ContextMenuItem>
                          <ContextMenuItem
                            onClick={() => openTmdbSource(ep)}
                            disabled={!hasTmdb || episodeTmdbLoading === ep.id}
                          >
                            <Film size={14} />
                            Fetch from a specific TMDB episode…
                          </ContextMenuItem>
                            </>
                          )}
                        </ContextMenuContent>
                        )}
                      </ContextMenu>
                    )}
                    {isExpanded && editingEpisodeId === ep.id && (
                      <div className="mb-2 ml-14 mt-1 flex flex-col gap-3 rounded-md border p-3 text-sm">
                        <EditField label="Title" value={episodeDraft.title ?? ""} onChange={(v) => setEpisodeDraft((p) => ({ ...p, title: v }))} />
                        <EditField label="Air Date" value={episodeDraft.release_date ?? ""} onChange={(v) => setEpisodeDraft((p) => ({ ...p, release_date: v }))} />
                        <EditField label="Runtime (min)" value={episodeDraft.runtime != null ? String(episodeDraft.runtime) : ""} onChange={(v) => setEpisodeDraft((p) => ({ ...p, runtime: v ? Number(v) : undefined }))} />
                        <EditField label="Plot" value={episodeDraft.plot ?? ""} onChange={(v) => setEpisodeDraft((p) => ({ ...p, plot: v }))} multiline />
                        <PeopleListEdit label="Guest Stars" items={episodeDraft.cast ?? []} onChange={(items) => setEpisodeDraft((p) => ({ ...p, cast: items }))} secondaryField="role" secondaryLabel="Role" />
                        <EditField label="Director (comma-separated)" value={(episodeDraft.director ?? []).map((d) => d.name).join(", ")} onChange={(v) => setEpisodeDraft((p) => ({ ...p, director: v.split(",").map((s) => s.trim()).filter(Boolean).map((name) => ({ name, tmdb_id: null, profile_path: null })) }))} />
                        <EditField label="Composer (comma-separated)" value={(episodeDraft.composer ?? []).map((c) => c.name).join(", ")} onChange={(v) => setEpisodeDraft((p) => ({ ...p, composer: v.split(",").map((s) => s.trim()).filter(Boolean).map((name) => ({ name, tmdb_id: null, profile_path: null })) }))} />
                        <div className="flex gap-2">
                          <Button size="sm" variant="outline" onClick={() => setEditingEpisodeId(null)} disabled={episodeSaving}>Cancel</Button>
                          <Button size="sm" onClick={saveEpisode} disabled={episodeSaving}>{episodeSaving ? "Saving..." : "Save"}</Button>
                        </div>
                      </div>
                    )}
                    </div>
                    </div>
                  </div>
                );
              })}
              {episodes.length === 0 && (
                <p className="text-sm text-muted-foreground">No episodes</p>
              )}
            </div>
          </div>
        )}

        {seasons.length === 0 && (
          <p className="text-sm text-muted-foreground">No seasons</p>
        )}
      </div>

      {/* Cast + reference footer — full-width band below the episodes */}
      {detail && !showEditing && (detail.cast.length > 0 || detail.studios.length > 0 || detail.tmdb_id || detail.imdb_id) && (
        <div className="flex w-full min-w-0 flex-col gap-5">
          {detail.cast.length > 0 && (
            <CastBand cast={detail.cast} onNavigateToPerson={onNavigateToPerson} onEditCharacter={serverLibrary ? undefined : setCharacterEditFor} />
          )}
          {(detail.studios.length > 0 || detail.tmdb_id || detail.imdb_id) && (
            <p className="text-xs text-muted-foreground/70">
              {[
                detail.studios.length > 0 ? detail.studios.join(", ") : null,
                detail.tmdb_id ? `TMDB ${detail.tmdb_id}` : null,
                detail.imdb_id ? `IMDB ${detail.imdb_id}` : null,
              ]
                .filter(Boolean)
                .join("  ·  ")}
            </p>
          )}
        </div>
      )}

      <ExtrasDialog
        open={extrasOpen}
        onOpenChange={setExtrasOpen}
        libraryId={selectedLibrary.id}
        entryId={entry.id}
        entryTitle={entry.title}
        isShow
        onPlayFile={onPlayFile}
      />
      <TmdbShowMatchDialog
        open={tmdbDialogOpen}
        onOpenChange={setTmdbDialogOpen}
        entryId={entry.id}
        entryTitle={entry.title}
        entryYear={entry.year}
        currentDetail={detail}
        onApplied={() => { loadDetail(); onEntryChanged(); }}
      />
      <EditCharacterNameDialog
        open={characterEditFor !== null}
        onOpenChange={(o) => {
          if (!o) setCharacterEditFor(null);
        }}
        personId={characterEditFor?.id ?? null}
        personName={characterEditFor?.name ?? ""}
        target={{ entryId: entry.id, entryType: "show", title: entry.title }}
        onSaved={() => { loadDetail(); onEntryChanged(); }}
      />

      <CoversDialog
        open={coversOpen}
        onOpenChange={setCoversOpen}
        target={{ kind: "entry", libraryId: selectedLibrary.id, entryId: entry.id, entryType: entry.entry_type, title: entry.title }}
        getCoverUrl={getFullCoverUrl}
        onChanged={() => { loadDetail(); onEntryChanged(); }}
      />
      <BackdropSelectDialog
        open={backdropDialogOpen}
        onOpenChange={setBackdropDialogOpen}
        libraryId={selectedLibrary.id}
        entryId={entry.id}
        entryType="show"
        title={entry.title}
        getCoverUrl={getFullCoverUrl}
        onChanged={loadDetail}
      />

      {/* Bulk episode fetch confirmation */}
      <ConfirmDialog
        open={bulkConfirmOpen}
        onOpenChange={setBulkConfirmOpen}
        title="Fetch Episode Details"
        message="This will fetch metadata (plot, runtime, guest stars, crew) for all episodes in this season from TMDB. Only empty fields will be populated. Doing this multiple times in quick succession may cause you to hit TMDB's rate limit."
        confirmLabel="Fetch All Episodes"
        destructive={false}
        lines={5}
        onConfirm={handleBulkEpisodes}
      />

      <TmdbEpisodeSourceDialog
        open={tmdbSourceFor != null}
        onOpenChange={(o) => { if (!o) setTmdbSourceFor(null); }}
        tmdbId={detail?.tmdb_id != null ? Number(detail.tmdb_id) : null}
        defaultSeason={selectedSeason?.season_number ?? null}
        defaultEpisode={tmdbSourceFor?.episode_number ?? null}
        onFetch={(season, episode) => { if (tmdbSourceFor) handleEpisodeTmdb(tmdbSourceFor, { season, episode }); }}
      />
    </div>
  );
}

function PeopleListEdit<T extends CastUpdateInfo>({
  label,
  items,
  onChange,
  secondaryField,
  secondaryLabel,
}: {
  label: string;
  items: T[];
  onChange: (items: T[]) => void;
  secondaryField: "role";
  secondaryLabel: string;
}) {
  // Name autocomplete: suggest existing people from the DB as you type, so
  // additions reuse the canonical person row instead of typo-spawning a twin.
  const [suggest, setSuggest] = useState<{ row: number; options: PersonInfo[] } | null>(null);
  // Row whose person is being picked from TMDB (the per-row search button).
  const [tmdbPickRow, setTmdbPickRow] = useState<number | null>(null);
  const suggestSeq = useRef(0);
  const suggestTimer = useRef<number | undefined>(undefined);

  const queryNames = (row: number, q: string) => {
    window.clearTimeout(suggestTimer.current);
    const trimmed = q.trim();
    if (trimmed.length < 2) {
      setSuggest(null);
      return;
    }
    const seq = ++suggestSeq.current;
    suggestTimer.current = window.setTimeout(async () => {
      try {
        const options = await invoke<PersonInfo[]>("search_persons", { query: trimmed });
        if (suggestSeq.current === seq) setSuggest(options.length > 0 ? { row, options } : null);
      } catch {
        /* suggestions are best-effort */
      }
    }, 150);
  };

  // Hide names already in the list (including this row's exact current value)
  // and collapse duplicate person rows that share a name.
  const visibleOptions = (row: number): PersonInfo[] => {
    if (!suggest || suggest.row !== row) return [];
    const taken = new Set(items.map((it) => it.name.trim().toLowerCase()).filter(Boolean));
    const seen = new Set<string>();
    return suggest.options.filter((p) => {
      const key = p.name.toLowerCase();
      if (taken.has(key) || seen.has(key)) return false;
      seen.add(key);
      return true;
    });
  };

  const update = (i: number, patch: Partial<T>) => {
    const next = items.slice();
    next[i] = { ...next[i], ...patch };
    onChange(next);
  };
  const remove = (i: number) => onChange(items.filter((_, idx) => idx !== i));
  const add = () => onChange([...items, { name: "", [secondaryField]: null, tmdb_id: null } as unknown as T]);
  return (
    <div className="flex flex-col gap-1">
      <label className="text-xs font-medium text-muted-foreground">{label}</label>
      <div className="flex flex-col gap-1">
        {items.map((item, i) => {
          const options = visibleOptions(i);
          return (
          <div key={i} className="flex gap-1">
            <div className="relative flex-1">
              <input
                value={item.name}
                onChange={(e) => {
                  update(i, { name: e.target.value } as Partial<T>);
                  queryNames(i, e.target.value);
                }}
                // Delayed so a click on a suggestion (onMouseDown) wins the race.
                onBlur={() => setTimeout(() => setSuggest((s) => (s?.row === i ? null : s)), 100)}
                placeholder="Name"
                className="w-full rounded border border-input bg-transparent px-2 py-1 text-sm outline-none"
              />
              {options.length > 0 && (
                <div className="absolute left-0 right-0 top-full z-20 mt-1 max-h-56 overflow-y-auto rounded-md border border-border bg-popover p-1 shadow-md">
                  {options.map((p) => (
                    <button
                      key={p.id}
                      type="button"
                      onMouseDown={(e) => {
                        e.preventDefault();
                        update(i, { name: p.name } as Partial<T>);
                        setSuggest(null);
                      }}
                      className="flex w-full items-center gap-2 rounded px-2 py-1 text-left text-sm hover:bg-accent"
                    >
                      <PersonFace imagePath={p.image_path} className="h-6 w-6" iconSize={12} />
                      <span className="truncate">{p.name}</span>
                    </button>
                  ))}
                </div>
              )}
            </div>
            <input
              value={(item as unknown as Record<string, string | null>)[secondaryField] ?? ""}
              onChange={(e) => update(i, { [secondaryField]: e.target.value || null } as unknown as Partial<T>)}
              placeholder={secondaryLabel}
              className="flex-1 rounded border border-input bg-transparent px-2 py-1 text-sm outline-none"
            />
            <Button
              size="sm"
              variant="ghost"
              title="Find on TMDB"
              onClick={() => setTmdbPickRow(i)}
            >
              <Search size={14} />
            </Button>
            <Button size="sm" variant="ghost" onClick={() => remove(i)}>
              <Trash2 size={14} />
            </Button>
          </div>
          );
        })}
        <Button size="sm" variant="outline" onClick={add} className="w-fit">
          + Add
        </Button>
      </div>
      <TmdbPersonSearchDialog
        open={tmdbPickRow !== null}
        onOpenChange={(o) => {
          if (!o) setTmdbPickRow(null);
        }}
        title="Find person on TMDB"
        initialQuery={tmdbPickRow !== null ? items[tmdbPickRow]?.name ?? "" : ""}
        onPick={(hit) => {
          if (tmdbPickRow === null) return;
          // The save path resolves tmdb_id → canonical person row and downloads
          // the profile image (same machinery as a TMDB metadata apply).
          update(tmdbPickRow, {
            name: hit.name,
            tmdb_id: hit.id,
            profile_path: hit.profile_path,
          } as unknown as Partial<T>);
        }}
      />
    </div>
  );
}

function EditField({
  label,
  value,
  onChange,
  multiline,
}: {
  label: string;
  value: string;
  onChange: (value: string) => void;
  multiline?: boolean;
}) {
  return (
    <div className="flex flex-col gap-1">
      <label className="text-xs font-medium text-muted-foreground">{label}</label>
      {multiline ? (
        <textarea
          value={value}
          onChange={(e) => onChange(e.target.value)}
          rows={3}
          className="rounded border border-input bg-transparent px-2 py-1 text-sm outline-none"
        />
      ) : (
        <input
          value={value}
          onChange={(e) => onChange(e.target.value)}
          className="rounded border border-input bg-transparent px-2 py-1 text-sm outline-none"
        />
      )}
    </div>
  );
}

function PersonDetailHeader({
  personId,
  name,
  imagePath,
  role,
  workCount,
  onPersonChanged,
}: {
  personId: number;
  /** Fallbacks from the navigation snapshot — the fetched record wins once loaded
   *  (a TMDB match may have canonicalized the name or added an image). */
  name: string;
  imagePath: string | null;
  role: PersonRole;
  workCount: number;
  /** Fired after a TMDB match/refresh/clear so grids pick up name/image changes. */
  onPersonChanged: () => void;
}) {
  const [detail, setDetail] = useState<PersonDetail | null>(null);
  const [bioExpanded, setBioExpanded] = useState(false);
  const [matchOpen, setMatchOpen] = useState(false);
  const [working, setWorking] = useState(false);
  const serverLibrary = useServerLibrary();

  // Whether the collapsed bio actually overflows its clamp — short bios get no
  // "see more". Measured after render and on resize (clamping is width-driven).
  const bioRef = useRef<HTMLParagraphElement | null>(null);
  const [bioClamped, setBioClamped] = useState(false);
  useEffect(() => {
    const el = bioRef.current;
    if (!el || bioExpanded) return;
    const measure = () => setBioClamped(el.scrollHeight > el.clientHeight + 1);
    measure();
    const ro = new ResizeObserver(measure);
    ro.observe(el);
    return () => ro.disconnect();
  }, [detail?.biography, bioExpanded]);

  const loadPerson = useCallback(() => {
    invoke<PersonDetail>("get_person_detail", { personId })
      .then(setDetail)
      .catch(() => setDetail(null));
  }, [personId]);
  useEffect(() => {
    setDetail(null);
    setBioExpanded(false);
    loadPerson();
  }, [loadPerson]);

  const displayName = detail?.name ?? name;
  const displayImage = detail?.image_path ?? imagePath;
  const imageSrc = displayImage ? convertFileSrc(displayImage, "wrimg") : null;
  const roleLabel =
    role === "actor" ? "Actor"
    : role === "director_creator" ? "Director / Creator"
    : role === "composer" ? "Composer"
    : "Credits";

  const runAction = async (command: string) => {
    setWorking(true);
    try {
      await invoke(command, { personId });
      loadPerson();
      onPersonChanged();
    } catch (e) {
      toast.error(String(e));
    } finally {
      setWorking(false);
    }
  };

  return (
    <>
      <ContextMenu>
        <ContextMenuTrigger render={<div className="flex items-center gap-4 border-b border-border px-4 py-4" />}>
          <div className="flex h-24 w-24 flex-shrink-0 items-center justify-center overflow-hidden rounded-full bg-muted">
            {imageSrc ? (
              <img src={imageSrc} alt={displayName} className="h-full w-full object-cover" draggable={false} />
            ) : (
              <UserIcon className="h-10 w-10 text-muted-foreground" />
            )}
          </div>
          <div className="flex min-w-0 flex-1 flex-col">
            <h1 className="truncate text-2xl font-bold">{displayName}</h1>
            <p className="text-sm text-muted-foreground">
              {roleLabel} · {workCount === 1 ? "1 work" : `${workCount} works`}
            </p>
            {detail?.biography && (
              <div className="relative mt-1.5 max-w-3xl">
                <p
                  ref={bioRef}
                  className={`whitespace-pre-line text-sm text-muted-foreground ${bioExpanded ? "" : "line-clamp-3"}`}
                >
                  {detail.biography}
                  {bioExpanded && (
                    <button
                      onClick={() => setBioExpanded(false)}
                      className="ml-1.5 text-sm font-medium text-foreground"
                    >
                      …see less
                    </button>
                  )}
                </p>
                {!bioExpanded && bioClamped && (
                  <button
                    onClick={() => setBioExpanded(true)}
                    // Sits over the clamp point: opaque background hides the text
                    // underneath, the leading ellipsis reads as the cut.
                    className="absolute bottom-0 right-0 bg-background pl-1.5 text-sm font-medium text-foreground"
                  >
                    …see more
                  </button>
                )}
              </div>
            )}
            {/* The user's own note on the person — global, like the person
                row itself, so it shows on their page in every video library. */}
            <NoteBlock kind="person" subjectId={personId} subject={displayName} editable={!serverLibrary} className="mt-1.5" />
          </div>
        </ContextMenuTrigger>
        {/* Matching people is a files-side tool, like the rest of TMDB. */}
        {!serverLibrary && (
        <ContextMenuContent>
          <ContextMenuItem disabled={working} onClick={() => setMatchOpen(true)}>
            <Search size={14} />
            {detail?.tmdb_id ? "Re-match to TMDB…" : "Match to TMDB…"}
          </ContextMenuItem>
          <ContextMenuItem
            disabled={working || !detail?.tmdb_id}
            onClick={() => void runAction("refresh_tmdb_person")}
          >
            <RefreshCw size={14} />
            Refresh from TMDB
          </ContextMenuItem>
          <ContextMenuItem
            disabled={working || !detail?.tmdb_id}
            onClick={() => void runAction("clear_tmdb_person_match")}
          >
            <Trash2 size={14} />
            Clear TMDB match
          </ContextMenuItem>
          {detail?.tmdb_id && (
            <>
              <ContextMenuSeparator />
              <p className="px-2 py-1 text-[11px] text-muted-foreground">
                Matched to TMDB {detail.tmdb_id}
              </p>
            </>
          )}
        </ContextMenuContent>
        )}
      </ContextMenu>
      <TmdbPersonSearchDialog
        open={matchOpen}
        onOpenChange={setMatchOpen}
        title="Match to TMDB"
        initialQuery={displayName}
        onPick={async (hit) => {
          await invoke("apply_tmdb_person_match", { personId, tmdbId: hit.id });
          loadPerson();
          onPersonChanged();
        }}
      />
    </>
  );
}

// ── Playlists grid view ─────────────────────────────────────────────
// Shows the user's playlists as clickable cards. Right-click on a card offers
// Rename / Delete / Create playlist (peer); right-click on the grid background
// offers Create playlist. Uses the shared RenameDialog for name edits.

function PlaylistsView({
  libraryId,
  music,
  playlists,
  loading,
  scrollContainerRef,
  onNavigateToPlaylist,
  onPlaylistChanged,
  search,
  onSearchChange,
  coverSize,
  onCoverSizeChange,
  sortMode,
  onSortModeChange,
  presets,
  selectedPresetId,
  onChangePreset,
  onSavePreset,
  onDeletePreset,
}: {
  libraryId: string;
  /** A music library's: its bar carries the liked-only button. */
  music: boolean;
  playlists: PlaylistSummary[] | null;
  loading: boolean;
  scrollContainerRef: RefObject<HTMLDivElement | null>;
  onNavigateToPlaylist: (p: PlaylistSummary) => void;
  onPlaylistChanged: (libraryId: string) => void;
  search: string;
  onSearchChange: (search: string) => void;
  coverSize: number;
  onCoverSizeChange: (size: number) => void;
  sortMode: string;
  onSortModeChange: (mode: string) => void;
  presets: SortPreset[];
  selectedPresetId: number | null;
  onChangePreset: (presetId: number | null) => Promise<void> | void;
  onSavePreset: (name: string, overwrite: boolean) => Promise<void>;
  onDeletePreset: (presetId: number) => Promise<void> | void;
}) {
  const [createOpen, setCreateOpen] = useState(false);
  const [renameTarget, setRenameTarget] = useState<PlaylistSummary | null>(null);
  const [savePresetOpen, setSavePresetOpen] = useState(false);
  // Confirm-before-delete targets (empty playlists skip confirmation entirely).
  const [deletePlaylistTarget, setDeletePlaylistTarget] = useState<PlaylistSummary | null>(null);
  const [deletePresetTarget, setDeletePresetTarget] = useState<SortPreset | null>(null);
  const gridRef = useRef<HTMLDivElement | null>(null);

  // A server library's playlists are the server's own: no cover to add,
  // and deleting one deletes it there.
  const serverLibrary = useServerLibrary();

  async function deletePlaylist(p: PlaylistSummary) {
    try {
      await invoke("delete_playlist", { playlistId: p.id });
      onPlaylistChanged(libraryId);
    } catch (e) {
      toast.error(String(e));
    }
  }

  // Empty playlists delete straight away; ones holding anything (links, or
  // nested collections even when those are empty) confirm first. The
  // top-level count is the test: it counts tracks too, which the movie and
  // show counts don't.
  function handleDelete(p: PlaylistSummary) {
    if (p.root_item_count === 0) {
      void deletePlaylist(p);
    } else {
      setDeletePlaylistTarget(p);
    }
  }

  async function handleAddCover(p: PlaylistSummary) {
    const selected = await openDialog({
      multiple: false,
      directory: false,
      filters: [{ name: "Image", extensions: ["jpg", "jpeg", "png", "webp", "bmp", "gif"] }],
    });
    if (!selected || typeof selected !== "string") return;
    try {
      await invoke("add_playlist_cover", { playlistId: p.id, sourcePath: selected });
      onPlaylistChanged(libraryId);
    } catch (e) {
      toast.error(String(e));
    }
  }

  // Optimistic local order during a drag-reorder; reset whenever a fresh list
  // arrives from the backend (which will already reflect the persisted order).
  const [localOrder, setLocalOrder] = useState<PlaylistSummary[] | null>(null);
  useEffect(() => { setLocalOrder(null); }, [playlists]);
  const sensors = useSensors(useSensor(PointerSensor, { activationConstraint: { distance: 8 } }));

  // Sort-mode/preset switches slide the cards to their new spots instead of
  // snapping (the "like other pages" animation). Drags sit it out — dnd runs
  // its own settle, and a FLIP on top would double-move the card.
  const flipSkipRef = useRef(false);
  useFlipList(gridRef, { skip: () => flipSkipRef.current });

  const ordered = localOrder ?? playlists;
  const q = search.trim().toLowerCase();
  const visible = ordered ? (q ? ordered.filter((p) => p.title.toLowerCase().includes(q)) : ordered) : null;
  // Reorder only makes sense in custom sort with no active search filter.
  const dragEnabled = sortMode === "custom" && !q;

  // A drag in flight holds the grid's window (the dragged card must stay
  // mounted); cleared on drop or cancel.
  const [dragging, setDragging] = useState(false);
  const handleDragEnd = (event: DragEndEvent) => {
    setDragging(false);
    // Hold the FLIP through the post-drop render + dnd's settle animation.
    window.setTimeout(() => {
      flipSkipRef.current = false;
    }, 400);
    const { active, over } = event;
    if (!over || active.id === over.id || !ordered) return;
    const oldIndex = ordered.findIndex((p) => p.id === active.id);
    const newIndex = ordered.findIndex((p) => p.id === over.id);
    if (oldIndex === -1 || newIndex === -1) return;
    const reordered = [...ordered];
    const [moved] = reordered.splice(oldIndex, 1);
    reordered.splice(newIndex, 0, moved);
    setLocalOrder(reordered);
    invoke("reorder_playlists", { libraryId, ids: reordered.map((p) => p.id) })
      .then(() => onPlaylistChanged(libraryId))
      .catch((e) => toast.error(String(e)));
  };

  return (
    <main className="flex flex-1 flex-col overflow-hidden bg-background">
      {/* Search + Sort + Size — parity with the library grid's toolbar. */}
      {!loading && (
        <TopBar>
          {music && <LikedOnlyButton libraryId={libraryId} />}
          <BarSearch value={search} onValueChange={onSearchChange} />
          <div className="flex items-center gap-1.5">
            <DropdownMenu>
              <DropdownMenuTrigger className={BAR_CONTROL}>
                <ArrowUpDown size={12} />
                {(() => {
                  // A selected preset shows its name; the underlying sort_mode is still "custom".
                  if (selectedPresetId != null) {
                    const p = presets.find((p) => p.id === selectedPresetId);
                    if (p) return p.name;
                  }
                  return sortMode === "alpha" ? "Alphabetical" : "Custom";
                })()}
              </DropdownMenuTrigger>
              <DropdownMenuContent align="end">
                <DropdownMenuItem onClick={() => onSortModeChange("alpha")}>Alphabetical</DropdownMenuItem>
                <DropdownMenuItem onClick={() => { onSortModeChange("custom"); onChangePreset(null); }}>Custom</DropdownMenuItem>
                {presets.length > 0 && <DropdownMenuSeparator />}
                {presets.map((p) => (
                  <DropdownMenuItem
                    key={p.id}
                    onClick={() => onChangePreset(p.id)}
                    className="flex items-center justify-between gap-2"
                  >
                    <span className="truncate">{p.name}</span>
                    <button
                      onClick={(e) => {
                        e.stopPropagation();
                        setDeletePresetTarget(p);
                      }}
                      className="text-muted-foreground hover:text-destructive"
                      aria-label={`Delete preset ${p.name}`}
                    >
                      <Trash2 size={12} />
                    </button>
                  </DropdownMenuItem>
                ))}
              </DropdownMenuContent>
            </DropdownMenu>
            {/* Save-preset: pristine custom sort with playlists to save. */}
            {sortMode === "custom" && selectedPresetId === null && (playlists?.length ?? 0) > 0 && (
              <button
                onClick={() => setSavePresetOpen(true)}
                className="flex h-6 w-6 items-center justify-center rounded-md text-muted-foreground hover:bg-accent hover:text-accent-foreground"
                title="Save current order as a preset"
              >
                <Save size={14} />
              </button>
            )}
          </div>
          <div className="flex w-32 items-center gap-2">
            <Slider value={[coverSize]} onValueChange={(v) => onCoverSizeChange(Array.isArray(v) ? v[0] : v)} min={100} max={400} step={6} className="w-full" />
          </div>
        </TopBar>
      )}
      <ContextMenu>
        <ContextMenuTrigger render={<div ref={scrollContainerRef} className="flex-1 overflow-y-auto" />}>
          {loading && (
            <div className="flex h-full items-center justify-center">
              <Spinner className="size-6" />
            </div>
          )}
          {!loading && playlists && playlists.length === 0 && (
            <p className="p-4 text-sm text-muted-foreground">No playlists yet. Right-click here to create one.</p>
          )}
          {!loading && visible && visible.length === 0 && playlists && playlists.length > 0 && (
            <p className="p-4 text-sm text-muted-foreground">No results</p>
          )}
          {!loading && visible && visible.length > 0 && (
            <DndContext
              sensors={sensors}
              collisionDetection={closestCenter}
              onDragStart={() => {
                flipSkipRef.current = true;
                setDragging(true);
              }}
              onDragCancel={() => setDragging(false)}
              onDragEnd={handleDragEnd}
            >
              <SortableContext items={visible.map((p) => p.id)} strategy={rectSortingStrategy}>
                {/* Windowed like the library grid (2026-09-26): the page's
                    16px inset stays on this wrapper — the grid's own top and
                    bottom padding stand in for the rows that aren't mounted. */}
                <div className="p-4">
                  <WindowedGrid
                    items={visible}
                    renderItem={(pl) => (
                      <PlaylistCard
                        key={pl.id}
                        playlist={pl}
                        coverSize={coverSize}
                        sortable={dragEnabled}
                        onClick={() => onNavigateToPlaylist(pl)}
                        onRename={() => setRenameTarget(pl)}
                        onDelete={() => handleDelete(pl)}
                        onCreatePeer={() => setCreateOpen(true)}
                        onAddCover={serverLibrary ? undefined : () => handleAddCover(pl)}
                      />
                    )}
                    gridRef={gridRef}
                    scrollRef={scrollContainerRef}
                    minColumnWidth={coverSize}
                    // Square cover + two text lines; the first measured row replaces it.
                    estimateRowHeight={coverSize + 48}
                    resetKey={`${coverSize}|${sortMode}|${q}`}
                    frozen={dragging}
                    className="grid gap-4"
                  />
                </div>
              </SortableContext>
            </DndContext>
          )}
        </ContextMenuTrigger>
        <ContextMenuContent>
          <ContextMenuItem onClick={() => setCreateOpen(true)}>
            <FolderPlus size={14} />
            Create playlist
          </ContextMenuItem>
        </ContextMenuContent>
      </ContextMenu>
      <CreatePlaylistDialog
        libraryId={libraryId}
        server={serverLibrary}
        open={createOpen}
        onOpenChange={setCreateOpen}
        onCreated={() => onPlaylistChanged(libraryId)}
      />
      <RenameDialog
        open={renameTarget !== null}
        onOpenChange={(o) => { if (!o) setRenameTarget(null); }}
        title="Rename playlist"
        initialValue={renameTarget?.title ?? ""}
        onSubmit={async (newName) => {
          if (!renameTarget) return;
          try {
            await invoke("rename_playlist", { playlistId: renameTarget.id, newTitle: newName });
            onPlaylistChanged(libraryId);
          } catch (e) {
            toast.error(String(e));
          }
        }}
      />
      <ConfirmDialog
        open={deletePlaylistTarget != null}
        onOpenChange={(o) => { if (!o) setDeletePlaylistTarget(null); }}
        title="Delete Playlist"
        message={
          serverLibrary
            ? <>Delete &ldquo;{deletePlaylistTarget?.title}&rdquo;? It is deleted on the server too. What it holds is not.</>
            : <>Delete &ldquo;{deletePlaylistTarget?.title}&rdquo;? The linked media will not be deleted.</>
        }
        onConfirm={() => { if (deletePlaylistTarget) void deletePlaylist(deletePlaylistTarget); }}
      />
      <ConfirmDialog
        open={deletePresetTarget != null}
        onOpenChange={(o) => { if (!o) setDeletePresetTarget(null); }}
        title="Delete Preset"
        message={<>Delete preset &ldquo;{deletePresetTarget?.name}&rdquo;?</>}
        lines={1}
        onConfirm={() => { if (deletePresetTarget) onDeletePreset(deletePresetTarget.id); }}
      />
      <SortPresetSaveDialog
        open={savePresetOpen}
        onOpenChange={setSavePresetOpen}
        onSave={onSavePreset}
      />
    </main>
  );
}

function PlaylistCard({
  playlist,
  coverSize,
  sortable,
  onClick,
  onRename,
  onDelete,
  onCreatePeer,
  onAddCover,
}: {
  playlist: PlaylistSummary;
  coverSize: number;
  sortable: boolean;
  onClick: () => void;
  onRename: () => void;
  onDelete: () => void;
  onCreatePeer: () => void;
  /** Absent on a server library's playlist: it has no cover of its own. */
  onAddCover?: () => void;
}) {
  const { attributes, listeners, setNodeRef, transform, transition, isDragging } = useSortable({ id: playlist.id, disabled: !sortable });
  const coverSrc = playlist.selected_cover ? convertFileSrc(playlist.selected_cover) : null;
  // Subtitle counts what it holds: "N movies and M episodes, 2008–2014"
  // (a music playlist: "N tracks").
  const countPart = [
    playlist.movie_count > 0 ? (playlist.movie_count === 1 ? "1 movie" : `${playlist.movie_count} movies`) : null,
    playlist.episode_count > 0 ? (playlist.episode_count === 1 ? "1 episode" : `${playlist.episode_count} episodes`) : null,
    playlist.track_count > 0 ? (playlist.track_count === 1 ? "1 track" : `${playlist.track_count} tracks`) : null,
  ].filter(Boolean).join(" and ");
  const yearPart = playlist.year ? `${playlist.year}${playlist.end_year ? `–${playlist.end_year}` : ""}` : null;
  const subtitle = [countPart || null, yearPart].filter(Boolean).join(", ");
  return (
    <ContextMenu>
      <ContextMenuTrigger
        render={
          <button
            ref={setNodeRef}
            {...attributes}
            {...listeners}
            data-flip-id={String(playlist.id)}
            style={{ width: coverSize, maxWidth: "100%", ...(sortable ? { transform: CSS.Transform.toString(transform), transition } : {}) }}
            onClick={() => { if (!isDragging) onClick(); }}
            onContextMenu={(e) => e.stopPropagation()}
            className={`group flex flex-col gap-2 rounded-md p-2 text-left focus:outline-none focus-visible:ring-2 focus-visible:ring-ring ${isDragging ? "opacity-50" : ""}`}
          />
        }
      >
        {/* Square, not 2:3 — playlist covers are expected square (album-art shaped). */}
        <div className="relative aspect-square overflow-hidden rounded-[3px] bg-muted shadow-md ring-1 ring-foreground/10 transition-[translate,scale] duration-200 group-hover:-translate-y-1 group-hover:scale-[1.04] group-hover:shadow-xl group-hover:ring-foreground/25">
          {coverSrc ? (
            <img src={coverSrc} alt={playlist.title} loading="eager" decoding="async" className="h-full w-full object-cover" draggable={false} />
          ) : (
            <div className="flex h-full w-full items-center justify-center text-muted-foreground">
              <ListMusic size={36} />
            </div>
          )}
        </div>
        <div className="px-1">
          <p className="line-clamp-2 text-sm font-medium">{playlist.title}</p>
          {subtitle && <p className="text-xs text-muted-foreground">{subtitle}</p>}
        </div>
      </ContextMenuTrigger>
      <ContextMenuContent>
        <ContextMenuItem onClick={onRename}>
          <Pencil size={14} />
          Rename
        </ContextMenuItem>
        {/* One cover per playlist: adding replaces it, and it goes with the
            playlist — no delete. */}
        {onAddCover && (
          <ContextMenuItem onClick={onAddCover}>
            <ImageIcon size={14} />
            {playlist.covers.length > 0 ? "Change cover" : "Add cover"}
          </ContextMenuItem>
        )}
        <ContextMenuItem onClick={onCreatePeer}>
          <FolderPlus size={14} />
          Create playlist
        </ContextMenuItem>
        <ContextMenuItem onClick={onDelete} className="text-destructive focus:text-destructive">
          <Trash2 size={14} />
          Delete
        </ContextMenuItem>
      </ContextMenuContent>
    </ContextMenu>
  );
}
