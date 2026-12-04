import { Fragment, memo, useCallback, useEffect, useMemo, useRef, useState, useTransition } from "react";
import { useBackgroundJobs, cancelBackgroundJob } from "@/lib/backgroundJobs";
import { SourcesPage } from "./SourcesPage";
import { useFlipList } from "@/hooks/useFlipList";
import { useGridWindow } from "@/hooks/useGridWindow";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { openUrl } from "@tauri-apps/plugin-opener";
import { toast } from "@/lib/toast";
import {
  Dialog,
  DialogBody,
  DialogContent,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { FadeIn, SkeletonRows, useSkeletonDelay } from "@/components/ui/skeleton";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { ClearableInput } from "@/components/ui/clearable-input";
import { Spinner } from "@/components/ui/spinner";
import { Switch } from "@/components/ui/switch";
import { useMbBusy } from "./MbBusy";
import { setMbHidden, useMbHidden } from "@/lib/mbVisibility";
import { Search, Undo2, GitMerge, Equal, CircleAlert, CircleCheck, CircleSlash, Combine, RefreshCw, FileWarning, TriangleAlert, ChevronRight, Scissors, VenetianMask, Disc3, Check, X } from "lucide-react";
import {
  Tooltip,
  TooltipTrigger,
  TooltipContent,
  TooltipProvider,
} from "@/components/ui/tooltip";
import { MatchDialog } from "./MatchDialog";
import { SplitArtistDialog } from "./EditDialogs";
import { CombineSelectedDialog, type AlbumSelection } from "./CombineSelectedDialog";
import { notifyPendingWorkChanged, passItemCount, passItemsLabel, usePendingWork } from "./PendingWork";
import { fetchShapeHints } from "./ShapeHints";
import { WindowedList } from "./WindowedList";
import {
  applyQueueHas,
  cancelApply,
  clearSettledApplies,
  enqueueApply,
  useApplyQueue,
} from "@/lib/applyQueue";
import {
  peekPageRestore,
  setPageStateCollector,
  takePageRestore,
  type MetadataPageState,
} from "@/lib/pageState";
import { LinkArtistDialog } from "./LinkArtistDialog";
import { PersonaDialog } from "./PersonaDialog";

/** Which of the two identity dialogs a row button opens: "same" = the merge
 *  (LinkArtistDialog), "persona" = PersonaDialog. One dialog per job (his
 *  call, 2026-10-04 — the tabbed three-in-one is gone); Split has always
 *  opened the split editor straight from its own row button. */
type IdentityMode = "same" | "persona";
import { MATCH_LOCK_TITLE, useLibraryRuns, useMatchLock } from "@/hooks/libraryRuns";
import { MatchRunStrip } from "@/components/LibraryRunUi";

/** The metadata matching/cleaning center — the permanent home for a music
 *  library's external-source state. Two entrances: the import wizard's final
 *  step embeds it, and the sidebar opens it any time after. Sections: match
 *  summary + re-run, uncertain matches, artist merges, unmatched albums
 *  (manual search), incomplete tags (informational — the files imported via
 *  fallbacks and play fine), unreadable files, and the undoable log of what
 *  the automatic pass applied. */

interface MbSuggestion {
  id: number;
  kind: string;
  payload: {
    // album_match
    album_id?: number;
    album_title?: string;
    artist_title?: string | null;
    album_date?: string | null;
    album_tracks?: number;
    /** Library side of the question, injected at read time by mb_get_review. */
    library_tracks?: number;
    library_versions?: number;
    /** Per-version track counts, default first — present when versions > 1. */
    library_version_tracks?: number[];
    /** The fingerprints put (some of) the candidates here — their titles
     *  aren't this album's, which is why the pass offered rather than
     *  applied. */
    by_fingerprints?: boolean;
    /** The fingerprints' side, injected at read time by mb_get_review:
     *  tracks they identified, tracks still being printed, and each
     *  candidate's support in tracks (by group id). */
    fingerprints?: {
      printable: number;
      waiting: number;
      identified: number;
      support: Record<string, number>;
    };
    /** Candidate release groups — the pass no longer guesses a pressing. */
    groups?: {
      group_id: string;
      title: string;
      artist: string;
      album_type: string | null;
      first_release_date: string | null;
      disambiguation: string | null;
      score: number;
    }[];
    // artist_merge
    keep_id?: number;
    keep_title?: string;
    other_name?: string;
    // artist_split / artist_match
    artist_id?: number;
    artist_name?: string;
    parts?: string[];
    /** artist_match: the few MusicBrainz artists answering to this name —
     *  the pass never picks between same-named strangers, the user does. */
    candidates?: {
      mbid: string;
      title: string;
      subtitle: string;
      detail: string | null;
      score: number;
      /** MB's English artist-name alias when the canonical is another
       *  script — absent on suggestions stored before this existed. */
      en_name?: string | null;
    }[];
    /** artist_match: where the artist is credited in YOUR library — the
     *  memory jog for a feature-only name. album alone = credited on that
     *  album; track + album = a feature; track alone = a loose track.
     *  group_id links to the album's matched MB release group, so the user
     *  can drill to a release, find the track, and compare its credited
     *  artist against the candidate. */
    appearances?: { track?: string; album?: string | null; group_id?: string | null }[];
    appearance_count?: number;
  };
}

type MbAlbumState = "release" | "album" | "notfound" | "unchecked";

interface MbAlbumRow {
  album_id: number;
  title: string;
  artist_title: string | null;
  state: MbAlbumState;
  gap_ours: number;
  gap_mb: number;
  /** Every credited artist's id — the map hangs the album's chip under each
   *  of their rows (albums have no single owning parent). */
  artist_ids: number[];
  /** User said "stop counting this" — gray on the map, out of every count. */
  ignored: boolean;
  /** User declared the album deliberately partial — missing release tracks
   *  are expected and stop surfacing/counting. */
  partial: boolean;
  /** Version counts: state 'release' now means EVERY version is resolved
   *  (pinned or declared); the map shows resolved/releases on multi-version
   *  cards so a half-pinned card can't read as done. */
  releases: number;
  resolved_releases: number;
  /** First release still lacking a pin or a declared-none row — where the
   *  title link lands. null when every release is resolved. */
  focus_release_id: number | null;
  /** Another separate album on the same release group — they combine on
   *  their own once both hold a release match; until then, the chip. */
  same_group: { album_id: number; title: string } | null;
  /** The pass's release verdict for the focus release: 'equivalent'
   *  (identical pressings — `resolve_preselect` applies in one click),
   *  'narrowed' (a short list, first in the picker), 'none', or null when
   *  unjudged. `resolve_count` = releases that fit. */
  resolve_kind: string | null;
  resolve_count: number;
  resolve_preselect: string | null;
}

interface MbChange {
  /** The batch — one ACTION, however many rows it wrote. Undo takes this. */
  id: number;
  kind: string;
  label: string;
  undone: boolean;
  created_at: string;
  /** Rows this action wrote; 1 for most. */
  change_count: number;
  kinds: string[];
}

interface MbGapRow {
  /** "ours" — in your library; "mb" — on the matched release. */
  side: "ours" | "mb";
  disc: number;
  position: number;
  title: string;
  /** MusicBrainz's title at the same slot, when both sides have one. */
  counterpart: string | null;
  /** The diff's release folder — names the slot for Accept. */
  folder_path: string;
  /** Which pairing witness failed at a shared slot: the loose title check,
   *  the five-second length window, or both (= probably a different song).
   *  A title match pairs on its own unless the length is off by more than
   *  fifteen seconds, so a same-title row here is a big gap, not a rip's
   *  usual couple of seconds. */
  title_off: boolean;
  length_off: boolean;
}

interface MbGapAlbum {
  album_id: number;
  title: string;
  artist_title: string | null;
  /** Which release of a multi-version card this diff belongs to. */
  release_label: string | null;
  /** That release's row id — the album page opens onto it. */
  release_id: number | null;
  rows: MbGapRow[];
}

type MbArtistState = "matched" | "notfound" | "unchecked";

interface MbArtistRow {
  artist_id: number;
  title: string;
  state: MbArtistState;
  album_count: number;
  /** User said "stop counting this" — gray on the map, out of every count. */
  ignored: boolean;
  /** Credited albums carrying a group match — the pass derives the id from
   *  their credits. */
  matched_albums: number;
  /** Matched evidence the pass hasn't walked yet for this name; false with
   *  matched albums = every walk came back empty (the credits name other
   *  artists — Split or "Is really" is the fix). */
  evidence_left: boolean;
  /** Dead-end rows where the evidence names exactly ONE other artist for an
   *  album this one is credited on alone: the row's yes/no. Accept matches
   *  the page to that id; Not the same drops the question. */
  credit_hint: { mbid: string; name: string; album_id: number; album_title: string } | null;
}

interface MbReview {
  suggestions: MbSuggestion[];
  albums: MbAlbumRow[];
  artists: MbArtistRow[];
  gaps: MbGapAlbum[];
  changes: MbChange[];
}

export interface MusicMatchState {
  running: boolean;
  /** Album versions the pass narrowed to a short list of releases, still
   *  unpinned — step 3's "with suggestions". Absent on older builds. */
  releases_narrowed?: number;
  /** Albums never asked about — NOT the artist-scoped retries (those have
   *  their own re-check rows in the queue; see retry_albums). */
  unchecked: number;
  retry_albums: number;
  /** Artists without an MBID — the pass's artist phase workload. */
  unchecked_artists: number;
  pending_suggestions: number;
  unmatched: number;
  matched: number;
}

interface TagFallbackRow {
  track_id: number;
  file_path: string;
  missing: string[];
}

interface ScanIssueRow {
  file_path: string;
  reason: string;
}

/** Albums whose files are the same media (every track's content hash
 *  matches) — a copy left behind. Flagged under File problems, never
 *  touched: the fix is a folder deleted at the source, then a rescan. */
interface DuplicateAlbum {
  id: number;
  title: string;
  credit: string;
  folder_path: string;
  track_count: number;
}
interface DuplicateGroup {
  key: string;
  albums: DuplicateAlbum[];
}

/** Everything one refresh fetches, kept per library after the page unmounts.
 *  Arriving again paints the last picture at once and refetches behind it
 *  (the fetch is seven calls, the review alone walking every artist and
 *  album — the whole arrival wait). Nothing invalidates it: the silent
 *  refetch on every arrival, and the refreshes every mutation already
 *  triggers, keep it honest. The pass queue is NOT in here: it comes live
 *  from usePendingWork, so the banner never shows a stale queue while the
 *  review reloads. */
interface CenterSnapshot {
  review: MbReview;
  matchState: MusicMatchState;
  fallbacks: TagFallbackRow[];
  issues: ScanIssueRow[];
  unlinked: UnlinkedCredit[];
  clusters: IdentityCluster[];
  duplicates: DuplicateGroup[];
  onlineEnabled: boolean;
  /** A matching pass has completed for this library (library_setting
   *  mb_pass_ran) — until it has, the map leads with step 0: run it. */
  passRan: boolean;
  /** A pass is queued to start when the fingerprint job ends
   *  (library_setting mb_pass_after_fingerprints, the pass gate's "Run
   *  when done"); the backend consumes it at the job's end. */
  passQueued: boolean;
  /** Open shape hints (albums that look like one album): the guide's
   *  shape step shows only while there are some. */
  shapeHintCount: number;
}
const centerCache = new Map<string, CenterSnapshot>();

// Map nodes are plain buttons: a click opens the match dialog, which
// carries Ignore / Un-ignore itself. (Each node used to wrap its own
// context menu for the same two actions — 2.3K menu roots on arrival.)
/** Decision controls while a click's apply or the page's refresh is in
 *  flight (busy, not a pass): the hover text that says why. */
const PAGE_BUSY_TITLE = "The page is updating — one moment";

function AlbumChip({
  al,
  onOpen,
}: {
  al: MbAlbumRow;
  onOpen: (albumId: number) => void;
}) {
  return (
    <button
      onClick={() => onOpen(al.album_id)}
      title={al.title}
      className={`max-w-48 truncate rounded border px-1.5 py-0.5 text-[11px] transition-colors hover:brightness-125 ${
        al.ignored
          ? "border-transparent bg-muted text-muted-foreground"
          : al.state === "release"
            ? "border-emerald-500/60 bg-emerald-500/20 text-emerald-200"
            : al.state === "album"
              // Text is the gold token pulled toward white (their call,
              // 2026-10-20) — still the token, so it follows the theme.
              ? "border-primary/60 bg-primary/10 text-[color-mix(in_oklch,var(--primary),white_30%)]"
              : "border-red-500/60 bg-transparent text-red-300"
      }`}
    >
      {al.title}
      {/* Multi-version cards say how much of the release stage is done —
          gold with 1/3 instead of a green that rounds up. */}
      {al.releases > 1 && !al.ignored && (
        <span className="opacity-75"> · {al.resolved_releases}/{al.releases}</span>
      )}
    </button>
  );
}

/** One wall row: the artist, then its album chips wrapping beside it.
 *  Memoized so a slice move re-renders only the rows entering the window;
 *  the rows staying keep their elements (the album list per artist is the
 *  same array across the wall's own re-renders). */
const MapRow = memo(function MapRow({
  artist,
  albums,
  onMatchArtist,
  onMatchAlbum,
}: {
  artist: MbArtistRow;
  albums: MbAlbumRow[];
  onMatchArtist: (artistId: number) => void;
  onMatchAlbum: (albumId: number) => void;
}) {
  const a = artist;
  return (
    <div className="flex items-start gap-2">
      <button
        onClick={() => onMatchArtist(a.artist_id)}
        title={a.title}
        className={`flex w-44 shrink-0 items-center gap-1.5 rounded px-1.5 py-0.5 text-left text-xs transition-colors hover:bg-accent/50 ${
          a.ignored ? "text-muted-foreground" : ""
        }`}
      >
        <span
          className={`inline-block size-2 shrink-0 rounded-full border ${
            a.ignored
              ? "border-transparent bg-muted-foreground/40"
              : a.state === "matched"
                ? "border-emerald-500 bg-emerald-500"
                : "border-red-500 bg-transparent"
          }`}
        />
        <span className="min-w-0 truncate">{a.title}</span>
      </button>
      <div className="flex min-w-0 flex-1 flex-wrap gap-1">
        {albums.map((al) => (
          <AlbumChip key={al.album_id} al={al} onOpen={onMatchAlbum} />
        ))}
      </div>
    </div>
  );
});

const NO_ALBUMS: MbAlbumRow[] = [];
const NO_ARTISTS: MbArtistRow[] = [];

/** Artists with no albums here — features and loose-track credits. No
 *  children to branch, so they cluster as their own strip. Its own memoized
 *  component: hundreds of chips built inline in the center's render made
 *  every center render pay for them (React's dev build captures a stack per
 *  element — the whole arrival wait on a cached visit). */
const FeatureStrip = memo(function FeatureStrip({
  artists,
  onMatchArtist,
}: {
  artists: MbArtistRow[];
  onMatchArtist: (artistId: number) => void;
}) {
  return (
    <div>
      <h4 className="mb-1.5 mt-2 text-xs font-semibold uppercase tracking-wide text-muted-foreground">
        Feature artists
      </h4>
      <div className="flex flex-wrap gap-1">
        {artists.map((a) => {
          return (
            <button
              key={a.artist_id}
              onClick={() => onMatchArtist(a.artist_id)}
              title={a.title}
              className={`flex max-w-48 items-center gap-1.5 rounded border px-1.5 py-0.5 text-[11px] transition-colors hover:brightness-125 ${
                a.ignored
                  ? "border-transparent bg-muted text-muted-foreground"
                  : a.state === "matched"
                    ? "border-emerald-500/60 bg-emerald-500/20 text-emerald-200"
                    : "border-red-500/60 bg-transparent text-red-300"
              }`}
            >
              <span className="min-w-0 truncate">{a.title}</span>
            </button>
          );
        })}
      </div>
    </div>
  );
});

/** The map's artist wall: one row per owner artist, its album chips
 *  wrapping beside it. Windowed — only the rows near the viewport mount
 *  and the wall pads itself for the rest (row heights vary with the chip
 *  wrap, so they're measured as they mount). Its own component so a scroll
 *  step re-renders these ~50 rows, not the whole center. */
const MapWall = memo(function MapWall({
  rows,
  albumsByArtist,
  onMatchArtist,
  onMatchAlbum,
  resetKey,
}: {
  rows: MbArtistRow[];
  albumsByArtist: Map<number, MbAlbumRow[]>;
  onMatchArtist: (artistId: number) => void;
  onMatchAlbum: (albumId: number) => void;
  resetKey: string;
}) {
  const wallRef = useRef<HTMLDivElement | null>(null);
  const wall = useGridWindow({
    gridRef: wallRef,
    count: rows.length,
    estimateRowHeight: 26,
    // Generous: rows vary in height and a flick covers a lot of them.
    overscan: 16,
    resetKey,
  });
  return (
    <div
      ref={wallRef}
      className="flex flex-col gap-1.5"
      style={{ paddingTop: wall.padTop, paddingBottom: wall.padBottom }}
    >
      {rows.slice(wall.start, wall.end).map((a) => (
        <MapRow
          key={a.artist_id}
          artist={a}
          albums={albumsByArtist.get(a.artist_id) ?? NO_ALBUMS}
          onMatchArtist={onMatchArtist}
          onMatchAlbum={onMatchAlbum}
        />
      ))}
    </div>
  );
});

interface MetadataCenterProps {
  libraryId: string;
  /** Re-fetch trigger — bump to reload (e.g. when the hosting dialog opens). */
  reloadKey?: number;
  /** Fired after library data changes underneath (match applied, undo,
   *  suggestion resolved, or a re-run pass landing) so the host can refresh
   *  the pages behind this panel. */
  onChanged?: () => void;
  /** Reports the pending-decision count after every load — the wizard shows
   *  it beside Finish as a pointer (never a gate). */
  onDecisionsChange?: (pending: number) => void;
  /** "Run a matching pass" was requested. Wizard hosts jump their stepper
   *  back to the match step; without this the request opens the match-only
   *  wizard through the sidebar window event. */
  onRunPass?: () => void;
  /** An album title was clicked: open its page, switched onto `releaseId`
   *  when the row names a release still needing a pick. Hosts that can't
   *  navigate (the wizard) leave this unset and titles stay plain text. */
  /** releaseId switches the page onto that release; trackId scrolls to and
   *  selects that row (the two are never sent together). */
  onOpenAlbum?: (albumId: number, title: string, releaseId: number | null, trackId?: number) => void;
  /** An artist name was clicked: open their page. Same host rule. */
  onOpenArtist?: (artistId: number, name: string) => void;
  /** The guide's shape row: open the library's Albums page (the real one,
   *  not this page's Albums tab) — where rows get combined. */
  onOpenAlbums?: () => void;
  /** Land on this pane and card instead of the map; a new nonce re-lands. */
  focus?: CenterFocus | null;
}

type PaneId =
  | "sources"
  | "map"
  | "albums"
  | "artists"
  | "credits"
  | "gaps"
  | "files"
  | "history";

/** A credit name resolving to no artist — the residue the scan refused to
 *  guess about (usually a lookalike routed to a merge suggestion instead of
 *  spawning a duplicate page). */
interface UnlinkedCredit {
  name: string;
  track_count: number;
  album_count: number;
  near_miss_id: number | null;
  near_miss_title: string | null;
}

/** Album states, in the order the rail's warning count reads them. The lists
 *  group these into identified (release, album) and not (notfound, unchecked). */
const STATE_ORDER: MbAlbumState[] = ["release", "album", "notfound", "unchecked"];

/** A titled block that stays shut until asked. For lists that are long by
 *  nature and not actionable here — file paths the user fixes elsewhere. */
function Collapsible({
  title,
  note,
  open,
  onToggle,
  children,
}: {
  title: string;
  note?: string;
  open: boolean;
  onToggle: () => void;
  children: React.ReactNode;
}) {
  return (
    <section>
      <button
        onClick={onToggle}
        className="flex w-full items-center gap-1.5 text-xs font-semibold uppercase tracking-wide text-muted-foreground hover:text-foreground"
      >
        <ChevronRight size={13} className={open ? "rotate-90 transition-transform" : "transition-transform"} />
        {title}
      </button>
      {open && (
        <>
          {note && <p className="mb-2 mt-1.5 text-xs text-muted-foreground">{note}</p>}
          <div className="overflow-hidden rounded-md border text-sm">{children}</div>
        </>
      )}
    </section>
  );
}

interface ClusterMember {
  /** null = a bare credit spelling with no artist page of its own. */
  artist_id: number | null;
  name: string;
  albums: number;
  unmatched_albums: number;
  tracks: number;
  mbid: string | null;
}

interface IdentityCluster {
  key: string;
  /** Most-albums-first — members[0] is the natural survivor default. */
  members: ClusterMember[];
  /** Unmatched albums across members: pass work resolving this unlocks. */
  unlocks: number;
}

interface ClusterCandidate {
  kind: string;
  mbid: string;
  title: string;
  subtitle: string;
  detail: string | null;
  score: number;
  /** MB's English artist-name alias when the canonical is another script. */
  en_name: string | null;
}

/** One MB search for the whole cluster: confirming a candidate merges every
 *  spelling into the survivor, matches it, and lets the ordinary artist-match
 *  path adopt MusicBrainz's canonical name — so which tag spelling "survives"
 *  stops mattering. */
function ClusterMatchDialog({
  libraryId,
  cluster,
  survivorId,
  onOpenChange,
  onDone,
}: {
  libraryId: string;
  cluster: IdentityCluster;
  survivorId: number;
  onOpenChange: (open: boolean) => void;
  onDone: () => void;
}) {
  const survivorName =
    cluster.members.find((m) => m.artist_id === survivorId)?.name ?? cluster.members[0]?.name ?? "";
  const [query, setQuery] = useState(survivorName);
  const [results, setResults] = useState<ClusterCandidate[] | null>(null);
  const [searching, setSearching] = useState(false);
  const mbBusy = useMbBusy();
  const [applying, setApplying] = useState<string | null>(null);
  const locked = useMatchLock(libraryId);
  // Per-candidate "adopt the English name instead of the canonical script".
  const [useEnglish, setUseEnglish] = useState<Record<string, boolean>>({});
  const searchedOnce = useRef(false);

  const search = async (q: string) => {
    if (!q.trim()) return;
    setSearching(true);
    try {
      const rows = await invoke<ClusterCandidate[]>("mb_search_entity", {
        kind: "artist",
        query: q,
      });
      setResults(rows);
    } catch (e) {
      toast.error(String(e));
      setResults([]);
    } finally {
      setSearching(false);
    }
  };
  useEffect(() => {
    if (!searchedOnce.current) {
      searchedOnce.current = true;
      search(survivorName);
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const apply = async (mbid: string, preferredName?: string | null) => {
    setApplying(mbid);
    try {
      await invoke("mb_resolve_cluster", {
        libraryId,
        survivorId,
        mergeArtistIds: cluster.members
          .filter((m) => m.artist_id != null && m.artist_id !== survivorId)
          .map((m) => m.artist_id as number),
        mergeNames: cluster.members.filter((m) => m.artist_id == null).map((m) => m.name),
      });
      await invoke("mb_apply_entity_match", {
        kind: "artist",
        entityId: survivorId,
        mbid,
        preferredName: preferredName ?? null,
      });
      toast.success(
        `${cluster.members.length} spellings resolved to one matched artist.`,
      );
      onOpenChange(false);
      onDone();
    } catch (e) {
      toast.error(String(e));
      setApplying(null);
    }
  };

  // Skeleton rows after 500ms of a search in flight; results fade in.
  const showSkeleton = useSkeletonDelay(searching || results === null);
  const listKey = results ? `${results.length}:${results[0]?.mbid ?? ""}` : "none";

  return (
    <Dialog open onOpenChange={onOpenChange}>
      {/* STATIC height (modal rule): the candidate list scrolls in the body. */}
      <DialogContent size="md" height="30rem">
        <DialogHeader>
          <DialogTitle>Who is this artist?</DialogTitle>
        </DialogHeader>
        <DialogBody className="-mx-1 flex flex-col gap-3 overflow-x-hidden px-1 pb-1">
        <p className="text-xs text-muted-foreground">
          Confirming merges {cluster.members.map((m) => `“${m.name}”`).join(", ")} into one page,
          matches it to MusicBrainz, and adopts the canonical name — every old spelling lives on as
          an alias. Undoable from History.
        </p>
        <div className="flex shrink-0 gap-2">
          <Input
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter") search(query);
            }}
            placeholder="Search MusicBrainz artists, or paste an artist URL/ID…"
            className="h-8 text-sm"
          />
          <Button
            size="sm"
            variant="outline"
            className="shrink-0"
            disabled={searching}
            onClick={() => search(query)}
          >
            {searching ? <Spinner className="size-3" /> : <Search size={13} />}
          </Button>
        </div>
        <div className="rounded-md border">
          {(searching || results === null) && showSkeleton && <SkeletonRows rows={5} />}
          {!searching && results !== null && <FadeIn key={listKey}>{results.map((r, i) => (
            <div
              key={r.mbid}
              className={`flex items-center gap-2 px-2 py-1.5 ${i === 0 ? "" : "border-t"}`}
            >
              <div className="min-w-0 flex-1">
                <p className="truncate text-sm">{r.title}</p>
                <p className="truncate text-[11px] text-muted-foreground">
                  {r.subtitle}
                  {r.detail ? ` · ${r.detail}` : ""}
                </p>
                {r.en_name && (
                  <label className="mt-0.5 flex items-center gap-1.5 text-[11px] text-muted-foreground">
                    <input
                      type="checkbox"
                      checked={!!useEnglish[r.mbid]}
                      onChange={(e) =>
                        setUseEnglish((m) => ({ ...m, [r.mbid]: e.target.checked }))
                      }
                    />
                    use alias “{r.en_name}”
                  </label>
                )}
              </div>
              <button
                type="button"
                className="shrink-0 text-[11px] text-muted-foreground underline underline-offset-2 hover:text-foreground disabled:pointer-events-none disabled:opacity-50"
                onClick={() => openUrl(`https://musicbrainz.org/artist/${r.mbid}`)}
              >
                view
              </button>
              <Button
                size="sm"
                disabled={applying !== null || locked}
                title={locked ? MATCH_LOCK_TITLE : undefined}
                onClick={() => apply(r.mbid, useEnglish[r.mbid] ? r.en_name : null)}
              >
                {applying === r.mbid && <Spinner className="size-3" />}
                Yes, it&apos;s them
              </Button>
            </div>
          ))}</FadeIn>}
          {(searching || results === null) && showSkeleton && mbBusy && (
            <p className="border-t px-2 py-1.5 text-[11px] text-muted-foreground">
              MusicBrainz is busy — retrying…
            </p>
          )}
          {!searching && results !== null && results.length === 0 && (
            <p className="flex items-center gap-1.5 px-2 py-1.5 text-[11px] text-muted-foreground">
              <Search size={12} />
              No candidates found
            </p>
          )}
        </div>
        </DialogBody>
      </DialogContent>
    </Dialog>
  );
}

/** One suspected identity, every spelling of it, and the whole resolution in
 *  one card — replaces the old pairwise "Merge A into B" cards, which never
 *  showed how many spellings existed or what name would come out the end. */
function ClusterCard({
  cluster,
  busy,
  busyKey,
  onMatch,
  onMergeOnly,
  onMergeAndSplit,
  onDismiss,
  tone,
  applying,
}: {
  cluster: IdentityCluster;
  busy: boolean;
  busyKey: string | null;
  onMatch: (cluster: IdentityCluster, survivorId: number) => void;
  onMergeOnly: (cluster: IdentityCluster, survivorId: number) => void;
  /** Merge every spelling into the survivor, then open the split editor on
   *  it — for joint names ("Drake & Lil Wayne" / "Drake, Lil Wayne"): the
   *  merge makes the other spellings aliases, and a split is keyed by every
   *  alias, so one split then covers all of them. Offered on every
   *  cluster (user's call — no guessing from the text which ones are joint). */
  onMergeAndSplit: (cluster: IdentityCluster, survivorId: number) => void;
  onDismiss: (cluster: IdentityCluster) => void;
  /** Section colour: owners (albums here) red, feature-only gold. */
  tone: "owner" | "feature";
  /** A member is the target of a queued apply (Merge & split's job): the
   *  card stays, inert, until the drain refresh takes it (their call,
   *  2026-10-20 — the buttons stayed live under the footer's "applying"). */
  applying: boolean;
}) {
  const inert = busy || applying;
  const pages = cluster.members.filter((m) => m.artist_id != null);
  const matchedPages = pages.filter((m) => m.mbid);
  const distinctIds = new Set(matchedPages.map((m) => m.mbid)).size;
  // A matched member is the only safe survivor (the absorbed page's own id
  // would be lost); otherwise the biggest page leads.
  const defaultSurvivor = (matchedPages[0] ?? pages[0])?.artist_id ?? null;
  const [survivor, setSurvivor] = useState<number | null>(defaultSurvivor);
  const effSurvivor = pages.some((m) => m.artist_id === survivor) ? survivor : defaultSurvivor;
  const survivorName = cluster.members.find((m) => m.artist_id === effSurvivor)?.name;
  // Exactly one matched member = identity already settled; merging into it is
  // a one-click quick win, no MB search needed.
  const identityKnown = distinctIds === 1 && matchedPages.length >= 1;
  // Two members holding DIFFERENT MusicBrainz ids are provably different
  // artists — merging is off the table; only ejections make sense.
  const conflicted = distinctIds >= 2;

  // Radios only when there is a real choice of survivor: two or more
  // pages that could lead. One matched page (the only safe survivor) or
  // one page among bare spellings is no choice, and two radios with one
  // greyed out read as a question that isn't being asked (their call,
  // 2026-10-20) — the button names the survivor instead.
  const choices = conflicted ? 0 : pages.filter((m) => !(identityKnown && !m.mbid)).length;
  const pickable = choices >= 2;

  const counts = (m: ClusterMember) => {
    const parts = [
      m.albums > 0 && `${m.albums} album${m.albums === 1 ? "" : "s"}`,
      m.tracks > 0 && `${m.tracks} track credit${m.tracks === 1 ? "" : "s"}`,
    ].filter(Boolean);
    return parts.length > 0 ? parts.join(" · ") : "credits only";
  };

  return (
    <div
      data-flip-id={`cluster-${cluster.key}`}
      className={`rounded-md border p-3 ${tone === "owner" ? "border-red-500/30" : "border-primary/30"}`}
    >
      <div className="mb-2 flex items-center justify-between gap-3">
        <p className="min-w-0 text-sm font-medium">
          <GitMerge size={14} className="mr-1.5 inline text-muted-foreground" />
          One artist, {cluster.members.length} spellings?
        </p>
        {/* The other answer: every non-primary spelling becomes (or stays)
            its own artist — a withheld spelling gets its page — and the
            merge is never re-suggested. */}
        <button
          type="button"
          disabled={inert}
          onClick={() => onDismiss(cluster)}
          title="Each spelling is a separate artist — one without a page gets its own"
          className="shrink-0 text-[11px] text-muted-foreground underline underline-offset-2 hover:text-foreground disabled:pointer-events-none disabled:opacity-50"
        >
          {busyKey === `dismiss:${cluster.key}` ? <Spinner className="size-3" /> : "they’re different artists"}
        </button>
      </div>
      <div className="mb-2 overflow-hidden rounded-md border">
        {cluster.members.map((m, i) => (
          <label
            // A page and a bare credit can share the exact spelling (an
            // unlinked credit beside the page it means) — the id and the
            // position keep the keys apart.
            key={`${m.artist_id ?? "credit"}|${m.name}|${i}`}
            className={`flex items-center gap-2 py-1.5 pr-2 ${pickable ? "pl-2" : "pl-3"} ${
              i === 0 ? "" : "border-t"
            } ${pickable && m.artist_id != null ? "cursor-pointer" : ""}`}
          >
            {pickable && (
              <input
                type="radio"
                disabled={m.artist_id == null || inert || (identityKnown && !m.mbid)}
                checked={effSurvivor === m.artist_id && m.artist_id != null}
                onChange={() => setSurvivor(m.artist_id)}
                className="accent-primary"
              />
            )}
            <span className="min-w-0 flex-1">
              <span className="block truncate text-sm">“{m.name}”</span>
              <span className="block text-[11px] text-muted-foreground">{counts(m)}</span>
            </span>
            {m.mbid && (
              <span className="shrink-0 rounded bg-emerald-500/15 px-1.5 py-0.5 text-[10px] text-emerald-300">
                matched
              </span>
            )}
          </label>
        ))}
      </div>
      {conflicted ? (
        <p className="text-[11px] text-muted-foreground">
          Two of these hold different MusicBrainz identities — provably separate artists. Dismiss
          the suggestion to stop it appearing.
        </p>
      ) : (
        <div className="flex flex-wrap items-center gap-2">
          {identityKnown ? (
            <Button
              size="sm"
              className="gap-1.5"
              disabled={inert || effSurvivor == null}
              onClick={() => onMergeOnly(cluster, effSurvivor as number)}
            >
              {busyKey === `cluster:${cluster.key}` && <Spinner className="size-3" />}
              Merge all into “{survivorName}”
            </Button>
          ) : (
            <>
              <Button
                size="sm"
                className="gap-1.5"
                disabled={inert || effSurvivor == null}
                onClick={() => onMatch(cluster, effSurvivor as number)}
              >
                Match…
              </Button>
              <Button
                size="sm"
                variant="outline"
                className="gap-1.5"
                disabled={inert || effSurvivor == null}
                onClick={() => onMergeOnly(cluster, effSurvivor as number)}
              >
                {busyKey === `cluster:${cluster.key}` && <Spinner className="size-3" />}
                Merge only
              </Button>
            </>
          )}
          <Button
            size="sm"
            variant="outline"
            className="gap-1.5"
            disabled={inert || effSurvivor == null}
            title="Merge the spellings, then split the result into its members"
            onClick={() => onMergeAndSplit(cluster, effSurvivor as number)}
          >
            <Scissors size={12} />
            Merge & split…
          </Button>
          {applying ? (
            <span className="flex items-center gap-1.5 text-[11px] text-muted-foreground">
              <Spinner className="size-3" />
              applying…
            </span>
          ) : (
            identityKnown && (
              <span className="text-[11px] text-muted-foreground">
                already matched — one click finishes it
              </span>
            )
          )}
        </div>
      )}
    </div>
  );
}

// memo: the lists hold hundreds of these, and the page re-renders on every
// state change (a radio, the busy key). With stable callbacks from the
// page, a row only re-renders when ITS data changes.
/** The order the uncertain-album card lists its candidates in. The payload
 *  keeps MusicBrainz's search order, which for same-titled groups by the
 *  same artist is a relevance tie broken by index order — it tends to float
 *  the later, more-linked entry (a reissue, a compilation) above the one a
 *  library actually holds. So: studio albums, then EPs, singles,
 *  compilations and the rest; oldest first within a type. Render-time only
 *  — stored payloads are untouched, so every card lines up at once. */
const GROUP_TYPE_RANK: Record<string, number> = { album: 0, ep: 1, single: 2, compilation: 3 };
function sortGroupCandidates<
  T extends { album_type: string | null; first_release_date: string | null },
>(groups: T[]): T[] {
  const rank = (t: string | null) => (t == null ? 5 : (GROUP_TYPE_RANK[t] ?? 4));
  return [...groups].sort(
    (a, b) =>
      rank(a.album_type) - rank(b.album_type) ||
      (a.first_release_date ?? "9999").localeCompare(b.first_release_date ?? "9999"),
  );
}

const ArtistRow = memo(function ArtistRow({
  a,
  first,
  onMatch,
  onSplit,
  onLink,
  onIgnore,
  onPersona,
  onOpen,
  onAcceptCredit,
  onDismissCredit,
  disabled,
  odd,
  locked,
  lockTitle,
  matchAlbumId,
  onMatchAlbum,
}: {
  a: MbArtistRow;
  first: boolean;
  onMatch: (id: number) => void;
  /** Rows with a credit_hint: Accept = match to the credited artist; Not
   *  the same = drop the question. With both given, the hint row shows
   *  only these and Ignore — the yes/no IS the decision. */
  onAcceptCredit?: (a: MbArtistRow) => void;
  onDismissCredit?: (a: MbArtistRow) => void;
  /** The page is busy (an apply, its refresh, a pass): every decision
   *  control greys out, with `lockTitle` as the hover text — unlike
   *  `disabled`, which is this row's own reason (its cluster card first). */
  locked?: boolean;
  lockTitle?: string;
  /** Via-album rows: the one unmatched album a Match-album click opens. */
  matchAlbumId?: number;
  onMatchAlbum?: (albumId: number) => void;
  /** Name link → the artist page (undefined = host can't navigate). */
  onOpen?: (a: MbArtistRow) => void;
  /** Unidentified rows only — a name MusicBrainz can't place is very often
   *  several artists in one tag, and that is the fix. */
  onSplit?: (a: MbArtistRow) => void;
  /** Unidentified rows only — the OTHER wrong-name fix: the tag is one
   *  artist under the wrong name ("God" → Kanye West), so fold it in. */
  onLink?: (a: MbArtistRow) => void;
  /** Unidentified rows only — "not on MusicBrainz, stop counting this":
   *  the artist goes gray on the map and leaves every pass and count. */
  onIgnore?: (a: MbArtistRow) => void;
  /** Any row — link this artist as a persona of another (independent
   *  identity, same human). Matched or not: personas carry their own ids. */
  onPersona?: (a: MbArtistRow) => void;
  /** A pending suggestion owns the row — answer or dismiss it first; the
   *  manual actions unlock once it's gone (hover explains). */
  disabled?: boolean;
  /** Every other row tints (their call, 2026-10-20); lists that wrap the
   *  row tint the wrapper instead. */
  odd?: boolean;
}) {
  const off = disabled || locked;
  const lockHint = locked && !disabled ? lockTitle ?? PAGE_BUSY_TITLE : undefined;
  // The yes/no row: Accept / Not the same / Ignore, nothing else — the
  // search, alias, persona and split routes come back after "Not the same".
  const hintRow = a.state !== "matched" && !!a.credit_hint && !!onAcceptCredit && !!onDismissCredit;
  // Disabled buttons swallow pointer events, so the hover hint rides a
  // wrapper span around each one.
  const withHint = (btn: React.ReactNode, key: string) =>
    disabled ? (
      <TooltipProvider key={key}>
        <Tooltip>
          <TooltipTrigger render={<span className="shrink-0" />}>{btn}</TooltipTrigger>
          <TooltipContent>answer the “one artist, N spellings?” card first</TooltipContent>
        </Tooltip>
      </TooltipProvider>
    ) : (
      btn
    );
  return (
    <div
      className={`flex items-center gap-1.5 px-3 py-1.5 text-sm ${first ? "" : "border-t"} ${
        odd ? "bg-muted/20" : ""
      }`}
    >
      <span className="min-w-0 flex-1 truncate">
        {onOpen ? (
          <button
            type="button"
            className="underline-offset-2 hover:underline"
            title="Open this artist's page"
            onClick={() => onOpen(a)}
          >
            {a.title}
          </button>
        ) : (
          a.title
        )}
        <span className="ml-1.5 text-[11px] text-muted-foreground">
          {a.album_count} {a.album_count === 1 ? "release" : "releases"}
        </span>
        {/* Where the artist stands with the pass's evidence walk (their ask,
            2026-10-20). A matched album with unwalked credits: the next
            pass may identify them from it. Every walk done and still no
            id: the matched credits name OTHER artists, so the fix is a
            Split (several in one tag) or an "Is really" (one under another
            name) — not another album match. Neither: the name search was
            the dead end, so point at the album route. */}
        {a.state !== "matched" && a.credit_hint ? (
          // The yes/no state (their ask, 2026-10-25): the evidence names
          // one artist for an album this name is credited on alone — say
          // who, and let Accept / Not the same answer it.
          <span className="ml-1.5 text-[11px] text-primary/90">
            MusicBrainz credits “{a.credit_hint.album_title}” to{" "}
            <span className="font-medium">{a.credit_hint.name}</span>, not this name
          </span>
        ) : a.state !== "matched" && a.matched_albums > 0 ? (
          <span className="ml-1.5 text-[11px] text-primary/90">
            {a.evidence_left
              ? `${a.matched_albums} ${a.matched_albums === 1 ? "album" : "albums"} matched — the next matching pass checks its credits for this name`
              : `its matched ${a.matched_albums === 1 ? "album credits" : "albums credit"} other names — won't resolve on its own: Split if this is several artists, Is really… if it's one under another name`}
          </span>
        ) : (
          a.state === "notfound" &&
          a.album_count > 0 && (
            <span className="ml-1.5 text-[11px] text-primary/90">
              not on MusicBrainz — match their albums
            </span>
          )
        )}
      </span>
      {/* Via-album rows lead with the route that works: the one unmatched
          album's match dialog. The artist actions stay, after it. */}
      {onMatchAlbum &&
        matchAlbumId != null &&
        withHint(
          <Button
            size="sm"
            variant="ghost"
            className="h-6 shrink-0 gap-1 px-2 text-xs text-primary hover:text-primary"
            disabled={off}
            title={lockHint}
            onClick={() => onMatchAlbum(matchAlbumId)}
          >
            <Disc3 size={12} />
            Match album
          </Button>,
          "match-album",
        )}
      {hintRow && (
        <>
          {withHint(
            <Button
              size="sm"
              variant="ghost"
              className="h-6 shrink-0 gap-1 px-2 text-xs text-primary hover:text-primary"
              disabled={off}
              title={lockHint ?? `Match this page to ${a.credit_hint!.name} on MusicBrainz`}
              onClick={() => onAcceptCredit!(a)}
            >
              <Check size={12} />
              Accept
            </Button>,
            "accept-credit",
          )}
          {withHint(
            <Button
              size="sm"
              variant="ghost"
              className="h-6 shrink-0 gap-1 px-2 text-xs"
              disabled={off}
              title={lockHint ?? "Keep this as its own, unmatched artist"}
              onClick={() => onDismissCredit!(a)}
            >
              <X size={12} />
              Not the same
            </Button>,
            "dismiss-credit",
          )}
        </>
      )}
      {/* An identified artist's button states the fact rather than repeating
          the invitation — it still opens the dialog, where you can look at
          the id or unmatch. */}
      {!hintRow &&
        withHint(
        <Button
          size="sm"
          variant="ghost"
          className={`h-6 shrink-0 gap-1 px-2 text-xs ${
            a.state === "matched" ? "text-emerald-400 hover:text-emerald-300" : ""
          }`}
          disabled={off}
          title={lockHint}
          onClick={() => onMatch(a.artist_id)}
        >
          {a.state === "matched" ? (
            <>
              <CircleCheck size={12} className="-translate-y-px" />
              Matched
            </>
          ) : (
            <>
              <Search size={12} />
              Match
            </>
          )}
        </Button>,
        "match",
      )}
      {onLink &&
        a.state !== "matched" &&
        !hintRow &&
        withHint(
          <Button
            size="sm"
            variant="ghost"
            className="h-6 shrink-0 gap-1 px-2 text-xs"
            disabled={off}
            title={lockHint}
            onClick={() => onLink(a)}
          >
            <Equal size={12} />
            Is really…
          </Button>,
          "alias",
        )}
      {/* Personas apply to matched artists too (they carry their own ids),
          so this one isn't gated on state. */}
      {onPersona &&
        !hintRow &&
        withHint(
          <Button
            size="sm"
            variant="ghost"
            className="h-6 shrink-0 gap-1 px-2 text-xs"
            disabled={off}
            title={lockHint}
            onClick={() => onPersona(a)}
          >
            <VenetianMask size={12} />
            Persona
          </Button>,
          "persona",
        )}
      {onSplit &&
        a.state !== "matched" &&
        !hintRow &&
        withHint(
          <Button
            size="sm"
            variant="ghost"
            className="h-6 shrink-0 gap-1 px-2 text-xs"
            disabled={off}
            title={lockHint}
            onClick={() => onSplit(a)}
          >
            <Scissors size={12} />
            Split
          </Button>,
          "split",
        )}
      {onIgnore &&
        a.state !== "matched" &&
        withHint(
          <Button
            size="sm"
            variant="ghost"
            className="h-6 shrink-0 gap-1 px-2 text-xs"
            disabled={off}
            title={lockHint}
            onClick={() => onIgnore(a)}
          >
            <CircleSlash size={12} />
            Ignore
          </Button>,
          "ignore",
        )}
    </div>
  );
});

const AlbumRow = memo(function AlbumRow({
  a,
  first,
  onMatch,
  onIgnore,
  onCombine,
  onOpen,
  onOpenSibling,
  onApplySuggested,
  locked,
  lockTitle: lockTitleProp,
  disabled,
  odd,
}: {
  a: MbAlbumRow;
  first: boolean;
  onMatch: (id: number) => void;
  /** A pending suggestion owns the row (it renders underneath, as on the
   *  artist rows since 2026-10-20) — answer or dismiss it first; the
   *  manual actions unlock once it's gone (hover explains). */
  disabled?: boolean;
  /** Every other row tints (their call, 2026-10-20); lists that wrap the
   *  row tint the wrapper instead. */
  odd?: boolean;
  /** Unidentified rows only — "not on MusicBrainz, stop counting this". */
  onIgnore?: (a: MbAlbumRow) => void;
  /** Fold this album together with another (duplicates spotted in the list). */
  onCombine?: (a: MbAlbumRow) => void;
  /** Title click → the album page (on the release still needing a pick). */
  onOpen?: (a: MbAlbumRow) => void;
  /** The same-group chip's sibling link. */
  onOpenSibling?: (albumId: number, title: string) => void;
  /** 'equivalent' rows only: apply the pass's preselected pressing — the
   *  one click the verdict leaves (their bar, 2026-10-21). */
  onApplySuggested?: (a: MbAlbumRow) => void;
  /** The page is busy — a pass running, or an apply / its refresh in
   *  flight: the three decision buttons grey out (the page's rule — every
   *  decision waits for the fresh picture); the title link stays, it's
   *  browsing. `lockTitle` says which. */
  locked?: boolean;
  lockTitle?: string;
}) {
  const identified = a.state === "release" || a.state === "album";
  const off = disabled || locked;
  const lockTitle = disabled
    ? "answer or dismiss the suggestion first"
    : locked
      ? lockTitleProp ?? MATCH_LOCK_TITLE
      : undefined;
  // Disabled buttons swallow pointer events, so the suggestion hint rides
  // a wrapper span around each one.
  const withHint = (btn: React.ReactNode, key: string) =>
    disabled ? (
      <span key={key} className="shrink-0" title={lockTitle}>
        {btn}
      </span>
    ) : (
      btn
    );
  return (
    <div
      className={`flex items-center gap-1.5 px-3 py-1.5 text-sm ${first ? "" : "border-t"} ${
        odd ? "bg-muted/20" : ""
      }`}
    >
      <span className="min-w-0 flex-1 truncate">
        {onOpen ? (
          <button
            type="button"
            onClick={() => onOpen(a)}
            className="truncate text-left underline-offset-2 hover:underline"
            title={a.focus_release_id != null ? "Open this album on the release to pick" : "Open this album"}
          >
            {a.title}
          </button>
        ) : (
          a.title
        )}
        {a.artist_title && <span className="text-muted-foreground"> — {a.artist_title}</span>}
        {(a.gap_ours > 0 || a.gap_mb > 0) && (
          <span className="ml-1.5 text-[11px] text-primary">
            {[a.gap_ours > 0 && `${a.gap_ours} unmatched`, a.gap_mb > 0 && `${a.gap_mb} missing`]
              .filter(Boolean)
              .join(" · ")}
          </span>
        )}
        {/* Two separate albums on one release group (his ask, 2026-10-03):
            they combine on their own once both hold a release match; until
            then the row says what the pass is waiting on. */}
        {a.same_group && (
          <span
            className="ml-1.5 text-[11px] text-primary"
            title="Both albums resolve to one MusicBrainz release group. Once each has a release matched, they combine into one album as separate releases."
          >
            same release group as{" "}
            {onOpenSibling ? (
              <button
                type="button"
                className="underline-offset-2 hover:underline"
                onClick={() => onOpenSibling(a.same_group!.album_id, a.same_group!.title)}
              >
                “{a.same_group.title}”
              </button>
            ) : (
              `“${a.same_group.title}”`
            )}
          </span>
        )}
        {/* The pass's release verdict (their bar, 2026-10-21: the list must
            say what the prints found, not only the dialog). Identical
            pressings = one click (the button beside); a short list = the
            picker leads with it; none = the group holds nothing that fits. */}
        {a.state === "album" && a.resolve_kind === "equivalent" && (
          <span className="ml-1.5 text-[11px] text-primary">
            {a.resolve_count} identical {a.resolve_count === 1 ? "release fits" : "releases fit"} — same
            tracks whichever
          </span>
        )}
        {a.state === "album" && a.resolve_kind === "narrowed" && (
          <span className="ml-1.5 text-[11px] text-primary">
            narrowed to {a.resolve_count} that {a.resolve_count === 1 ? "fits" : "fit"} your files
          </span>
        )}
        {a.state === "album" && a.resolve_kind === "none" && (
          <span className="ml-1.5 text-[11px] text-muted-foreground">
            no release of the group fits your files
          </span>
        )}
        {/* Quick mode's pick among identical releases: pinned, but said
            so — the dialog's picker swaps it. */}
        {a.state === "release" && a.resolve_kind === "assumed" && (
          <span className="ml-1.5 text-[11px] text-primary">
            assumed from {a.resolve_count} identical releases
          </span>
        )}
      </span>
      {/* Identical pressings: the one click, right here — applies the
          earliest official one the pass preselected. */}
      {onApplySuggested &&
        a.state === "album" &&
        a.resolve_kind === "equivalent" &&
        a.resolve_preselect &&
        withHint(
          <Button
            size="sm"
            variant="ghost"
            className="h-6 shrink-0 gap-1 px-2 text-xs text-primary hover:text-primary"
            disabled={off}
            title={lockTitle ?? "Apply the earliest official of the identical releases"}
            onClick={() => onApplySuggested(a)}
          >
            <CircleCheck size={12} className="-translate-y-px" />
            Apply suggested
          </Button>,
          "apply-suggested",
        )}
      {/* The button states the row's one remaining job: a group-matched
          album needs its release picked (the dialog opens straight onto the
          picker), a full match just states the fact. */}
      {withHint(
      <Button
        size="sm"
        variant="ghost"
        className={`h-6 shrink-0 gap-1 px-2 text-xs ${
          a.state === "release"
            ? "text-emerald-400 hover:text-emerald-300"
            : a.state === "album"
              ? "text-primary hover:text-primary"
              : ""
        }`}
        disabled={off}
        title={lockTitle}
        onClick={() => onMatch(a.album_id)}
      >
        {a.state === "release" ? (
          <>
            <CircleCheck size={12} className="-translate-y-px" />
            Matched
          </>
        ) : a.state === "album" ? (
          <>
            <TriangleAlert size={12} className="-translate-y-px" />
            {a.releases > 1 ? `Pick releases · ${a.resolved_releases}/${a.releases}` : "Pick release"}
          </>
        ) : (
          <>
            <Search size={12} />
            Match
          </>
        )}
      </Button>,
      "match",
      )}
      {onCombine &&
        withHint(
          <Button
            size="sm"
            variant="ghost"
            className="h-6 shrink-0 gap-1 px-2 text-xs"
            disabled={off}
            title={lockTitle}
            onClick={() => onCombine(a)}
          >
            <Combine size={12} />
            Combine
          </Button>,
          "combine",
        )}
      {onIgnore &&
        !identified &&
        withHint(
          <Button
            size="sm"
            variant="ghost"
            className="h-6 shrink-0 gap-1 px-2 text-xs"
            disabled={off}
            title={lockTitle}
            onClick={() => onIgnore(a)}
          >
            <CircleSlash size={12} />
            Ignore
          </Button>,
          "ignore",
        )}
    </div>
  );
});

/** Change kinds in the log → words. */
const KIND_WORD: Record<string, string> = {
  track_credits: "credits",
  track_titles: "track titles",
  album_artists: "album artist",
  album_type: "type",
  album_title: "title",
  artist_rename: "renamed",
  artist_persona: "persona",
  album_year: "date",
  alias_kind: "alias",
  album_partial: "partial",
  artist_merge: "artist merge",
  artist_mbid: "artist match",
  album_match: "album match",
  track_match: "track match",
  suggestion_rejected: "declined",
  mb_ignored: "ignored",
  layer_edit: "tag edit",
  album_fields: "album fields",
  artist_split: "artist split",
};
const KIND_LABELS = (kinds: string[]) =>
  kinds.map((k) => KIND_WORD[k] ?? k).join(", ");

export function MetadataCenter({
  libraryId,
  reloadKey = 0,
  onChanged,
  onDecisionsChange,
  onRunPass,
  onOpenAlbum,
  onOpenArtist,
  onOpenAlbums,
  focus,
}: MetadataCenterProps) {
  // Album/artist-row title links. undefined (not a no-op) when the host
  // can't navigate, so rows render plain text instead of dead buttons.
  // Memoized: the rows are memo components, and a fresh callback per render
  // would re-render every one of them.
  const openAlbumRow = useMemo(
    () =>
      onOpenAlbum
        ? (a: MbAlbumRow) => onOpenAlbum(a.album_id, a.title, a.focus_release_id)
        : undefined,
    [onOpenAlbum],
  );
  // The same-group chip's link: the sibling album's page, no release focus.
  const openSibling = useMemo(
    () => (onOpenAlbum ? (id: number, title: string) => onOpenAlbum(id, title, null) : undefined),
    [onOpenAlbum],
  );
  const openArtistRow = useMemo(
    () => (onOpenArtist ? (a: MbArtistRow) => onOpenArtist(a.artist_id, a.title) : undefined),
    [onOpenArtist],
  );
  // Last payload per library (see centerCache): a return visit renders it
  // in the same commit as the page and refetches silently behind it.
  const cached = centerCache.get(libraryId);
  const [review, setReview] = useState<MbReview | null>(() => cached?.review ?? null);
  const [matchState, setMatchState] = useState<MusicMatchState | null>(() => cached?.matchState ?? null);
  const runs = useLibraryRuns();
  const [fallbacks, setFallbacks] = useState<TagFallbackRow[]>(() => cached?.fallbacks ?? []);
  const [issues, setIssues] = useState<ScanIssueRow[]>(() => cached?.issues ?? []);
  const [unlinked, setUnlinked] = useState<UnlinkedCredit[]>(() => cached?.unlinked ?? []);
  const [duplicates, setDuplicates] = useState<DuplicateGroup[]>(() => cached?.duplicates ?? []);
  const [shapeHintCount, setShapeHintCount] = useState<number>(() => cached?.shapeHintCount ?? 0);
  // The pass queue, live (see usePendingWork): applied matches a matching
  // pass has yet to cash in. Cheap queries, refetched on every event that
  // changes them — the banner they drive must not wait on (or lag behind)
  // the review fetch.
  const {
    pass: pendingPass,
    buckets: passBuckets,
    failures: passFailures,
    refetch: refetchPending,
  } = usePendingWork(libraryId);
  // Decisions applying in the background (see applyQueue.ts): the cards
  // they target are hidden the moment they're queued, so the page never
  // shifts under the user later when an apply lands.
  const applyQueue = useApplyQueue();
  const queuedForLib = applyQueue.items.filter((i) => i.libraryId === libraryId);
  const settledForLib = applyQueue.settled.filter((i) => i.libraryId === libraryId);
  // Hidden = queued OR applied-but-not-yet-refreshed (the store keeps the
  // latter until this page's refresh lands — see clearSettledApplies).
  const hiddenApplies = [...queuedForLib, ...settledForLib];
  // The drain refresh is the one render that MOVES the page (sections
  // appear, rows shift) — and it used to be the same render that put every
  // button back, so a click aimed during the apply landed on whatever had
  // slid under the pointer (his misclick, 2026-10-04). `settling` holds the
  // lock (and the banner, as "Refreshing…") from the last apply through
  // the refresh, its paint, and a short grace after it.
  const [settling, setSettling] = useState(false);
  const settleToken = useRef(0);
  const queuedSuggestionIds = new Set(
    hiddenApplies.map((i) => i.target.suggestionId).filter((id): id is number => id != null),
  );
  const queuedArtistIds = new Set(
    hiddenApplies.map((i) => i.target.artistId).filter((id): id is number => id != null),
  );
  const queuedAlbumIds = new Set(
    hiddenApplies.map((i) => i.target.albumId).filter((id): id is number => id != null),
  );
  // True from the first frame: with nothing to show yet the spinner must be
  // the first thing painted, not the empty page shell for a frame (the
  // "flash" before the spinner).
  const [loading, setLoading] = useState(true);
  // Which mutation is in flight ("apply:…", "resolve:…", "undo:…") — the
  // matching button shows a spinner; everything else just disables.
  const [busyKey, setBusyKey] = useState<string | null>(null);
  // Live from the run controller (a pass started anywhere — the library
  // banner, the sidebar, here — flips it the moment it starts), with the
  // load-time snapshot as the fallback before the first event lands.
  const running = runs.isMatching(libraryId) || (matchState?.running ?? false);
  // Every decision control on the page disables on `busy`. A running pass
  // counts (user's call, 2026-09-26): the backend refuses every decision
  // meanwhile, and the pass rewrites what the cards show — decisions wait
  // for the fresh picture. Browsing (tabs, Go, the map) stays.
  const busy = busyKey !== null || running || settling;
  // Pass progress is NOT rendered here — the match modal owns it. The center
  // only keeps the completion listener (silent refresh) and the running flag
  // (button states + the rail's "open the modal" pointer).
  // Per-suggestion chosen candidate; per-album manual search state.
  const [picked, setPicked] = useState<Record<number, string>>({});
  // Per-candidate "adopt the English name" ticks, keyed `${suggestionId}|${mbid}`.
  const [useEnglish, setUseEnglish] = useState<Record<string, boolean>>({});
  // Text filter for the album list (the lists window themselves — no paging).
  const [albumFilter, setAlbumFilter] = useState("");
  // Album / artist opened in the shared match dialog.
  const [matchAlbum, setMatchAlbum] = useState<number | null>(null);
  const [matchArtist, setMatchArtist] = useState<number | null>(null);
  const [splitArtist, setSplitArtist] = useState<MbArtistRow | null>(null);
  // "Is really…" target: a credit name (and its page, if it has one), the
  // mode the dialog opens on, and — for unlinked credits — the lookalike
  // page the scanner spotted. `row` lets the split mode hand off to the
  // split editor for artist rows.
  const [identitySource, setIdentitySource] = useState<{
    name: string;
    artistId: number | null;
    mode: IdentityMode;
    suggested: { id: number; name: string } | null;
  } | null>(null);
  const openIdentity = useCallback(
    (row: MbArtistRow, mode: IdentityMode) =>
      setIdentitySource({ name: row.title, artistId: row.artist_id, mode, suggested: null }),
    [],
  );
  // The two row-button shapes, stable for the memo rows.
  const openIdentitySame = useCallback((row: MbArtistRow) => openIdentity(row, "same"), [openIdentity]);
  const openIdentityPersona = useCallback(
    (row: MbArtistRow) => openIdentity(row, "persona"),
    [openIdentity],
  );
  const [clusters, setClusters] = useState<IdentityCluster[]>(() => cached?.clusters ?? []);
  const [clusterMatch, setClusterMatch] = useState<{
    cluster: IdentityCluster;
    survivorId: number;
  } | null>(null);
  const [artistFilter, setArtistFilter] = useState("");
  // Which pane the right-hand side is showing. Starts on the map — the
  // landing effect only ever redirects AWAY from it (opt-out libraries), so
  // the initial selection never visibly jumps.
  // A back/forward return to this page starts on the pane it left from
  // (the restore is consumed — and its scroll applied — by the effect
  // below; peeking here just gets the first paint right).
  const [pane, setPane] = useState<PaneId>(() => (peekPageRestore()?.pane as PaneId) ?? "map");
  const paneRef = useRef(pane);
  paneRef.current = pane;
  // The tab strip highlights `tab` — set synchronously on click, so the
  // click registers instantly — while `pane` (what's rendered) follows in
  // a transition. Some panes are heavy (hundreds of rows, the Sources
  // matrix), and rendering them blocked the highlight for a beat. While
  // they differ, the pane area shows a spinner instead of the old page.
  const [tab, setTab] = useState<PaneId>("map");
  const [paneSwitching, startPaneSwitch] = useTransition();
  useEffect(() => {
    setTab(pane); // programmatic pane changes (landing, focus) drag the tab along
  }, [pane]);

  // MusicBrainz prefetch (the guide's two background steps): what's left to
  // fetch, and whether a job is running. Re-estimated whenever a prefetch
  // finishes or the page reloads — the caches empty as albums get resolved.
  const backgroundJobs = useBackgroundJobs();
  const prefetchJob = (kind: string) =>
    backgroundJobs.find((j) => j.kind === kind && j.library_id === libraryId) ?? null;
  const groupsJob = prefetchJob("mb-prefetch-groups");
  const releasesJob = prefetchJob("mb-prefetch-releases");
  const [prefetchEstimate, setPrefetchEstimate] = useState<{ artists: number; groups: number } | null>(
    null,
  );
  const jobsRunningKey = `${groupsJob?.id ?? ""}|${releasesJob?.id ?? ""}`;
  useEffect(() => {
    let stale = false;
    const load = () =>
      invoke<{ artists: number; groups: number }>("mb_prefetch_estimate", { libraryId })
        .then((e) => {
          if (!stale) setPrefetchEstimate(e);
        })
        .catch(() => {});
    void load();
    const un = listen<{ libraryId: string }>("mb-prefetch-done", (e) => {
      if (e.payload.libraryId === libraryId) void load();
    });
    return () => {
      stale = true;
      un.then((fn) => fn());
    };
  }, [libraryId, reloadKey, jobsRunningKey]);
  const startPrefetch = (cmd: "mb_prefetch_groups_start" | "mb_prefetch_releases_start") =>
    invoke(cmd, { libraryId }).catch((e) => toast.error(String(e)));
  /** ~1.5 requests per artist (pages), 1 per group, at MB's ~1.2s pacing. */
  const prefetchMinutes = (requests: number) => Math.max(1, Math.ceil((requests * 1.2) / 60));
  const [hideUndone, setHideUndone] = useState(false);
  const [changeLimit, setChangeLimit] = useState(25);
  // Per-library opt-out: false hides every MusicBrainz-backed pane, leaving
  // the local ones (unlinked credits, file problems, history).
  const [onlineEnabled, setOnlineEnabled] = useState(() => cached?.onlineEnabled ?? true);
  // Assumed true until the settings land: step 0 must never flash onto a
  // library that is long past it.
  const [passRan, setPassRan] = useState(() => cached?.passRan ?? true);
  const [passQueued, setPassQueued] = useState(() => cached?.passQueued ?? false);
  // The gate (App's PassGateDialog) queues and unqueues from outside this
  // page; it announces through this event so the Run buttons follow.
  useEffect(() => {
    const on = (e: Event) => {
      const d = (e as CustomEvent).detail as { libraryId?: string; queued?: boolean } | undefined;
      if (d?.libraryId === libraryId) setPassQueued(d.queued === true);
    };
    window.addEventListener("waverunner:pass-queued", on);
    return () => window.removeEventListener("waverunner:pass-queued", on);
  }, [libraryId]);
  // Per-library: MB chips/menu items OUTSIDE this center — the shared store
  // every page reads (see the switch on the map pane).
  const mbHidden = useMbHidden(libraryId);

  // AcoustID fingerprinting (the guide's row above step 0): what the
  // library still owes — tracks to fingerprint, prints to look up — and
  // the running job. Re-estimated when a run ends or the page reloads.
  const fingerprintJob = prefetchJob("acoustid-fingerprint");
  const [fingerprintEstimate, setFingerprintEstimate] = useState<{
    to_fingerprint: number;
    to_look_up: number;
  } | null>(null);
  const fingerprintJobId = fingerprintJob?.id ?? "";
  useEffect(() => {
    if (!onlineEnabled) return;
    let stale = false;
    const load = () =>
      invoke<{ to_fingerprint: number; to_look_up: number }>("acoustid_estimate", { libraryId })
        .then((e) => {
          if (!stale) setFingerprintEstimate(e);
        })
        .catch(() => {});
    void load();
    const un = listen<{ libraryId: string }>("acoustid-done", (e) => {
      if (e.payload.libraryId !== libraryId) return;
      void load();
      // The job's end consumes (or drops) the pass queued behind it.
      setPassQueued(false);
    });
    // The job starting or ending changes the queue banner's "still being
    // fingerprinted" line (music_match_state counts it only while the job
    // runs) — refetch the pending work with it.
    void refetchPending();
    return () => {
      stale = true;
      un.then((fn) => fn());
    };
  }, [libraryId, reloadKey, fingerprintJobId, onlineEnabled, refetchPending]);
  const fingerprintLeft =
    (fingerprintEstimate?.to_fingerprint ?? 0) + (fingerprintEstimate?.to_look_up ?? 0);
  /** The decode of one track overlaps the previous lookup, so a library
   *  runs at about the lookup clock: three a second, call it 0.45s each. */
  const fingerprintMinutes = Math.max(1, Math.ceil((fingerprintLeft * 0.45) / 60));
  const startFingerprinting = () =>
    invoke("acoustid_start", { libraryId }).catch((e) => toast.error(String(e)));

  // The refresh in flight, if any, and whether the backend's "enrich done"
  // event started one during the current `run` — that event fires after a
  // command's writes, so the action's own post-run refresh can join it
  // instead of loading the whole snapshot a second time.
  const refreshInFlight = useRef<Promise<void> | null>(null);
  const refreshStartedAt = useRef(0);
  const eventRefreshed = useRef(false);
  // Whether a `run` (a button's mutation) is in progress — the done-event
  // listener leaves the parent notification to the run's own tail then, so
  // one click notifies the app once, not twice.
  const runInFlight = useRef(false);
  // The silent refetch a run of in-place decisions earns once the queue
  // has been idle a few seconds (see onDrained): no lock, no spinner.
  const silentRefetch = useRef<number | null>(null);
  // Whether a review is on screen: a mid-life refresh must not flip the
  // loading flag (the page never shows the spinner once it has content, so
  // the flip is a render that changes nothing).
  const hasReview = useRef(review !== null);
  hasReview.current = review !== null;

  const refresh = useCallback(async () => {
    refreshStartedAt.current = performance.now();
    const p = refreshOnce();
    refreshInFlight.current = p;
    try {
      await p;
    } finally {
      if (refreshInFlight.current === p) refreshInFlight.current = null;
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [libraryId]);

  async function refreshOnce() {
    // When this refresh's data is "as of": an apply that settles after this
    // moment is not in it, and its card stays hidden until the next one.
    const startedAt = performance.now();
    if (!hasReview.current) setLoading(true);
    try {
      // Per-call timings to the console (their ask, 2026-10-20: the
      // refetch after a run of decisions was the wait they felt).
      const t0 = performance.now();
      const times: Record<string, number> = {};
      const timed = <T,>(name: string, p: Promise<T>): Promise<T> => {
        const s = performance.now();
        return p.then((v) => {
          times[name] = Math.round(performance.now() - s);
          return v;
        });
      };
      const [rev, ms, fb, iss, unl, ls, clus, dups, shape] = await Promise.all([
        timed("mb_get_review", invoke<MbReview>("mb_get_review", { libraryId })),
        timed("music_match_state", invoke<MusicMatchState>("music_match_state", { libraryId })),
        timed("get_music_tag_fallbacks", invoke<TagFallbackRow[]>("get_music_tag_fallbacks", { libraryId })),
        timed("get_music_scan_issues", invoke<ScanIssueRow[]>("get_music_scan_issues", { libraryId })),
        timed("get_unlinked_credits", invoke<UnlinkedCredit[]>("get_unlinked_credits", { libraryId })),
        timed("get_library_settings", invoke<Record<string, string>>("get_library_settings", { libraryId })),
        timed("mb_identity_clusters", invoke<IdentityCluster[]>("mb_identity_clusters", { libraryId })),
        timed("get_duplicate_albums", invoke<DuplicateGroup[]>("get_duplicate_albums", { libraryId })),
        // Best-effort: the shape step is a pointer, never a gate.
        timed("shape_hints", fetchShapeHints(libraryId).then((s) => s.hints.length).catch(() => 0)),
      ]);
      console.log(
        `[metadata] refresh ${Math.round(performance.now() - t0)} ms — ${Object.entries(times)
          .sort((a, b) => b[1] - a[1])
          .map(([k, v]) => `${k} ${v}`)
          .join(", ")}`,
      );
      const snapshot: CenterSnapshot = {
        review: rev,
        matchState: ms,
        fallbacks: fb,
        issues: iss,
        unlinked: unl,
        clusters: clus,
        duplicates: dups,
        onlineEnabled: ls["online_metadata"] !== "off",
        passRan: ls["mb_pass_ran"] === "1",
        passQueued: ls["mb_pass_after_fingerprints"] === "1",
        shapeHintCount: shape,
      };
      centerCache.set(libraryId, snapshot);
      setReview(rev);
      setMatchState(ms);
      setFallbacks(fb);
      setIssues(iss);
      setUnlinked(unl);
      setClusters(clus);
      setDuplicates(dups);
      setShapeHintCount(shape);
      setOnlineEnabled(snapshot.onlineEnabled);
      setPassRan(snapshot.passRan);
      setPassQueued(snapshot.passQueued);
      // The new review no longer holds what the queue applied BEFORE it
      // started — the hide on those cards can stop (same tick as the data,
      // so no flash). Anything settled since stays hidden for the refresh
      // that will actually show it gone.
      clearSettledApplies(libraryId, startedAt);
      // A refresh follows every mutation this page makes; the queues (here
      // and on the sidebar badge / library strip) refetch off this.
      notifyPendingWorkChanged();
    } catch (e) {
      toast.error(String(e));
    } finally {
      setLoading(false);
    }
  }

  useEffect(() => {
    setPicked({});
    refresh();
  }, [refresh, reloadKey]);

  // A pass runs behind this panel (started from here, or the wizard): the
  // MODAL shows its progress; this only refreshes the lists when it lands.
  useEffect(() => {
    const unDone = listen<{ libraryId: string }>("music-enrich-done", (e) => {
      if (e.payload.libraryId === libraryId) {
        // Queued applies refresh once, when the queue drains (below) — a
        // refresh per item would re-render the page as fast as it applies.
        if (applyQueueHas(libraryId)) return;
        eventRefreshed.current = true;
        refresh();
        // A pass finishing (not a click here) is the case the parent must
        // hear about from this listener; a click's run notifies at its tail.
        if (!runInFlight.current) onChanged?.();
      }
    });
    const onDrained = (e: Event) => {
      const detail = (e as CustomEvent<{ libraryId: string; refresh?: boolean }>).detail;
      if (detail?.libraryId !== libraryId) return;
      // Every landed item patched the page itself (every decision button,
      // since 2026-10-20): no refetch now, no lock. The real state — a page
      // the match folded away, credits it identified, the counts — lands
      // on ONE silent refetch once the queue has been idle three seconds,
      // so a run of clicks costs one quiet reload instead of a locked one
      // per click (their ask).
      if (detail.refresh === false) {
        if (silentRefetch.current != null) window.clearTimeout(silentRefetch.current);
        silentRefetch.current = window.setTimeout(() => {
          silentRefetch.current = null;
          if (!applyQueueHas(libraryId)) void refresh();
        }, 3000);
        return;
      }
      // Locked through the refresh, the paint of its result, and ~200ms
      // more (400 until 2026-10-20 — read as too long): enough for a click
      // already in motion to land on a disabled control and for the eye
      // to catch the new layout. A second drain inside the window restarts
      // it (the token).
      const token = ++settleToken.current;
      setSettling(true);
      void refresh().finally(() => {
        requestAnimationFrame(() =>
          requestAnimationFrame(() => {
            window.setTimeout(() => {
              if (settleToken.current === token) setSettling(false);
            }, 200);
          }),
        );
      });
      onChanged?.();
    };
    window.addEventListener("waverunner:apply-queue-drained", onDrained);
    return () => {
      unDone.then((fn) => fn());
      window.removeEventListener("waverunner:apply-queue-drained", onDrained);
      if (silentRefetch.current != null) window.clearTimeout(silentRefetch.current);
    };
  }, [libraryId, refresh, onChanged]);

  const run = async (key: string, fn: () => Promise<void>) => {
    // Backstop for anything not visibly locked: the backend would refuse
    // the write anyway, this says why without a round trip.
    if (runs.isMatching(libraryId)) {
      toast.error(MATCH_LOCK_TITLE);
      return;
    }
    setBusyKey(key);
    eventRefreshed.current = false;
    runInFlight.current = true;
    let finishedAt = 0;
    try {
      await fn();
    } catch (e) {
      toast.error(String(e));
    } finally {
      finishedAt = performance.now();
      // Refresh even on failure — some errors dismiss the item they were
      // about (e.g. a stale merge suggestion), and the list must show that.
      // When the command's done event already started one, wait for that
      // instead of loading the snapshot twice back to back — UNLESS that
      // refresh began before the command finished: a command that fires
      // its event mid-way (an unmatch undoing a dozen rows, then clearing
      // ids after) would leave the page on mid-command state, and the row
      // it just freed never came back until F5. Then refresh once more.
      const joined = eventRefreshed.current ? refreshInFlight.current : null;
      if (joined) {
        const startedEarly = refreshStartedAt.current < finishedAt;
        await joined;
        if (startedEarly) await refresh();
      } else {
        await refresh();
      }
      setBusyKey(null);
      runInFlight.current = false;
      onChanged?.();
    }
  };

  // Album-card Apply: queued, not run — the click returns at once and the
  // card leaves; the queue applies it in the background (see applyQueue.ts).
  const queueAlbumMatch = (s: MbSuggestion, groupId: string) => {
    const albumId = s.payload.album_id;
    if (albumId == null) return;
    if (runs.isMatching(libraryId)) {
      toast.error(MATCH_LOCK_TITLE);
      return;
    }
    const g = (s.payload.groups ?? []).find((x) => x.group_id === groupId);
    const year = g?.first_release_date?.slice(0, 4);
    enqueueApply({
      libraryId,
      label: `Match \u{201c}${s.payload.album_title ?? ""}\u{201d} \u{2192} ${g?.title ?? "release group"}${
        year ? ` (${year})` : ""
      }`,
      target: { suggestionId: s.id, albumId },
      run: () =>
        invoke("mb_apply_entity_match", {
          kind: "album",
          entityId: albumId,
          mbid: groupId,
          mbidKind: "release-group",
        }),
      // In place: the card goes, the album reads group-matched. Credits
      // the match identified land on the silent refetch that follows.
      refresh: false,
      onApplied: () =>
        patchReview((r) => ({
          ...r,
          suggestions: r.suggestions.filter((x) => x.id !== s.id),
          albums: r.albums.map((a) => (a.album_id === albumId ? { ...a, state: "album" as const } : a)),
        })),
    });
  };
  // "Apply suggested" on an unmatched-release row: the pass found several
  // identical pressings and preselected the earliest official one — this
  // applies it to the focus release, queued and in place like every other
  // decision. The row reads matched (or one version closer to it).
  const applySuggestedRelease = (a: MbAlbumRow) => {
    if (runs.isMatching(libraryId)) {
      toast.error(MATCH_LOCK_TITLE);
      return;
    }
    const releaseId = a.resolve_preselect;
    if (!releaseId) return;
    enqueueApply({
      libraryId,
      label: `Match \u{201c}${a.title}\u{201d} \u{2192} suggested release`,
      target: { albumId: a.album_id },
      run: () =>
        invoke("mb_apply_entity_match", {
          kind: "album",
          entityId: a.album_id,
          mbid: releaseId,
          mbidKind: "release",
          releaseDbId: a.focus_release_id,
        }),
      refresh: false,
      onApplied: () =>
        patchReview((r) => ({
          ...r,
          albums: r.albums.map((x) => {
            if (x.album_id !== a.album_id) return x;
            const resolved = x.resolved_releases + 1;
            return {
              ...x,
              resolved_releases: resolved,
              state: resolved >= x.releases ? ("release" as const) : x.state,
              resolve_kind: null,
              resolve_count: 0,
              resolve_preselect: null,
            };
          }),
        })),
    });
  };
  // Dismiss (and the merge suggestions' accept): queued and in place —
  // the card goes on the click, the row never refetches or locks.
  const resolve = (suggestionId: number, accept: boolean) => {
    if (runs.isMatching(libraryId)) {
      toast.error(MATCH_LOCK_TITLE);
      return;
    }
    const s = review?.suggestions.find((x) => x.id === suggestionId);
    const subject =
      s?.payload.artist_name ?? s?.payload.album_title ?? s?.payload.keep_title ?? "suggestion";
    enqueueApply({
      libraryId,
      label: `${accept ? "Accept" : "Dismiss"} \u{201c}${subject}\u{201d}`,
      target: { suggestionId },
      run: () => invoke("mb_resolve_suggestion", { libraryId, suggestionId, accept }),
      refresh: false,
      onApplied: () =>
        patchReview((r) => ({ ...r, suggestions: r.suggestions.filter((x) => x.id !== suggestionId) })),
    });
  };
  // No success toast (their call, 2026-10-20): the card leaving says it.
  // Queued and in place: the card is inert while queued (its members are
  // the target), then it goes and the absorbed pages leave the artist
  // list; the survivor's new counts land on the silent refetch.
  const mergeCluster = (c: IdentityCluster, survivorId: number) => {
    if (runs.isMatching(libraryId)) {
      toast.error(MATCH_LOCK_TITLE);
      return;
    }
    const merged = c.members
      .filter((m) => m.artist_id != null && m.artist_id !== survivorId)
      .map((m) => m.artist_id as number);
    const survivorName = c.members.find((m) => m.artist_id === survivorId)?.name ?? "";
    enqueueApply({
      libraryId,
      label: `Merge ${c.members.length} spellings into \u{201c}${survivorName}\u{201d}`,
      target: { artistId: survivorId },
      run: () =>
        invoke("mb_resolve_cluster", {
          libraryId,
          survivorId,
          mergeArtistIds: merged,
          mergeNames: c.members.filter((m) => m.artist_id == null).map((m) => m.name),
        }),
      refresh: false,
      onApplied: () => {
        patchClusters((cs) => cs.filter((x) => x.key !== c.key));
        patchReview((r) => ({ ...r, artists: r.artists.filter((a) => !merged.includes(a.artist_id)) }));
      },
    });
  };
  // "Merge & split": the split editor opens FIRST on the survivor; nothing
  // happens until the members are confirmed, and cancel does nothing at
  // all (user's call). On confirm the merge runs, then the split applies
  // — the merge turns the other spellings into aliases, and a split rule
  // is keyed by every name the artist answers to, so the one split
  // catches "Drake & Lil Wayne" AND "Drake, Lil Wayne".
  const [mergeSplit, setMergeSplit] = useState<{ cluster: IdentityCluster; survivorId: number } | null>(
    null,
  );
  const mergeAndSplitCluster = (c: IdentityCluster, survivorId: number) =>
    setMergeSplit({ cluster: c, survivorId });
  const runClusterMerge = async (c: IdentityCluster, survivorId: number) => {
    const others = c.members.filter((m) => m.artist_id !== survivorId);
    if (others.length === 0) return;
    await invoke("mb_resolve_cluster", {
      libraryId,
      survivorId,
      mergeArtistIds: others.filter((m) => m.artist_id != null).map((m) => m.artist_id as number),
      mergeNames: others.filter((m) => m.artist_id == null).map((m) => m.name),
    });
  };
  // Card-level dismissal: a standing ejection for every non-primary spelling
  // dissolves the cluster and stops the merge ever being re-suggested (each
  // one is a rejected suggestion row — undoable from History like before).
  // Queued and in place like the merge; no toast (a dismissal — the card
  // leaving says it). A spelling that gets its own page shows up on the
  // silent refetch.
  const dismissCluster = (c: IdentityCluster) => {
    if (runs.isMatching(libraryId)) {
      toast.error(MATCH_LOCK_TITLE);
      return;
    }
    const page = c.members.find((m) => m.artist_id != null)?.artist_id;
    enqueueApply({
      libraryId,
      label: `Keep \u{201c}${c.members[0]?.name ?? ""}\u{201d} and ${c.members.length - 1} more apart`,
      target: page != null ? { artistId: page } : {},
      run: async () => {
        for (const m of c.members.slice(1)) {
          await invoke("mb_keep_separate", { libraryId, name: m.name });
        }
      },
      refresh: false,
      onApplied: () => patchClusters((cs) => cs.filter((x) => x.key !== c.key)),
    });
  };
  const undo = (batchId: number) =>
    run(`undo:${batchId}`, () => invoke("mb_undo_batch", { libraryId, batchId }));
  const recheck = (albumId: number) =>
    run(`recheck:${albumId}`, async () => {
      const g = await invoke<{ ours: number; mb: number }>("mb_recheck_album", { albumId });
      const parts = [
        g.ours > 0 && `${g.ours} of your tracks unmatched`,
        g.mb > 0 && `${g.mb} on the release missing here`,
      ].filter(Boolean);
      toast.success(parts.length === 0 ? "Track lists line up now." : `Still ${parts.join(" · ")}.`);
    });
  const dismissGaps = (albumId: number) =>
    run(`gaps:${albumId}`, () => invoke("mb_dismiss_gaps", { albumId }));
  // The person is the witness: pair this one track with MB's at its slot
  // even though the automatic check couldn't. Title, credits, history row.
  const acceptTrack = (g: MbGapAlbum, r: MbGapRow) =>
    run(`accept:${g.album_id}:${r.folder_path}:${r.disc}:${r.position}`, async () => {
      await invoke("mb_accept_track", {
        albumId: g.album_id,
        folderPath: r.folder_path,
        disc: r.disc,
        position: r.position,
      });
      toast.success(`Took MusicBrainz's track — “${r.counterpart ?? ""}”.`);
    });
  // A row Accept can act on: ours, paired with an MB slot, and not flagged
  // as probably a different song (both witnesses off).
  const acceptable = (r: MbGapRow) =>
    r.side === "ours" && r.counterpart != null && !(r.title_off && r.length_off);
  // Accept all: every acceptable row on the card in one backend call (one
  // release fetch, one history batch). Rows can span releases of a combined
  // album, so group by folder.
  const acceptAll = (g: MbGapAlbum) =>
    run(`accept-all:${g.album_id}`, async () => {
      const byFolder = new Map<string, [number, number][]>();
      for (const r of g.rows) {
        if (!acceptable(r)) continue;
        const list = byFolder.get(r.folder_path) ?? [];
        list.push([r.disc, r.position]);
        byFolder.set(r.folder_path, list);
      }
      let n = 0;
      for (const [folderPath, slots] of byFolder) {
        await invoke("mb_accept_tracks", { albumId: g.album_id, folderPath, slots });
        n += slots.length;
      }
      toast.success(`Took MusicBrainz's titles for ${n} track${n === 1 ? "" : "s"}.`);
    });
  const markPartial = (albumId: number) =>
    // No toast (user's call, 2026-10-19): the card leaving the list is the
    // confirmation.
    run(`partial:${albumId}`, () => invoke("mb_set_partial", { entityId: albumId, partial: true }));
  // Instant both ways (his call, 2026-09-25: no confirm — undo lives in
  // History and un-ignore on the map). Reached through a ref from the memo
  // rows' stable handlers, so they always run the current closure.
  const setIgnored = (entityId: number, ignored: boolean) =>
    run(`ignore:${entityId}`, () => invoke("mb_set_ignored", { entityId, ignored }));
  const setIgnoredRef = useRef(setIgnored);
  setIgnoredRef.current = setIgnored;
  // Combine from an album row: pick the partner album, then the shared
  // configure dialog (keeper, mode) — same flow the grid's multi-select uses.
  const [combinePartnerFor, setCombinePartnerFor] = useState<MbAlbumRow | null>(null);
  const [partnerFilter, setPartnerFilter] = useState("");
  const [combineSelect, setCombineSelect] = useState<AlbumSelection | null>(null);
  // The configure dialog stays MOUNTED while closed (modal rule): an empty
  // selection keeps it shut and lets the shell fade its last content on
  // exit instead of an empty frame.
  const emptyCombineSelection = useMemo<AlbumSelection>(
    () => ({ libraryId, picked: [], keeperId: null, mode: "merge", busy: false, configuring: false }),
    [libraryId],
  );
  // Row buttons QUEUE (user's call, 2026-09-26): the row leaves at the
  // click and the write lands in the background, like the cards' applies.
  // A pass running on the library holds them (the backend refuses); read
  // through a ref so the handlers stay stable for the memo rows.
  const lockedRef = useRef(false);
  lockedRef.current = runs.isMatching(libraryId);
  // In-place patch of the loaded review (and its cache): what every
  // decision button does instead of a refetch + settle lock (their ask,
  // 2026-10-20 — the wait after each click was the refetch). The real
  // state lands later through the silent refetch the drain schedules.
  const patchReview = useCallback(
    (fn: (r: MbReview) => MbReview) => {
      setReview((r) => (r ? fn(r) : r));
      const snap = centerCache.get(libraryId);
      if (snap?.review) centerCache.set(libraryId, { ...snap, review: fn(snap.review) });
      refreshChanges();
    },
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [libraryId],
  );
  // Same for the identity clusters.
  const patchClusters = useCallback(
    (fn: (cs: IdentityCluster[]) => IdentityCluster[]) => {
      setClusters((cs) => fn(cs));
      const snap = centerCache.get(libraryId);
      if (snap) centerCache.set(libraryId, { ...snap, clusters: fn(snap.clusters) });
    },
    [libraryId],
  );
  // The yes/no on a dead-end artist row (their ask, 2026-10-25). Accept =
  // the ordinary artist match to the credited id (same command the Match
  // dialog uses: a page already holding that id absorbs this one; else this
  // page takes the id and MusicBrainz's name, the tag spelling living on as
  // an alias). In place: the row reads matched at once; the canonical name
  // lands on the silent refetch.
  const acceptCredit = useCallback(
    (row: MbArtistRow) => {
      const hint = row.credit_hint;
      if (!hint) return;
      if (lockedRef.current) {
        toast.error(MATCH_LOCK_TITLE);
        return;
      }
      enqueueApply({
        libraryId,
        label: `Match \u{201c}${row.title}\u{201d} \u{2192} ${hint.name}`,
        target: { artistId: row.artist_id },
        run: () =>
          invoke("mb_apply_entity_match", { kind: "artist", entityId: row.artist_id, mbid: hint.mbid }),
        refresh: false,
        onApplied: () => {
          const mark = (r: MbReview): MbReview => ({
            ...r,
            artists: r.artists.map((a) =>
              a.artist_id === row.artist_id ? { ...a, state: "matched" as const, credit_hint: null } : a,
            ),
          });
          setReview((r) => (r ? mark(r) : r));
          const snap = centerCache.get(libraryId);
          if (snap?.review) centerCache.set(libraryId, { ...snap, review: mark(snap.review) });
        },
      });
    },
    [libraryId],
  );
  // "Not the same": the question goes, the ordinary actions come back.
  const dismissCredit = useCallback(
    (row: MbArtistRow) => {
      if (lockedRef.current) {
        toast.error(MATCH_LOCK_TITLE);
        return;
      }
      enqueueApply({
        libraryId,
        label: `\u{201c}${row.title}\u{201d} is not ${row.credit_hint?.name ?? "that artist"}`,
        target: { artistId: row.artist_id },
        run: () => invoke("mb_dismiss_credit_identity", { entityId: row.artist_id }),
        refresh: false,
        onApplied: () => {
          const mark = (r: MbReview): MbReview => ({
            ...r,
            artists: r.artists.map((a) => (a.artist_id === row.artist_id ? { ...a, credit_hint: null } : a)),
          });
          setReview((r) => (r ? mark(r) : r));
          const snap = centerCache.get(libraryId);
          if (snap?.review) centerCache.set(libraryId, { ...snap, review: mark(snap.review) });
        },
      });
    },
    [libraryId],
  );
  const ignoreArtist = useCallback(
    (row: MbArtistRow) => {
      if (lockedRef.current) {
        toast.error(MATCH_LOCK_TITLE);
        return;
      }
      // In place (their ask, 2026-10-20): the row is hidden while queued,
      // then its flag flips in the loaded review (and its cache) — no
      // refetch, no settle lock for one grey chip and a count.
      enqueueApply({
        libraryId,
        label: `Ignore \u{201c}${row.title}\u{201d}`,
        target: { artistId: row.artist_id },
        run: () => invoke("mb_set_ignored", { entityId: row.artist_id, ignored: true }),
        refresh: false,
        onApplied: () => {
          const mark = (r: MbReview): MbReview => ({
            ...r,
            artists: r.artists.map((a) => (a.artist_id === row.artist_id ? { ...a, ignored: true } : a)),
          });
          setReview((r) => (r ? mark(r) : r));
          const snap = centerCache.get(libraryId);
          if (snap?.review) centerCache.set(libraryId, { ...snap, review: mark(snap.review) });
          refreshChanges();
        },
      });
    },
    [libraryId],
  );
  const ignoreAlbum = useCallback(
    (row: MbAlbumRow) => {
      if (lockedRef.current) {
        toast.error(MATCH_LOCK_TITLE);
        return;
      }
      enqueueApply({
        libraryId,
        label: `Ignore \u{201c}${row.title}\u{201d}`,
        target: { albumId: row.album_id },
        run: () => invoke("mb_set_ignored", { entityId: row.album_id, ignored: true }),
        refresh: false,
        onApplied: () => {
          const mark = (r: MbReview): MbReview => ({
            ...r,
            albums: r.albums.map((a) => (a.album_id === row.album_id ? { ...a, ignored: true } : a)),
          });
          setReview((r) => (r ? mark(r) : r));
          const snap = centerCache.get(libraryId);
          if (snap?.review) centerCache.set(libraryId, { ...snap, review: mark(snap.review) });
          refreshChanges();
        },
      });
    },
    [libraryId],
  );
  // History rides the review payload, so an in-place apply (Ignore) that
  // skips the refetch pulls just the change list — its row still shows up
  // (2026-10-20: it didn't). Stable: reads only the library id.
  const refreshChanges = useCallback(() => {
    void invoke<MbChange[]>("mb_recent_changes", { libraryId })
      .then((changes) => {
        setReview((r) => (r ? { ...r, changes } : r));
        const snap = centerCache.get(libraryId);
        if (snap?.review) centerCache.set(libraryId, { ...snap, review: { ...snap.review, changes } });
      })
      .catch(() => {});
  }, [libraryId]);
  // Dialog hand-off to the same queue: the artist row leaves when the
  // dialog's pick lands, not when the write does.
  const queueForArtist =
    (artistId: number | null) => (job: { label: string; run: () => Promise<void> }) =>
      enqueueApply({
        libraryId,
        label: job.label,
        target: artistId != null ? { artistId } : {},
        run: job.run,
      });
  const startCombine = useCallback((row: MbAlbumRow) => {
    setPartnerFilter("");
    setCombinePartnerFor(row);
  }, []);

  // The pass runs under App's run controller (a banner over the library),
  // not in this rail — the window event asks it to start.
  // The pass, started: the host's runner when given, else the window event
  // the host listens for. `force` skips the pass gate (the queued line's
  // own Run now — the person already answered it).
  const startPass = (force = false) => {
    if (onRunPass) {
      onRunPass();
      return;
    }
    window.dispatchEvent(
      new CustomEvent("waverunner:open-match", { detail: { libraryId, force } }),
    );
  };
  // Every Run button lands here. The pass gate (owed fingerprints ask
  // first — see PassGateDialog) sits in App's open-match handler, so every
  // start from every page meets it.
  const rerunMatching = async () => startPass();
  // Queue (or unqueue) the pass behind the fingerprint job: a library
  // setting the backend consumes when the job ends.
  const queuePass = (queued: boolean) =>
    invoke("acoustid_queue_pass", { libraryId, queued })
      .then(() => setPassQueued(queued))
      .catch((e) => toast.error(String(e)));
  // A pass queued behind the fingerprint job: the Run buttons give way to
  // this until the job ends and the backend starts the pass. Queued with
  // no job running (the app restarted mid-job) is said as such, with Run
  // now beside Unqueue. A render function: it reads state declared below.
  const renderPassQueued = () => (
    <div className="flex shrink-0 items-center gap-3">
      <span className="text-[11px] text-muted-foreground">
        {fingerprintJob ? "starts when fingerprinting finishes" : "queued, but fingerprinting isn't running"}
      </span>
      {!fingerprintJob && (
        <Button
          size="sm"
          variant="outline"
          className="shrink-0 gap-1.5"
          disabled={busy || running}
          onClick={() => {
            void queuePass(false);
            startPass(true);
          }}
        >
          <RefreshCw size={13} />
          Run now
        </Button>
      )}
      <Button size="sm" variant="outline" className="shrink-0" onClick={() => void queuePass(false)}>
        Unqueue
      </Button>
    </div>
  );

  const albums = review?.albums ?? NO_ALBUMS;
  // Ignored entities have left the counting: the tallies (and the unmatched
  // work lists) only see what still wants matching. The map is where gray
  // lives and gets un-ignored.
  const counts = STATE_ORDER.reduce(
    (acc, st) => ({ ...acc, [st]: albums.filter((a) => a.state === st && !a.ignored).length }),
    {} as Record<MbAlbumState, number>,
  );
  const albumMatches = (a: MbAlbumRow) =>
    albumFilter.trim() === "" ||
    `${a.title} ${a.artist_title ?? ""}`.toLowerCase().includes(albumFilter.trim().toLowerCase());
  const albumsUnmatched = albums.filter(
    (a) =>
      (a.state === "notfound" || a.state === "unchecked") &&
      !a.ignored &&
      !queuedAlbumIds.has(a.album_id) &&
      albumMatches(a),
  );
  const albumsIdentified = albums.filter(
    (a) => (a.state === "release" || a.state === "album") && albumMatches(a),
  );
  // The identified list, split by how far the identification goes: a group
  // match names the album but not the pressing, so its track list can't be
  // checked yet — gold, one release-pick away from green.
  const albumsReleaseUnknown = albumsIdentified.filter((a) => a.state === "album");
  const albumsFullyIdentified = albumsIdentified.filter((a) => a.state === "release");
  const visibleChanges = (review?.changes ?? []).filter((c) => !hideUndone || !c.undone);
  const artists = review?.artists ?? NO_ARTISTS;
  const artistMatches = (a: MbArtistRow) =>
    artistFilter.trim() === "" || a.title.toLowerCase().includes(artistFilter.trim().toLowerCase());
  const artistsUnmatched = artists.filter(
    (a) =>
      a.state !== "matched" && !a.ignored && artistMatches(a) && !queuedArtistIds.has(a.artist_id),
  );
  // The guide's stage-1/stage-3 boundary, made visible in the page structure:
  // owners unlock albums, features get unlocked BY albums. Split on the same
  // predicate the guide counts with, so its "N left" agrees with the header
  // its Go button lands on.
  const artistsUnmatchedOwners = artistsUnmatched.filter((a) => a.album_count > 0);
  // Every unmatched owner is a main artist, one-album owners included (the
  // "better matched through their album" section that split them off was
  // retired 2026-09-27 — user's call; the joint-name row hint that outlived
  // it went 2026-10-04).
  const artistsUnmatchedFeatures = artistsUnmatched.filter((a) => a.album_count === 0);
  const artistsIdentified = artists.filter((a) => a.state === "matched" && artistMatches(a));
  const artistsMatched = artists.filter((a) => a.state === "matched").length;

  // Minus whatever a queued apply already answered — those cards are gone
  // from the moment of the click, not from when the apply lands.
  const albumSuggestions =
    review?.suggestions.filter((s) => s.kind === "album_match" && !queuedSuggestionIds.has(s.id)) ??
    [];
  const artistSuggestions =
    review?.suggestions.filter(
      (s) => s.kind === "artist_match" && !queuedSuggestionIds.has(s.id),
    ) ?? [];

  // Identity clusters split along the same owner/feature boundary as the
  // artist lists: a cluster with any member owning albums is an owner
  // question (red, up top — resolving it unlocks a discography); one whose
  // members only appear as track credits is a feature question (gold,
  // below the owners — usually settled once albums are matched).
  const clusterOwners = clusters.filter((c) => c.members.some((m) => m.albums > 0));
  const clusterFeatures = clusters.filter((c) => !c.members.some((m) => m.albums > 0));

  // No gate: decisions lead the nav and their count nags, but every pane
  // stays open — the user decided required-answering wasn't worth the wall.
  // Pairwise merge suggestions became identity clusters (live-computed, one
  // card per suspected identity) — each cluster counts as one decision.
  const decisionsPending =
    albumSuggestions.length + clusters.length + artistSuggestions.length;
  useEffect(() => {
    // Only report once real data is in, not the initial empty state.
    if (review) onDecisionsChange?.(decisionsPending);
  }, [review, decisionsPending, onDecisionsChange]);
  // The pane exists only while there's something to decide — resolving the
  // last item lands you on Artists rather than an empty page whose nav entry
  // just vanished.
  // Bounce for the appear-only-when-nonempty panes: clearing the last item
  // must not strand the user on a pane whose nav entry vanished.
  useEffect(() => {
    if (!review) return;
    if (
      (pane === "credits" && unlinked.length === 0) ||
      (pane === "gaps" && review.gaps.length === 0)
    )
      setPane(onlineEnabled ? "map" : "files");
  }, [pane, review, unlinked, onlineEnabled]);
  // Opted out: every MusicBrainz-backed pane is hidden — a stale selection
  // (or a just-flipped setting) redirects to the local ground.
  useEffect(() => {
    if (!review || onlineEnabled) return;
    if (
      pane === "artists" ||
      pane === "albums" ||
      pane === "gaps" ||
      pane === "map"
    )
      setPane("files");
  }, [review, onlineEnabled, pane]);
  // Each OPEN lands on the Library map — the guided process is the home, and
  // Suggestions is one of the stops it routes to, not the front door. Once
  // per open — after that the user's pane choice stands.
  const landedRef = useRef(false);
  useEffect(() => {
    landedRef.current = false;
  }, [reloadKey, libraryId]);
  useEffect(() => {
    if (!review || landedRef.current) return;
    landedRef.current = true;
    // The map is home — the whole-library picture and the guided path —
    // unless the opener pointed at one card (an album's mismatch count).
    setPane(focus?.pane ?? (!onlineEnabled ? "files" : "map"));
  }, [review, onlineEnabled, focus?.pane]);
  // History-true return: App parks the tab + scroll this page was left on
  // (collected at the history push, see pageState.ts); a mount — or the
  // page switching library in place — for that snapshot lands there
  // instead of on the map. Declared AFTER the landing effect so it runs
  // after it in the same flush and its pane wins. The scroll is re-applied
  // over a few frames: the windowed lists reserve their height from
  // estimates and settle as rows measure, nudging the offset.
  // The applied restore is kept per (library, reload) so a re-run of the
  // mount effects — StrictMode's dev double-mount — re-applies it: the
  // reset effect above clears landedRef on every run, and the landing
  // effect would otherwise win the second time and put the map back.
  const appliedRestoreRef = useRef<{ key: string; state: MetadataPageState } | null>(null);
  useEffect(() => {
    const key = `${libraryId}|${reloadKey}`;
    const taken = takePageRestore();
    const restore =
      taken ?? (appliedRestoreRef.current?.key === key ? appliedRestoreRef.current.state : null);
    if (!restore) return;
    appliedRestoreRef.current = { key, state: restore };
    landedRef.current = true;
    setPane(restore.pane as PaneId);
    let frames = 0;
    let id = 0;
    const settle = () => {
      const el = flipContainerRef.current;
      if (el && Math.abs(el.scrollTop - restore.scrollTop) > 1) el.scrollTop = restore.scrollTop;
      if (++frames < 15) id = requestAnimationFrame(settle);
    };
    id = requestAnimationFrame(settle);
    return () => cancelAnimationFrame(id);
  }, [reloadKey, libraryId]);
  // While mounted, history pushes can ask what to remember about this page.
  useEffect(() => {
    setPageStateCollector(() => ({
      pane: paneRef.current,
      scrollTop: flipContainerRef.current?.scrollTop ?? 0,
    }));
    return () => setPageStateCollector(null);
  }, []);
  // A focus handed in while already open (or on first land) re-lands and
  // scrolls its card into view once the pane has rendered. Consumed ONCE
  // per nonce: the host keeps the last focus in its state, so keying this
  // on `review` alone re-landed on the gaps pane after every refresh — and
  // with no gaps left, the bounce above sent that on to the map, kicking
  // the user off whatever pane they were working in on every click.
  const focusConsumedRef = useRef<number | null>(null);
  useEffect(() => {
    if (!focus || !review || focusConsumedRef.current === focus.nonce) return;
    focusConsumedRef.current = focus.nonce;
    setPane(focus.pane);
    const id = requestAnimationFrame(() => {
      document
        .querySelector(`[data-gap-album="${focus.albumId}"]`)
        ?.scrollIntoView({ block: "center" });
    });
    return () => cancelAnimationFrame(id);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [focus?.nonce, review]);

  // (`running` is declared with `busy`, above.)
  // What the next pass will do, for the banner: never-searched albums and
  // id-less artists (each one line), plus every queued row. From the shared
  // pending-work hook, so this number is the sidebar badge's and the
  // library strip's — one count, one meaning.
  const uncheckedAlbums = passBuckets.uncheckedAlbums;
  const uncheckedArtists = passBuckets.uncheckedArtists;
  // Fingerprints: albums the pass re-examines because their prints have
  // answered (a bucket). Albums the running job hasn't reached are said
  // from the job itself (fingerprintJob), not a count — the count lagged.
  const fingerprintAlbums = passBuckets.fingerprintAlbums;
  const passWorkCount = passItemCount(pendingPass, passBuckets);
  // The old post-scan question's formula, plus ~3 requests per queued row,
  // ~1.5 per failed request retried, and ~1 per fingerprint re-check.
  const passEstimateMinutes = Math.max(
    1,
    Math.round(
      (uncheckedAlbums * 3 +
        uncheckedArtists * 1.5 +
        pendingPass.length * 3 +
        passFailures.length * 1.5 +
        fingerprintAlbums) /
        60,
    ),
  );

  // The matching-guide stages, derived from data every render — never stored.
  // 1: artists who own albums here (each Yes arid-unlocks their discography
  // on the next pass), 2: the albums themselves (matched albums prove their
  // credited artists), 3: feature-only leftovers. Rescans and passes advance
  // the stages on their own; the guide is a lens, not a gate.
  // Stage 1 counts every unmatched owner, one-album owners included.
  const guideOwnerLeft = artists.filter(
    (a) => a.state !== "matched" && !a.ignored && a.album_count > 0,
  ).length;
  const guideAlbumsLeft = albums.filter(
    (a) => a.state !== "release" && a.state !== "album" && !a.ignored,
  ).length;
  // Stage 3: albums matched to a group whose release(s) still need picking
  // (state "album" = group known, release not) — the exact-pressing pick
  // that brings the track list and credits.
  const guideReleasesLeft = albums.filter((a) => a.state === "album" && !a.ignored).length;
  const guideFeatureLeft = artistSuggestions.filter((s) => {
    const row = artists.find((a) => a.artist_id === s.payload.artist_id);
    return !row ? true : !row.ignored && row.album_count === 0;
  }).length;
  const guideStage =
    guideOwnerLeft > 0
      ? 1
      : guideAlbumsLeft > 0
        ? 2
        : guideReleasesLeft > 0
          ? 3
          : guideFeatureLeft > 0
            ? 4
            : 0;
  // Step 0 — run the first matching pass — from the library's creation
  // until a pass completes (library_setting mb_pass_ran). It outranks the
  // stages: the pass does the bulk of them for free, so the map leads with
  // it and highlights nothing else meanwhile.
  const guideStep0 = onlineEnabled && !passRan && (passWorkCount > 0 || running);
  const guideCurrent = guideStep0 ? 0 : guideStage;

  // Suggestions ordered by the map's doctrine: owner-artist questions are
  // stage-1 work (each answer arid-unlocks a discography), feature-artist
  // questions are stage-3 residue that album matches usually answer for free.
  const suggestionIsOwner = (s: MbSuggestion) => {
    const row = artists.find((a) => a.artist_id === s.payload.artist_id);
    return !!row && row.album_count > 0;
  };
  // Stage 1's "with suggestions": every owner's card is stage-1 work.
  const artistSuggestionsOwners = artistSuggestions.filter(suggestionIsOwner);
  const artistSuggestionsFeatures = artistSuggestions.filter((s) => !suggestionIsOwner(s));
  // Suggestion per artist row, for embedding the question in the row itself.
  const suggestionByArtist = new Map<number | undefined, MbSuggestion>(
    artistSuggestions.map((s) => [s.payload.artist_id, s]),
  );
  // Rows with a ready answer float to the top of their list — they're the
  // cheapest clicks in the stage.
  const readyFirst = (a: MbArtistRow, b: MbArtistRow) =>
    Number(suggestionByArtist.has(b.artist_id)) - Number(suggestionByArtist.has(a.artist_id));
  // The album side of the same shape (their call, 2026-10-20: the album
  // cards used to sit in an "Uncertain matches" pile above the list, with
  // the album listed again below).
  const suggestionByAlbum = new Map<number | undefined, MbSuggestion>(
    albumSuggestions.map((s) => [s.payload.album_id, s]),
  );
  const albumReadyFirst = (a: MbAlbumRow, b: MbAlbumRow) =>
    Number(suggestionByAlbum.has(b.album_id)) - Number(suggestionByAlbum.has(a.album_id));

  // The "Which album is this?" suggestion, rendered INSIDE the album's own
  // row in the unmatched list — same as the artist rows: the question lives
  // on the album it's about.
  const renderAlbumSuggestionBody = (s: MbSuggestion) => (
    <div className="px-3 pb-2.5">
      {/* More than one album on MusicBrainz answers to this name, which is
          exactly when a machine should not choose. */}
      <p className="text-xs text-muted-foreground">
        <span className="mr-1.5 text-[11px] font-semibold uppercase tracking-wide text-primary">
          Suggestion:
        </span>
        {/* A card the fingerprints built: the search found nothing (or
            nothing it could settle), and the prints point here — titles
            that aren't this album's, so the pass offered instead of
            applying. */}
        {s.payload.by_fingerprints
          ? `the fingerprints point at ${(s.payload.groups ?? []).length === 1 ? "this album" : "these albums"} on MusicBrainz — ${(s.payload.groups ?? []).length === 1 ? "its title isn't" : "their titles aren't"} this one's`
          : `${(s.payload.groups ?? []).length} albums share this name on MusicBrainz`}
      </p>
      {/* The library side of the question. A fused album (two bodies of work
          sharing one tag pair) shows a track count matching NEITHER candidate
          and several versions — the tell that no single answer is right. */}
      {s.payload.library_tracks != null && (
        <p className="text-xs text-muted-foreground">
          Your album:{" "}
          <span className="text-foreground/80">
            {/* Per-version counts when there are versions: "7 + 18 tracks"
                pairs by eye with an EP and an album in the list below. */}
            {(s.payload.library_versions ?? 1) > 1 && s.payload.library_version_tracks?.length
              ? `${s.payload.library_version_tracks.join(" + ")} tracks across ${s.payload.library_versions} versions`
              : `${s.payload.library_tracks} tracks${
                  (s.payload.library_versions ?? 1) > 1
                    ? ` across ${s.payload.library_versions} versions`
                    : ""
                }`}
          </span>
        </p>
      )}
      {/* The fingerprints' side (read-time, from mb_get_review): what they
          settled, what they couldn't, and what's still being printed. The
          per-candidate counts sit on the rows below. */}
      {s.payload.fingerprints && s.payload.fingerprints.printable > 0 && (() => {
        const fp = s.payload.fingerprints;
        const counts = Object.values(fp.support).sort((a, b) => b - a);
        const top = counts[0] ?? 0;
        const second = counts[1] ?? 0;
        const text =
          fp.waiting > 0
            ? `${fp.waiting} of ${fp.printable} tracks still being fingerprinted — the card re-checks itself when they land`
            : fp.identified === 0
              ? "AcoustID doesn't know these tracks"
              : top === 0
                ? `${fp.identified} of ${fp.printable} tracks identified, none on these albums`
                : second > 0 && second * 2 > top
                  ? `${fp.identified} of ${fp.printable} tracks identified — they fit more than one of these`
                  : `${fp.identified} of ${fp.printable} tracks identified — not enough of them agree to settle it`;
        return (
          <p className="text-xs text-muted-foreground">
            Fingerprints: <span className="text-foreground/80">{text}</span>
          </p>
        );
      })()}
      {/* The fused-album case, said out loud: two folders tagged with one
          artist + title scanned as one album with versions (tags as truth —
          the scan can't tell an EP from a retail album by tags), and
          MusicBrainz has two albums of that name. One match can't cover
          both; Separate (the album page's versions picker) splits them on
          the spot, and each then matches on its own. */}
      {(s.payload.library_versions ?? 1) > 1 && (s.payload.groups ?? []).length > 1 && (
        <p className="mt-1 text-xs text-primary/90">
          {s.payload.library_versions} versions here and {(s.payload.groups ?? []).length} albums
          on MusicBrainz — if these are different albums that share a name, separate the versions
          on{" "}
          {onOpenAlbum && s.payload.album_id != null ? (
            <button
              type="button"
              className="underline underline-offset-2 hover:text-primary"
              onClick={() =>
                onOpenAlbum(s.payload.album_id as number, s.payload.album_title ?? "", null)
              }
            >
              the album's page
            </button>
          ) : (
            "the album's page"
          )}{" "}
          first (versions button → Separate), then match each.
        </p>
      )}
      <div className="mt-2 space-y-1">
        {sortGroupCandidates(s.payload.groups ?? []).map((g) => (
          <label
            key={g.group_id}
            className="flex cursor-pointer items-start gap-2 rounded px-1.5 py-1 text-sm hover:bg-accent/50"
          >
            <input
              type="radio"
              name={`cand-${s.id}`}
              className="mt-1"
              checked={picked[s.id] === g.group_id}
              onChange={() => setPicked((p) => ({ ...p, [s.id]: g.group_id }))}
            />
            <span className="min-w-0 flex-1">
              {/* Two candidates can render identically — MusicBrainz has
                  genuine near-duplicate groups — so every row carries a way
                  to go look at the real thing, right beside the title.
                  Through the opener plugin: the webview ignores _blank
                  anchors, so a bare <a> silently does nothing. */}
              <span className="flex items-baseline gap-2">
                <span className="min-w-0 truncate">{g.title}</span>
                <button
                  type="button"
                  onClick={(e) => {
                    e.stopPropagation();
                    e.preventDefault();
                    void openUrl(`https://musicbrainz.org/release-group/${g.group_id}`);
                  }}
                  className="shrink-0 text-[11px] text-muted-foreground underline-offset-2 hover:text-foreground hover:underline"
                >
                  view
                </button>
              </span>
              <span className="block text-xs text-muted-foreground">
                {[g.artist, g.album_type, g.first_release_date, g.disambiguation]
                  .filter(Boolean)
                  .join(" · ")}
                {/* This candidate's fingerprint support, in tracks — the
                    number that tells two same-named groups apart. */}
                {s.payload.fingerprints && s.payload.fingerprints.identified > 0 && (
                  <span className={(s.payload.fingerprints.support[g.group_id] ?? 0) > 0 ? " text-primary" : ""}>
                    {" · "}
                    {s.payload.fingerprints.support[g.group_id] ?? 0} of{" "}
                    {s.payload.fingerprints.identified} tracks by fingerprint
                  </span>
                )}
              </span>
            </span>
          </label>
        ))}
      </div>
      <div className="mt-2 flex gap-2">
        <Button
          size="sm"
          className="gap-1.5"
          disabled={busy || !picked[s.id]}
          onClick={() => queueAlbumMatch(s, picked[s.id])}
        >
          Apply
        </Button>
        <Button
          size="sm"
          variant="outline"
          className="gap-1.5"
          disabled={busy}
          onClick={() => resolve(s.id, false)}
        >
          {busyKey === `resolve:${s.id}:false` && <Spinner className="size-3" />}
          Dismiss suggestion
        </Button>
      </div>
    </div>
  );

  // The "Which artist is this?" suggestion, rendered INSIDE the artist's own
  // row in the unidentified lists — the question lives on the artist it's
  // about, not in a pile of cards somewhere else.
  const renderArtistSuggestionBody = (s: MbSuggestion) => {
    const candidates = s.payload.candidates ?? [];
    // ONE candidate is a yes/no question, not a pick — no radio to parse,
    // and the buttons say what they mean. Uniqueness on MusicBrainz still
    // isn't identity (your artist may not be on MB at all while a same-named
    // stranger is), hence the ask.
    const single = candidates.length === 1;
    const Row = single ? "div" : "label";
    const chosen = picked[s.id] ?? (single ? candidates[0].mbid : undefined);
    return (
      <div className="px-3 pb-2.5">
        <p className="text-xs text-muted-foreground">
          <span className="mr-1.5 text-[11px] font-semibold uppercase tracking-wide text-primary">
            Suggestion:
          </span>
          {single
            ? "Is this them? One MusicBrainz artist answers to this name"
            : `${candidates.length} MusicBrainz artists answer to this name`}
        </p>
        {(s.payload.appearances?.length ?? 0) > 0 && (
          <p className="mt-0.5 text-xs text-muted-foreground">
            In your library:{" "}
            {s.payload.appearances!.map((a, i) => (
              <span key={i}>
                {i > 0 && " · "}
                <span className="text-foreground/80">
                  {a.track
                    ? a.album
                      ? `“${a.track}” on ${a.album}`
                      : `“${a.track}”`
                    : a.album}
                </span>
                {/* The album's matched MB group: drill to a release there,
                    find this track, and compare its credited artist against
                    the candidate below. */}
                {a.group_id && (
                  <button
                    type="button"
                    onClick={() =>
                      void openUrl(`https://musicbrainz.org/release-group/${a.group_id}`)
                    }
                    className="ml-1 text-[11px] underline-offset-2 hover:text-foreground hover:underline"
                  >
                    view
                  </button>
                )}
              </span>
            ))}
            {(s.payload.appearance_count ?? 0) > s.payload.appearances!.length &&
              ` · +${s.payload.appearance_count! - s.payload.appearances!.length} more`}
          </p>
        )}
        <div className="mt-2 space-y-1">
          {candidates.map((c) => (
            // A <label> only when there's a radio to label: with a single
            // candidate the row has no input, so Chromium would treat the
            // "view" button as the label's control and :hover it from
            // anywhere in the row.
            <Row
              key={c.mbid}
              className={`flex items-start gap-2 rounded px-1.5 py-1 text-sm ${
                single ? "" : "cursor-pointer hover:bg-accent/50"
              }`}
            >
              {!single && (
                <input
                  type="radio"
                  name={`artist-cand-${s.id}`}
                  className="mt-1"
                  checked={chosen === c.mbid}
                  onChange={() => setPicked((p) => ({ ...p, [s.id]: c.mbid }))}
                />
              )}
              <span className="min-w-0 flex-1">
                {/* "view" rides the name line (opens the MB page), not the
                    row's far edge. */}
                <span className="flex items-baseline gap-2">
                  <span className="min-w-0 truncate">{c.title}</span>
                  <button
                    type="button"
                    onClick={(e) => {
                      e.stopPropagation();
                      e.preventDefault();
                      void openUrl(`https://musicbrainz.org/artist/${c.mbid}`);
                    }}
                    className="shrink-0 text-[11px] text-muted-foreground underline-offset-2 hover:text-foreground hover:underline"
                  >
                    view
                  </button>
                </span>
                <span className="block text-xs text-muted-foreground">
                  {[c.subtitle, c.detail].filter(Boolean).join(" · ")}
                </span>
                {/* MB's English alias, adoptable instead of the canonical
                    script. Disabled until this option is the pick. */}
                {c.en_name && c.en_name !== c.title && (
                  <span
                    className={`mt-0.5 flex items-center gap-1.5 text-[11px] ${
                      chosen === c.mbid ? "text-muted-foreground" : "text-muted-foreground/40"
                    }`}
                  >
                    {/* Ticking the box on a candidate that isn't the pick
                        makes it the pick — the tick only means anything
                        for the chosen one, so the click says both. */}
                    {/* Never disabled (their call, 2026-10-20): the tick
                        is local state that only matters once "This one" is
                        clicked, so it needn't wait out the page's lock. */}
                    <input
                      type="checkbox"
                      checked={!!useEnglish[`${s.id}|${c.mbid}`]}
                      onChange={(e) => {
                        setPicked((p) => ({ ...p, [s.id]: c.mbid }));
                        setUseEnglish((m) => ({ ...m, [`${s.id}|${c.mbid}`]: e.target.checked }));
                      }}
                    />
                    {/* The text toggles the box too (and picks the radio the
                        same way). Not a <label>: the row is already one
                        (for the radio) and labels don't nest — so a click
                        handler, with preventDefault so the outer label
                        doesn't fire the radio a second time. */}
                    <span
                      className="cursor-pointer select-none"
                      onClick={(e) => {
                        e.preventDefault();
                        setPicked((p) => ({ ...p, [s.id]: c.mbid }));
                        setUseEnglish((m) => ({
                          ...m,
                          [`${s.id}|${c.mbid}`]: chosen !== c.mbid ? true : !m[`${s.id}|${c.mbid}`],
                        }));
                      }}
                    >
                      use alias “{c.en_name}”
                    </span>
                  </span>
                )}
              </span>
            </Row>
          ))}
        </div>
        <div className="mt-2 flex gap-2">
          <Button
            size="sm"
            className="gap-1.5"
            disabled={busy || chosen == null || s.payload.artist_id == null}
            onClick={() => {
              // Queued, not run: the row leaves now and the apply lands in
              // the background (see applyQueue.ts).
              const artistId = s.payload.artist_id;
              if (artistId == null || !chosen) return;
              if (runs.isMatching(libraryId)) {
                toast.error(MATCH_LOCK_TITLE);
                return;
              }
              const c = candidates.find((x) => x.mbid === chosen);
              const preferredName =
                (useEnglish[`${s.id}|${chosen}`] && c?.en_name) || null;
              enqueueApply({
                libraryId,
                label: `Match \u{201c}${s.payload.artist_name ?? ""}\u{201d} \u{2192} ${
                  preferredName ?? c?.title ?? "artist"
                }`,
                target: { suggestionId: s.id, artistId },
                run: () =>
                  invoke("mb_apply_entity_match", {
                    kind: "artist",
                    entityId: artistId,
                    mbid: chosen,
                    mbidKind: null,
                    preferredName,
                  }),
                // In place: the card goes, the row reads matched. A page
                // the match folded into another leaves on the silent
                // refetch that follows.
                refresh: false,
                onApplied: () =>
                  patchReview((r) => ({
                    ...r,
                    suggestions: r.suggestions.filter((x) => x.id !== s.id),
                    artists: r.artists.map((a) =>
                      a.artist_id === artistId ? { ...a, state: "matched" as const } : a,
                    ),
                  })),
              });
            }}
          >
            {single ? "Yes, it’s them" : "This one"}
          </Button>
          <Button
            size="sm"
            variant="outline"
            className="gap-1.5"
            disabled={busy}
            onClick={() => resolve(s.id, false)}
          >
            {/* One label for single and multi: what the click DOES (artist
                stays unidentified) rather than a certainty claim ("not
                them") the user may not be able to make. */}
            {busyKey === `resolve:${s.id}:false` && <Spinner className="size-3" />}
            Dismiss suggestion
          </Button>
        </div>
      </div>
    );
  };

  // The library map's tree, flattened one level: albums grouped under their
  // CREDITED artists (containment instead of edges — a joint album chips
  // under every member), feature-only artists as a dot grid below. "Done" is
  // NOTHING RED — every node matched, group-matched (albums), or gray.
  // Memoized on the review: the wall and the feature strip are memo
  // components, and they can only skip a render if the arrays they're
  // handed are the same objects as last time. Rebuilding these every
  // render (they're cheap to build) re-rendered both every time anything
  // in the center changed — most of a cached arrival's wait.
  const { albumsByArtist, orphanAlbums } = useMemo(() => {
    const albumsByArtist = new Map<number, MbAlbumRow[]>();
    const orphanAlbums: MbAlbumRow[] = [];
    for (const al of albums) {
      if (al.artist_ids.length === 0) {
        orphanAlbums.push(al);
        continue;
      }
      for (const aid of al.artist_ids) {
        const list = albumsByArtist.get(aid);
        if (list) list.push(al);
        else albumsByArtist.set(aid, [al]);
      }
    }
    return { albumsByArtist, orphanAlbums };
  }, [albums]);
  const albumRed = (a: MbAlbumRow) => !a.ignored && a.state !== "release" && a.state !== "album";
  const artistRed = (a: MbArtistRow) => !a.ignored && a.state !== "matched";
  // Strictly alphabetical (the backend's sort_title order) — the map is a
  // stable picture of the library, not a work queue; the guide's Go buttons
  // and the Artists pane's ready-first lists carry the worklist role.
  const ownerRows = useMemo(() => artists.filter((a) => albumsByArtist.has(a.artist_id)), [artists, albumsByArtist]);
  const featureArtists = useMemo(() => artists.filter((a) => !albumsByArtist.has(a.artist_id)), [artists, albumsByArtist]);
  const albumChip = (al: MbAlbumRow) => (
    <AlbumChip key={al.album_id} al={al} onOpen={setMatchAlbum} />
  );
  const mapReds = artists.filter(artistRed).length + albums.filter(albumRed).length;
  // Completion share over the same population the map colors (ignored
  // entities are out of both sides, per doctrine). One decimal (his ask,
  // 2026-10-05), floored at that place so 100 can only ever mean literally
  // nothing red — 99.97% done still reads 99.9% — and plain "100" then.
  const mapTotal =
    artists.filter((a) => !a.ignored).length + albums.filter((a) => !a.ignored).length;
  const mapPct =
    mapTotal === 0 || mapReds === 0
      ? "100"
      : (Math.floor(((mapTotal - mapReds) / mapTotal) * 1000) / 10).toFixed(1);

  // FLIP for the decision cards: resolving one slides the rest up into the
  // gap instead of snapping (shared recipe — see useFlipList).
  const flipContainerRef = useRef<HTMLDivElement>(null);
  useFlipList(flipContainerRef);

  // Panes share one scroll container, so a bare setPane strands the user at
  // whatever scrollTop the last pane left. Every navigation goes through
  // here: switch, then (post-commit) land on the named section or the top.
  const [paneAnchor, setPaneAnchor] = useState<string | null>(null);
  useEffect(() => {
    if (!paneAnchor) return;
    const el = paneAnchor === "__top" ? null : document.getElementById(paneAnchor);
    if (el) el.scrollIntoView({ block: "start" });
    else flipContainerRef.current?.scrollTo({ top: 0 });
    setPaneAnchor(null);
  }, [pane, paneAnchor]);
  const goTo = (p: PaneId, anchor?: string) => {
    setTab(p);
    setPaneAnchor(anchor ?? "__top");
    startPaneSwitch(() => setPane(p));
  };
  const paneReady = !paneSwitching && tab === pane;

  if (loading && !review) {
    return (
      <div className="flex flex-1 items-center justify-center py-16">
        <Spinner className="size-6" />
      </div>
    );
  }

  // `count` is the size of the pane; `alert` (red) is the blocking work —
  // unidentified owners / unidentified albums — and `warn` (gold) the softer
  // tier: feature-only names and albums awaiting a release pick. Same colors
  // as the pane's own section headings, so the rail predicts the page.
  // "Needs a decision" leads — it's required work, not reference — and it
  // only exists while there IS something to decide.
  // Opted out of online metadata: only the LOCAL panes remain — unlinked
  // credits, file problems (and History below). Everything MusicBrainz-backed
  // disappears rather than sitting permanently "unfinished".
  // The map keeps the top slot — the whole-library picture, with the guided
  // steps and the how-it-works primer living right on it.
  const NAV: { id: PaneId; label: string; count: number; warn?: number; alert?: number }[] = [
    // Sources first (user's call, 2026-09-11): where every value came from —
    // tags, MusicBrainz, edits — per album and loose track. Reference, not
    // work; the map stays the landing.
    { id: "sources" as const, label: "Sources", count: 0 },
    ...(onlineEnabled
      ? [
          {
            id: "map" as const,
            label: "Library map",
            // Rendered as a status word, not numbers — "complete" is the
            // map's whole promise (nothing red), a count is just noise.
            count: 0,
          },
          {
            id: "artists" as const,
            label: "Artists",
            count: artists.length,
            // Red = unmatched owners (the main list); gold = the
            // feature-only names — the pane's own section colours.
            alert: artists.filter(
              (a) => a.state !== "matched" && !a.ignored && a.album_count > 0,
            ).length,
            warn: artists.filter(
              (a) => a.state !== "matched" && !a.ignored && a.album_count === 0,
            ).length,
          },
          {
            id: "albums" as const,
            label: "Albums",
            count: albums.length,
            alert: albums.filter(
              (a) => (a.state === "notfound" || a.state === "unchecked") && !a.ignored,
            ).length,
            warn: albums.filter((a) => a.state === "album" && !a.ignored).length,
          },
        ]
      : []),
    ...(unlinked.length > 0
      ? [
          {
            id: "credits" as const,
            label: "Unlinked credits",
            count: unlinked.length,
            warn: unlinked.length,
          },
        ]
      : []),
    ...(onlineEnabled && (review?.gaps.length ?? 0) > 0
      ? [
          {
            id: "gaps" as const,
            label: "Track lists differ",
            count: review?.gaps.length ?? 0,
          },
        ]
      : []),
    {
      id: "files",
      label: "File problems",
      count: fallbacks.length + issues.length + duplicates.length,
      warn: issues.length + duplicates.length,
    },
  ];
  // History is pinned to the nav's bottom, apart from the work sections — a
  // ledger, not a queue.
  const historyCount = review?.changes.length ?? 0;

  // Above the tabs only the opt-out notice remains (user's call, 2026-09-26:
  // the work banners — apply queue, pass queue — live in a footer under
  // the pane, so the top reserves no space for them). With it
  // absent, the tabs sit flush at the top: no spacer, no rule.
  const bannersAbove = !!review && !onlineEnabled;

  return (
    <div className="flex min-h-0 flex-1 flex-col">
      {/* The recorded opt-out, visible and reversible where it bites. */}
      {review && !onlineEnabled && (
        <div className="-ml-4 flex items-center gap-3 bg-muted/30 px-4 py-2">
          <p className="min-w-0 flex-1 text-sm text-muted-foreground">
            Online metadata is off for this library — nothing here talks to MusicBrainz, and
            albums and artists aren’t matched.
          </p>
          <Button
            size="sm"
            variant="outline"
            className="shrink-0"
            disabled={busy}
            onClick={async () => {
              try {
                await invoke("set_library_setting", {
                  libraryId,
                  key: "online_metadata",
                  value: "on",
                });
                await refresh();
                toast.success("Online metadata is on — run a matching pass to start identifying.");
              } catch (e) {
                toast.error(String(e));
              }
            }}
          >
            Turn on
          </Button>
        </div>
      )}
    {/* Same border the nav/pane divider uses, closing the header off from
        the columns. The spacing
        under the line lives INSIDE the nav (padding, not row padding) so the
        nav's border-r runs all the way up to touch it — and the pane's pt is
        scroll-container padding, so scrolled content passes flush beneath
        the line. -ml-4/pl-4: both hosts pad 16px left; the row backs out of
        it to run the border to the modal's edge, and the nav puts it back. */}
    <div className={`-ml-4 flex min-h-0 flex-1 flex-col ${bannersAbove ? "border-t" : ""}`}>
      {/* Section tabs across the top (user's call, 2026-09-10 — the page has
          the width): every section at a glance with its size, so nothing
          hides below a fold. History sits at the far end, apart from the
          work sections — it's the ledger, not a queue. */}
      {/* gap-1, not gap-0.5: at 125%/150% display scaling a 2px gap is a
          fractional device-pixel step, so alternating rows rendered on
          half-pixels — the tiny warn icons visibly smeared off-center on
          those rows. 4px stays integer at every common scale factor. */}
      {/* pl-4 on the tabs and the pane put back what the row's -ml-4 took
          out, so content lines up with the host's padding while the rules
          run edge to edge. */}
      <nav className="flex shrink-0 flex-wrap items-center gap-1 border-b py-2 pl-4 pr-3">
        {NAV.map((n) => (
          <button
            key={n.id}
            onClick={() => goTo(n.id)}
            className={`flex items-center gap-2 rounded-md px-2 py-1.5 text-left text-sm transition-colors ${
              tab === n.id ? "bg-accent text-foreground" : "text-muted-foreground hover:text-foreground"
            }`}
          >
            <span className="whitespace-nowrap">{n.label}</span>
            {/* The two numbers sit together as one cluster — they're both
                "how much is in here", so the label is what they're apart from.
                Omitted entirely when there's nothing to show (Sources), so
                the gap doesn't leave a blank tail. */}
            {(n.id === "map" || (n.alert ?? 0) > 0 || (n.warn ?? 0) > 0 || n.count > 0) && (
            <span className="flex shrink-0 items-center gap-1">
              {n.id === "map" ? (
                <span
                  className={`text-xs tabular-nums ${mapReds > 0 ? "text-primary" : "text-emerald-400"}`}
                >
                  {mapPct}%
                </span>
              ) : (
                <>
                  {/* Digits have no descenders, so a line-box-centered icon
                      reads a pixel low — the same lift CircleCheck gets. */}
                  {/* scale-90: a circle fills its icon box while the triangle
                      is inset, so at equal sizes the circle reads bigger. */}
                  {(n.alert ?? 0) > 0 && (
                    <span className="flex items-center gap-0.5 text-xs tabular-nums text-red-400">
                      <CircleAlert size={12} className="-translate-y-px scale-90" />
                      {n.alert}
                    </span>
                  )}
                  {(n.warn ?? 0) > 0 && (
                    <span className="flex items-center gap-0.5 text-xs tabular-nums text-primary">
                      <TriangleAlert size={12} className="-translate-y-px" />
                      {n.warn}
                    </span>
                  )}
                  {n.count > 0 && (
                    <span className="text-xs tabular-nums text-muted-foreground">
                      {n.count}
                    </span>
                  )}
                </>
              )}
            </span>
            )}
          </button>
        ))}
        {/* A running pass's progress is the strip above this page (see
            MetadataPage), not a rail item. */}
        <button
          onClick={() => goTo("history")}
          className={`ml-auto flex items-center gap-2 rounded-md px-2 py-1.5 text-left text-sm transition-colors ${
            tab === "history"
              ? "bg-accent text-foreground"
              : "text-muted-foreground hover:text-foreground"
          }`}
        >
          <span className="whitespace-nowrap">History</span>
          {historyCount > 0 && (
            <span className="text-xs tabular-nums text-muted-foreground">{historyCount}</span>
          )}
        </button>
      </nav>

      {/* Padding on the SCROLL CONTAINER: at rest it holds the header clear
          of the line above, and scrolled content still passes through it
          (overflow clips at the padding edge), so rows slide flush beneath
          the border instead of stopping short. The base pt-1 keeps a focused
          input's ring from clipping. */}
      {/* overflow-anchor:none — Chromium's scroll anchoring compensates
          scrollTop when content above the viewport shrinks, which pins the
          on-screen cards in place after a card above is resolved. That both
          reads as a scroll "jump" AND silences the FLIP animation (rect
          deltas become zero, so nothing slides). With anchoring off, the
          cards below visibly slide up into the freed space. */}
      <div
        ref={flipContainerRef}
        className="min-h-0 flex-1 space-y-4 overflow-y-auto pl-4 pr-4 pt-3 pb-4 [overflow-anchor:none]"
      >
      {/* Mid-switch: nothing of the old pane, nothing of the new until it's
          fully rendered — just the spinner. */}
      {!paneReady && (
        // h-full: the scroll container is a flex item with a resolved
        // height, so this fills it and the spinner sits mid-pane.
        <div className="flex h-full items-center justify-center">
          <Spinner className="size-6" />
        </div>
      )}
      {paneReady && (
      <>
      {/* The library map: guide checklist up top (the grind order that
          actually converges — between stages the PASS does the multiplying),
          then the whole library as state-colored nodes. Fill carries state
          alongside color (solid / light / hollow / muted) so red-green
          colorblindness never hides the difference. */}
      {pane === "sources" && <SourcesPage libraryId={libraryId} />}
      {pane === "map" && (
        <section className="space-y-4">
          {/* No standing "run a pass" strip (user's call, 2026-09-26): the
              queue count and the pass select by the same rules, so a pass
              only has work when the footer's queue banner is up — and that
              banner carries the button. Step 0 covers the first pass. */}

          {/* Presentation, per library: the grind can live entirely in here —
              turning this off clears MB chips and Match menu items from album
              and artist pages and track lists, without touching matching
              itself. On by default. The sidebar's pending-work triangle
              stays (cheap to clear, and it marks real queued work). The
              flag lives in the shared visibility store (mbVisibility) —
              this switch reads it like every other page, so nothing here
              can overwrite a click with a stale settings read. */}
          <div className="flex items-center justify-between gap-4 rounded-md border px-3 py-2">
            <div>
              <p className="text-sm">Show MusicBrainz outside this page</p>
              <p className="text-xs text-muted-foreground">
                Match status chips, the track-list check, and “Match to MusicBrainz” menu items on
                album and artist pages and track lists. Off, they stay in here only. Matching keeps
                working either way.
              </p>
            </div>
            <Switch
              checked={!mbHidden}
              onCheckedChange={(v) => {
                setMbHidden(libraryId, !v).catch((e) => toast.error(String(e)));
              }}
            />
          </div>

          {/* The vocabulary (his ask, 2026-10-04): MusicBrainz's ladder —
              artist → release group → release → track — and which of the
              library's things each rung is matched to. Collapsed like the
              doctrine below it; read once, then the words in every card
              make sense. */}
          <details className="rounded-md border px-3 py-2">
            <summary className="cursor-pointer select-none text-sm font-medium">
              How MusicBrainz works
            </summary>
            <div className="mt-2 space-y-3 text-xs text-muted-foreground">
              <p>
                MusicBrainz describes music as a ladder of four things, each owned by the one
                above it. Matching is lining your library up with that ladder, one rung at a time.
              </p>
              <ul className="list-disc space-y-1 pl-4">
                <li>
                  <span className="text-foreground">Artist</span> — a person or group with one
                  permanent id, whatever the tags spell. Your{" "}
                  <span className="text-foreground">artist page</span> matches one of these. The
                  match brings the canonical name, aliases, members and member-of lines, and
                  unlocks the artist’s discography for the album step.
                </li>
                <li>
                  <span className="text-foreground">Release group</span> — the album as a work:
                  “Thriller”, with its original release date and type (album, EP, single,
                  compilation…), regardless of how many times it was issued. Your{" "}
                  <span className="text-foreground">album card</span> matches one of these. The
                  card takes the group’s title, date and type, and the card’s artists are
                  identified from the group’s credit.
                </li>
                <li>
                  <span className="text-foreground">Release</span> — one issue of that group: the
                  1982 LP, the 2001 CD, the 2016 remaster, each with its own track list, country,
                  label and cover art. Each{" "}
                  <span className="text-foreground">release of your album</span> (each edition the
                  card holds) matches one of these. This is the match that proves the files: the
                  track list is checked against yours, the release’s credits replace the tags’,
                  feature artists are found, and the release keeps its own year and cover.
                </li>
                <li>
                  <span className="text-foreground">Track</span> — one slot on a release, pointing
                  at a recording that may appear on many releases. Your{" "}
                  <span className="text-foreground">tracks</span> match these through the release:
                  titles and per-track credits come from the matched release; durations always
                  stay the file’s own.
                </li>
              </ul>
              <p>
                That ladder is why the steps run top-down. An artist match narrows the album step
                to that artist’s groups; a group match says which album it is but proves nothing
                about the files; a release match is the only one that checks every track. Until
                the release is picked, an album shows as{" "}
                <span className="text-foreground">matched to a group</span> and its track list is
                unverified. Two of your albums that match the same group are the same album in two
                releases, and combine into one card once both are release-matched.
              </p>
              <p>
                Compilations are release groups credited to{" "}
                <span className="text-foreground">Various Artists</span>, a real MusicBrainz artist
                that stands for “many”; the per-track credits live on the release. A joint credit
                (“A & B”) is not an artist in MusicBrainz — it is two artists on one credit, which
                is what Split is for.
              </p>
            </div>
          </details>

          {/* The doctrine: every name and every album ends in one of a
              handful of states, and the grind has an order. Collapsed by
              default so veterans never scroll past it twice. */}
          <details className="rounded-md border px-3 py-2">
            <summary className="cursor-pointer select-none text-sm font-medium">
              How matching works
            </summary>
            <div className="mt-2 space-y-3 text-xs text-muted-foreground">
              <p>
                Work top-down:{" "}
                <span className="text-foreground">artists first</span> — every artist credited on
                an album or a loose track, one album or twenty; each one identified unlocks their
                whole discography for the next pass —{" "}
                <span className="text-foreground">then albums</span> (a matched release also
                proves everyone credited on it, so an artist you skipped can still be settled by
                their album),{" "}
                <span className="text-foreground">then exact releases</span>. Feature artists are
                filled in automatically as releases are matched; matching them directly is almost
                never needed.
              </p>
              <div>
                <p className="mb-1 font-medium text-foreground">
                  Every artist name ends in exactly one of:
                </p>
                <ul className="list-disc space-y-0.5 pl-4">
                  <li>
                    <span className="text-foreground">Matched</span> — one MusicBrainz artist.
                  </li>
                  <li>
                    <span className="text-foreground">Alias</span> — another spelling of an artist
                    you already have; merging keeps every spelling working.
                  </li>
                  <li>
                    <span className="text-foreground">Persona</span> — a separate identity the same
                    person releases under; both keep their own page.
                  </li>
                  <li>
                    <span className="text-foreground">Split</span> — a joint credit (“A & B”, “A/B”):
                    split it into its members and match each on their own. Never match a joint name
                    directly — MusicBrainz has no artist for it.
                  </li>
                  <li>
                    <span className="text-foreground">Ignored</span> — real but not on MusicBrainz,
                    or not an artist at all (a label, “Soundtrack”, a game title). Ignore stops it
                    counting.
                  </li>
                </ul>
              </div>
              <div>
                <p className="mb-1 font-medium text-foreground">Every album ends in one of:</p>
                <ul className="list-disc space-y-0.5 pl-4">
                  <li>
                    <span className="text-foreground">Release matched</span> — the exact release is
                    pinned (per version, on multi-version cards).
                  </li>
                  <li>
                    <span className="text-foreground">Unknown release</span> — the album is
                    identified but no release picked yet.
                  </li>
                  <li>
                    <span className="text-foreground">No official release</span> — declared: this
                    copy has no MusicBrainz counterpart, and never will.
                  </li>
                  <li>
                    <span className="text-foreground">Deliberately partial</span> — tracks are
                    missing on purpose; the gaps stop warning.
                  </li>
                  <li>
                    <span className="text-foreground">Ignored</span> — stops counting entirely.
                  </li>
                </ul>
              </div>
              <div>
                <p className="mb-1 font-medium text-foreground">
                  Some things only a retag can fix — tags are the source of truth:
                </p>
                <ul className="list-disc space-y-0.5 pl-4">
                  <li>
                    <span className="text-foreground">Album membership</span> — which album a track
                    belongs to IS its ALBUM tag. Moving a track between albums, or making it a
                    loose track (clear the ALBUM tag), happens in the files.
                  </li>
                  <li>
                    <span className="text-foreground">How albums group</span> — same artist + album
                    tags = one album; different = separate. Two different works sharing one name,
                    or one work split across mismatched tags, are tag edits.
                  </li>
                  <li>
                    <span className="text-foreground">A wrong name on specific files</span> — a
                    label or junk string in the artist tag of one rip. Alias is a permanent
                    everywhere-rule for real spellings, not a per-file correction.
                  </li>
                  <li>
                    <span className="text-foreground">Anything under File problems</span> —
                    unreadable or stacked tags are rewritten at the source, then rescanned.
                  </li>
                </ul>
                <p className="mt-1">
                  Everything else — joint credits (Split), spellings (Alias), identities (Persona),
                  one album in several editions (Combine), credits and dates (matching) — is
                  handled here and survives every rescan.
                </p>
              </div>
              <p>
                After a batch of decisions, run the pass — it cashes them in, harvesting credits
                and identifying feature artists, and often clears more than you clicked.
              </p>
            </div>
          </details>
          {/* The one rule above every step (his ask, 2026-10-04): a match
              or an edit made on a guess does damage a pass then builds on;
              Ignore is the honest answer when you can't tell. Prominent
              and permanent — it applies to everything on this page. */}
          <div className="flex items-start gap-3 rounded-md border border-primary/25 bg-primary/5 px-3 py-2">
            <TriangleAlert size={16} className="mt-0.5 shrink-0 text-primary" />
            <div className="min-w-0">
              <p className="text-sm font-medium">Only match or change what you’re sure of</p>
              <p className="text-xs text-muted-foreground">
                A wrong match stamps credits, dates and track titles, and the next pass builds on
                it. When you can’t tell, use Ignore instead: an ignored artist or album stops
                counting, and you can come back to it any time.
              </p>
            </div>
          </div>
          {mapReds === 0 ? (
            <div className="flex items-center gap-3 rounded-md border border-emerald-500/40 bg-emerald-500/5 px-3 py-2">
              <CircleCheck size={16} className="shrink-0 text-emerald-400" />
              <p className="text-sm text-emerald-200/90">
                Nothing left to match — every artist and album is matched or ignored.
              </p>
            </div>
          ) : (
            <div className="overflow-hidden rounded-md border">
              {/* The shape step (user's call, 2026-09-27 / 2026-10-03, moved
                  above step 0 on 2026-10-18 and shown only while the
                  detector has hints): numberless, first, a count and a Go
                  to the library's ALBUMS PAGE (the sidebar's, not this
                  page's Albums tab), where the hints and the combine live.
                  Its Go never waits for the pass: it's what the pass should
                  come after. */}
              {shapeHintCount > 0 && (
                <div className="flex items-center gap-3 px-3 py-2.5">
                  <span className="size-5 shrink-0" />
                  <div className="min-w-0 flex-1">
                    <p className="text-sm font-medium">
                      Fix the library’s shape
                      <span className="font-normal text-muted-foreground">
                        {" — "}
                        {shapeHintCount} suggested {shapeHintCount === 1 ? "combine" : "combines"}
                      </span>
                    </p>
                    <div className="space-y-1 text-xs text-muted-foreground">
                      <p>
                        The scan can’t always confidently tell when multiple album releases are all
                        part of the same release group — also, sometimes tracks that should be on the
                        same album release have different album/album-artist tags, which waverunner
                        interprets as different albums.
                      </p>
                      <p>
                        Go to the albums page: the suggestions are listed under Review, and any
                        albums can be selected and combined from the right-click menu.
                      </p>
                      <p>
                        Merged albums match on their own, and a match made on a fragment is lost
                        when you merge it later — so do this first.
                      </p>
                      {/* Their call, 2026-10-19: the details are the match's
                          to fill in; the combine's job is the tracks. */}
                      {onlineEnabled && (
                        <p>
                          Don’t sweat titles or disc names while combining. The match that follows
                          sets each album’s title and names its discs, and a rename covers the
                          rest. What a combine ideally gets right is the tracks: together, on the
                          right disc numbers, in the right order.
                        </p>
                      )}
                    </div>
                  </div>
                  {onOpenAlbums && (
                    <Button
                      size="sm"
                      variant="outline"
                      className="shrink-0"
                      onClick={() => {
                        onOpenAlbums();
                        // The Albums page opens the review list on arrival
                        // (user's call, 2026-10-18) — it listens for this
                        // and waits for its hints to load.
                        window.dispatchEvent(
                          new CustomEvent("waverunner:open-shape-review", { detail: { libraryId } }),
                        );
                      }}
                    >
                      Go
                    </Button>
                  )}
                </div>
              )}
              {/* Fingerprinting (their call, 2026-10-20): numberless like
                  the shape row, above step 0 — the pass is what uses the
                  answers. Starts on its own after every scan; this row is
                  the Start for a library that predates it, and the live
                  line while it runs. Hidden once nothing is owed. */}
              {onlineEnabled && (fingerprintJob || fingerprintLeft > 0) && (
                <div className={`flex items-center gap-3 px-3 py-2 ${shapeHintCount > 0 ? "border-t" : ""}`}>
                  <span className="size-5 shrink-0" />
                  <div className="min-w-0 flex-1">
                    <p className="flex items-center gap-1.5 text-sm font-medium">
                      <span className="shrink-0">
                        Fingerprint tracks
                        <span className="font-normal text-muted-foreground"> —</span>
                      </span>
                      {fingerprintJob && <Spinner className="size-3.5 shrink-0 text-muted-foreground" />}
                      <span className="truncate font-normal text-muted-foreground">
                        {fingerprintJob
                          ? `${fingerprintJob.done}/${fingerprintJob.total}${
                              fingerprintJob.detail ? ` · ${fingerprintJob.detail}` : ""
                            }`
                          : `${fingerprintLeft} ${fingerprintLeft === 1 ? "track" : "tracks"}, ~${fingerprintMinutes} min`}
                      </span>
                    </p>
                    <p className="text-xs text-muted-foreground">
                      Reads the first two minutes of each track and asks AcoustID which MusicBrainz
                      recordings it is — identity for matching to go on instead of titles. Runs on its
                      own after a scan; cancelling keeps what's done.
                    </p>
                  </div>
                  {fingerprintJob ? (
                    <Button
                      size="sm"
                      variant="outline"
                      className="shrink-0"
                      onClick={() => void cancelBackgroundJob(fingerprintJob.id).catch(() => {})}
                    >
                      Cancel
                    </Button>
                  ) : (
                    <Button size="sm" variant="outline" className="shrink-0" onClick={() => void startFingerprinting()}>
                      Start
                    </Button>
                  )}
                </div>
              )}
              {guideStep0 && (
                <div
                  className={`flex items-center gap-3 bg-accent/40 px-3 py-2 ${
                    shapeHintCount > 0 || (onlineEnabled && (fingerprintJob || fingerprintLeft > 0)) ? "border-t" : ""
                  }`}
                >
                  <span className="flex size-5 shrink-0 items-center justify-center rounded-full border border-primary text-[11px] text-primary">
                    0
                  </span>
                  <div className="min-w-0 flex-1">
                    <p className="flex items-center gap-1.5 text-sm font-medium">
                      <span className="shrink-0">
                        Run the first matching pass
                        <span className="font-normal text-muted-foreground"> —</span>
                      </span>
                      {running && <Spinner className="size-3.5 shrink-0 text-muted-foreground" />}
                      <span className="truncate font-normal text-muted-foreground">
                        {running
                          ? "running"
                          : `${[
                              uncheckedAlbums > 0 &&
                                `${uncheckedAlbums} ${uncheckedAlbums === 1 ? "album" : "albums"}`,
                              uncheckedArtists > 0 &&
                                `${uncheckedArtists} ${uncheckedArtists === 1 ? "artist" : "artists"}`,
                              pendingPass.length > 0 && `${pendingPass.length} queued`,
                              // Live from the job, no count (their call,
                              // 2026-10-20): the number lagged the job.
                              fingerprintJob && "waiting on fingerprints",
                            ]
                              .filter(Boolean)
                              .join(" · ")}, ~${passEstimateMinutes} min`}
                      </span>
                    </p>
                    <p className="text-xs text-muted-foreground">
                      Asks MusicBrainz about every album and artist here. Most match on their own;
                      whatever it can't settle comes back as the steps below.
                    </p>
                  </div>
                  {!running &&
                    (passQueued ? (
                      renderPassQueued()
                    ) : (
                      <Button
                        size="sm"
                        variant="outline"
                        className="shrink-0"
                        disabled={busy}
                        onClick={rerunMatching}
                      >
                        Run pass now
                      </Button>
                    ))}
                </div>
              )}
              {(
                [
                  [
                    1,
                    "Match your artists",
                    guideOwnerLeft,
                    clusterOwners.length + artistSuggestionsOwners.length,
                    "artists",
                    "Every artist credited on an album or a loose track, one album or twenty — each one identified unlocks their whole discography for automatic matching on the next pass, and narrows step 2 to their release groups.",
                  ],
                  [
                    2,
                    "Match album release groups",
                    guideAlbumsLeft,
                    albumSuggestions.length,
                    "albums",
                    "Matched albums prove the artists credited on them — an artist you skipped in step 1 is settled by their album here — so pick exact releases where you can.",
                  ],
                  [
                    3,
                    "Match album releases",
                    guideReleasesLeft,
                    // Versions the pass narrowed to a short list of
                    // releases — a click in the picker, not a search.
                    matchState?.releases_narrowed ?? 0,
                    "albums",
                    "Albums matched to a release group still need the exact release your files are — that pick brings the track list and credits.",
                  ],
                  [
                    4,
                    "Feature artists",
                    guideFeatureLeft,
                    clusterFeatures.length + artistSuggestionsFeatures.length,
                    "artists",
                    "Don't match these directly — matched releases identify them automatically. What's left once your albums are done are the genuine questions.",
                  ],
                ] as const
              ).map(([n, title, left, ready, target, desc], _i, steps) => {
                // A step is DONE only when it has nothing left AND every
                // numbered step before it is done (their call, 2026-10-25):
                // the steps read in order, and "Feature artists ✓" above
                // three open steps said the opposite of the truth — matched
                // releases are what settle most of its rows.
                const done = left === 0 && steps.slice(0, n - 1).every((s) => s[2] === 0);
                const waitsFor = left === 0 && !done ? guideStage : 0;
                return (
                <Fragment key={n}>
                <div
                  className={`flex items-center gap-3 border-t px-3 py-2 ${
                    guideCurrent === n ? "bg-accent/40" : ""
                  }`}
                >
                  <span
                    className={`flex size-5 shrink-0 items-center justify-center rounded-full border text-[11px] ${
                      done
                        ? "border-primary bg-primary text-primary-foreground"
                        : guideCurrent === n
                          ? "border-primary text-primary"
                          : "border-border text-muted-foreground"
                    }`}
                  >
                    {done ? "✓" : n}
                  </span>
                  <div className="min-w-0 flex-1">
                    <p className="text-sm font-medium">
                      {title}
                      {left > 0 && (
                        <span className="font-normal text-muted-foreground"> — {left} left</span>
                      )}
                      {waitsFor > 0 && (
                        <span className="font-normal text-muted-foreground"> — nothing yet; after step {waitsFor}</span>
                      )}
                      {/* Cards waiting with pre-fetched candidates — the
                          cheapest clicks in the stage, so they're advertised
                          from here. */}
                      {ready > 0 && (
                        <span className="font-normal text-primary"> · {ready} with suggestions</span>
                      )}
                    </p>
                    <p className="text-xs text-muted-foreground">{desc}</p>
                  </div>
                  {left > 0 && (
                    // Steps 1–4 wait for the first pass (user's call,
                    // 2026-09-27): it does the bulk of them for free. And
                    // they go IN ORDER (their call, 2026-10-25): a later
                    // step's Go waits until every earlier step is clear,
                    // since each step's matches do part of the next one.
                    <Button
                      size="sm"
                      variant="outline"
                      className="shrink-0"
                      disabled={!passRan || (guideStage > 0 && n > guideStage)}
                      title={
                        !passRan
                          ? "Run the first matching pass (step 0) first"
                          : guideStage > 0 && n > guideStage
                            ? `Finish step ${guideStage} first`
                            : undefined
                      }
                      onClick={() => goTo(target)}
                    >
                      Go
                    </Button>
                  )}
                </div>
                {/* Between steps: one thin muted line, no controls (their
                    call, 2026-10-20) — the pass is what turns a step's
                    answers into matches, and the queue banner is where it's
                    run from. */}
                {n < 4 && (
                  <p className="border-t py-1 pl-11 pr-3 text-[11px] text-muted-foreground">
                    Before step {n + 1}, empty the matching queue if there is one — what you settled
                    above only becomes matched once it runs.
                  </p>
                )}
                {/* The two background fetches, each under the stage whose
                    matches scope it — MusicBrainz's request budget is the
                    bottleneck, so they run while you keep browsing, and the
                    dialogs open instantly from the cache afterwards. */}
                {(n === 1 || n === 2) && (() => {
                  const isGroups = n === 1;
                  const job = isGroups ? groupsJob : releasesJob;
                  const count = isGroups ? prefetchEstimate?.artists ?? 0 : prefetchEstimate?.groups ?? 0;
                  const minutes = prefetchMinutes(isGroups ? count * 1.5 : count);
                  const title = isGroups ? "Prefetch release groups" : "Prefetch releases";
                  const scope = isGroups
                    ? `${count} ${count === 1 ? "artist" : "artists"}`
                    : `${count} ${count === 1 ? "album" : "albums"}`;
                  const desc = isGroups
                    ? "Fetches each identified artist's discography in the background so the release group picker opens instantly. Get the main artist matches right first — only matched artists with unmatched albums are fetched."
                    : "Fetches every matched group's release list in the background so the release picker opens instantly. Pick release groups accurately first — only matched groups with an unresolved release are fetched.";
                  return (
                    <div className="flex items-center gap-3 border-t bg-muted/20 py-2 pl-11 pr-3">
                      <div className="min-w-0 flex-1">
                        <p className="flex items-center gap-1.5 text-sm">
                          <span className="shrink-0">
                            {title}
                            <span className="text-muted-foreground"> —</span>
                          </span>
                          {/* Running: a spinner right after the dash, ahead
                              of the counter, so the line reads as live. */}
                          {job && <Spinner className="size-3.5 shrink-0 text-muted-foreground" />}
                          <span className="truncate text-muted-foreground">
                            {job
                              ? `${job.done}/${job.total}${job.detail ? ` · ${job.detail}` : ""}`
                              : count > 0
                                ? `${scope}, ~${minutes} min`
                                : "nothing left to fetch"}
                          </span>
                        </p>
                        <p className="text-xs text-muted-foreground">{desc}</p>
                      </div>
                      {job ? (
                        <Button
                          size="sm"
                          variant="outline"
                          className="shrink-0"
                          onClick={() => void cancelBackgroundJob(job.id).catch(() => {})}
                        >
                          Cancel
                        </Button>
                      ) : count > 0 ? (
                        <Button
                          size="sm"
                          variant="outline"
                          className="shrink-0"
                          disabled={running || !passRan}
                          title={
                            !passRan
                              ? "Run the first matching pass (step 0) first"
                              : running
                                ? "Waits for the matching pass to finish"
                                : undefined
                          }
                          onClick={() =>
                            void startPrefetch(
                              isGroups ? "mb_prefetch_groups_start" : "mb_prefetch_releases_start",
                            )
                          }
                        >
                          Prefetch
                        </Button>
                      ) : null}
                    </div>
                  );
                })()}
                </Fragment>
                );
              })}
              {/* Only offered while a pass has something to act on: queued
                  matches, never-examined albums, or artists it can derive.
                  (The queue alone isn't the test — artist matches and
                  accepted cards don't enqueue, yet they're exactly what a
                  pass cashes in.) */}
              {/* No closing pass button — the queue banner owns the standing
                  one; the between-step rows above carry it where the guide
                  says to run it. (This whole checklist section is due for a
                  redesign.) */}
            </div>
          )}

          {/* Legend. */}
          <div className="flex flex-wrap items-center gap-x-4 gap-y-1 text-xs text-muted-foreground">
            <span className="flex items-center gap-1.5">
              <span className="inline-block h-3 w-4 rounded-sm border border-emerald-500/60 bg-emerald-500/20" />
              matched
            </span>
            <span className="flex items-center gap-1.5">
              <span className="inline-block h-3 w-4 rounded-sm border border-primary/60 bg-primary/10" />
              album matched, releases unresolved (· n/m on multi-version cards)
            </span>
            <span className="flex items-center gap-1.5">
              <span className="inline-block h-3 w-4 rounded-sm border border-red-500/60" />
              unmatched
            </span>
            <span className="flex items-center gap-1.5">
              <span className="inline-block h-3 w-4 rounded-sm border border-transparent bg-muted" />
              ignored
            </span>
            <span className="ml-auto">click a node to match or ignore it</span>
          </div>

          {/* Artist rows: the tree with containment instead of edges. Rows
              with red float to the top — the top of the wall IS the worklist. */}
          <MapWall
            rows={ownerRows}
            albumsByArtist={albumsByArtist}
            onMatchArtist={setMatchArtist}
            onMatchAlbum={setMatchAlbum}
            resetKey={`map|${libraryId}`}
          />
          {orphanAlbums.length > 0 && (
            <div className="flex items-start gap-2">
              <span className="w-44 shrink-0 px-1.5 py-0.5 text-xs italic text-muted-foreground">
                No artist
              </span>
              <div className="flex min-w-0 flex-1 flex-wrap gap-1">{orphanAlbums.map(albumChip)}</div>
            </div>
          )}

          {/* Artists with no albums here — features and loose-track credits.
              No children to branch, so they cluster as their own strip. */}
          {featureArtists.length > 0 && (
            <FeatureStrip artists={featureArtists} onMatchArtist={setMatchArtist} />
          )}
        </section>
      )}

      {/* Where the library stands. Every number is a tally of `albums` below,
          so the summary and the list can never disagree — and each is a
          filter, because a count you can't open is just trivia. */}
      {pane === "albums" && (
      <section>
        <div className="mb-4 flex items-center gap-2">
          <h3 className="text-base font-semibold uppercase tracking-wide text-muted-foreground">
            <span className="text-xl text-foreground">{albumsIdentified.length}</span> of{" "}
            <span className="text-xl text-foreground">{albums.length}</span> albums identified
          </h3>
          <div className="ml-auto w-44">
            <ClearableInput
              value={albumFilter}
              onValueChange={setAlbumFilter}
              placeholder="Filter…"
              className="h-7 text-xs"
            />
          </div>
          {counts.unchecked > 0 && !running && (
            <Button
              size="sm"
              variant="outline"
              className="shrink-0 gap-1.5"
              onClick={rerunMatching}
            >
              <RefreshCw size={13} />
              Match {counts.unchecked}
            </Button>
          )}
        </div>

        {/* Rows with a ready answer float to the top and carry their
            suggestion underneath, like the artist rows (their call,
            2026-10-20 — the cards used to sit in a separate pile with the
            album listed again below). */}
        {albumsUnmatched.length > 0 && (
          <div className="mb-8" id="sec-albums-unmatched">
            <h4 className="mb-1.5 flex items-center gap-1.5 text-sm font-semibold uppercase tracking-wide text-red-400">
              <CircleSlash size={14} />
              Unmatched albums ({albumsUnmatched.length})
            </h4>
            <WindowedList
              items={[...albumsUnmatched].sort(albumReadyFirst)}
              keyOf={(a) => a.album_id}
              className="overflow-hidden rounded-md border border-red-500/30"
              resetKey={`albums-unmatched|${libraryId}|${albumFilter}`}
              renderRow={(a, i) => {
                const sug = suggestionByAlbum.get(a.album_id);
                return (
                  <div className={`${i === 0 ? "" : "border-t"} ${i % 2 === 1 ? "bg-muted/20" : ""}`}>
                    <AlbumRow
                      a={a}
                      first
                      disabled={!!sug}
                      onMatch={setMatchAlbum}
                      onIgnore={ignoreAlbum}
                      onCombine={startCombine}
                      onOpen={openAlbumRow}
                      onOpenSibling={openSibling}
                      locked={busy}
                      lockTitle={running ? MATCH_LOCK_TITLE : PAGE_BUSY_TITLE}
                    />
                    {sug && renderAlbumSuggestionBody(sug)}
                  </div>
                );
              }}
            />
          </div>
        )}

        {/* Group-matched albums know WHICH album they are but not which
            release — one pick in the dialog away from green, so they get
            their own gold shelf instead of hiding among the finished. */}
        {albumsReleaseUnknown.length > 0 && (
          <div className="mb-8">
            <h4 className="mb-1.5 flex items-center gap-1.5 text-sm font-semibold uppercase tracking-wide text-primary">
              <TriangleAlert size={14} />
              Unmatched releases ({albumsReleaseUnknown.length})
            </h4>
            <p className="mb-1.5 text-xs text-muted-foreground">
              The album is known, but not which release your files are — until one is picked, the
              track list can’t be checked.
            </p>
            <WindowedList
              items={albumsReleaseUnknown}
              keyOf={(a) => a.album_id}
              className="overflow-hidden rounded-md border border-primary/30"
              resetKey={`albums-release|${libraryId}|${albumFilter}`}
              renderRow={(a, i) => (
                <AlbumRow
                  a={a}
                  first={i === 0}
                  odd={i % 2 === 1}
                  onMatch={setMatchAlbum}
                  onCombine={startCombine}
                  onOpen={openAlbumRow}
                  onOpenSibling={openSibling}
                  onApplySuggested={applySuggestedRelease}
                  locked={busy}
                  lockTitle={running ? MATCH_LOCK_TITLE : PAGE_BUSY_TITLE}
                />
              )}
            />
          </div>
        )}

        {albumsFullyIdentified.length > 0 && (
          <>
            <h4 className="mb-1.5 flex items-center gap-1.5 text-sm font-semibold uppercase tracking-wide text-emerald-400">
              <CircleCheck size={14} className="-translate-y-px" />
              Identified ({albumsFullyIdentified.length})
            </h4>
            <WindowedList
              items={albumsFullyIdentified}
              keyOf={(a) => a.album_id}
              className="overflow-hidden rounded-md border border-emerald-500/30"
              resetKey={`albums-identified|${libraryId}|${albumFilter}`}
              renderRow={(a, i) => (
                <AlbumRow
                  a={a}
                  first={i === 0}
                  odd={i % 2 === 1}
                  onMatch={setMatchAlbum}
                  onCombine={startCombine}
                  onOpen={openAlbumRow}
                  onOpenSibling={openSibling}
                  locked={busy}
                  lockTitle={running ? MATCH_LOCK_TITLE : PAGE_BUSY_TITLE}
                />
              )}
            />
          </>
        )}
      </section>
      )}

      {pane === "artists" && (
        <section>
          <div className="mb-4 flex items-center gap-2">
            {/* Numbers hold the larger size; the words step down and go to
                caps, so the counts read as the headline. */}
            {/* Words recede, numbers carry the message. */}
            <h3 className="text-base font-semibold uppercase tracking-wide text-muted-foreground">
              <span className="text-xl text-foreground">{artistsMatched}</span> of{" "}
              <span className="text-xl text-foreground">{artists.length}</span> artists identified
            </h3>
            <div className="ml-auto w-44">
              <ClearableInput
                value={artistFilter}
                onValueChange={setArtistFilter}
                placeholder="Filter…"
                className="h-7 text-xs"
              />
            </div>
          </div>
          {/* Ready-to-answer cards first — merges are one-click structural
              fixes, and the artist cards carry pre-fetched candidates. Then
              the lists, split along the guide's boundary: owners are the
              high-leverage answers, features usually resolve themselves once
              albums are matched. Matched ones are reference — below, cut
              short. */}
          {clusterOwners.length > 0 && (
            <div className="mb-8" id="sec-artists-clusters">
              <h4 className="mb-0.5 flex items-center gap-1.5 text-sm font-semibold uppercase tracking-wide text-red-400">
                <GitMerge size={14} />
                Resolve identities ({clusterOwners.length})
              </h4>
              <p className="mb-1.5 text-xs text-muted-foreground">
                Names that look like one artist spelled differently, with albums here. Match settles
                who they are, merges every spelling, and adopts the MusicBrainz name — biggest
                unlocks first.
              </p>
              <div className="space-y-2">
                {clusterOwners.map((c) => (
                  <ClusterCard
                    key={c.key}
                    cluster={c}
                    tone="owner"
                    busy={busy}
                    busyKey={busyKey}
                    applying={c.members.some(
                      (m) => m.artist_id != null && queuedArtistIds.has(m.artist_id),
                    )}
                    onMatch={(cluster, survivorId) => setClusterMatch({ cluster, survivorId })}
                    onMergeOnly={mergeCluster}
                    onMergeAndSplit={mergeAndSplitCluster}
                    onDismiss={dismissCluster}
                  />
                ))}
              </div>
            </div>
          )}
          {artistsUnmatchedOwners.length > 0 && (
            <div className="mb-8">
              <h4 className="mb-0.5 flex items-center gap-1.5 text-sm font-semibold uppercase tracking-wide text-red-400">
                <CircleSlash size={14} />
                Unmatched artists with albums or loose tracks ({artistsUnmatchedOwners.length})
              </h4>
              <p className="mb-0.5 text-xs text-muted-foreground">
                Every artist credited on an album or a loose track and not yet identified — one
                album or twenty. Each one identified unlocks their whole discography for automatic
                matching on the next pass.
              </p>
              <p className="mb-1.5 text-xs text-muted-foreground">
                Occasionally, it’s easier to match an artist’s album first and let its credits
                identify them — especially when the album credits many artists. The Match dialog
                offers that route when the name itself turns up nothing.
              </p>
              <WindowedList
                items={[...artistsUnmatchedOwners].sort(readyFirst)}
                keyOf={(a) => a.artist_id}
                className="overflow-hidden rounded-md border border-red-500/30"
                resetKey={`artists-owners|${libraryId}|${artistFilter}`}
                renderRow={(a, i) => {
                  const sug = suggestionByArtist.get(a.artist_id);
                  return (
                    <div className={`${i === 0 ? "" : "border-t"} ${i % 2 === 1 ? "bg-muted/20" : ""}`}>
                      <ArtistRow
                        a={a}
                        first
                        disabled={!!sug}
                        locked={busy}
                  lockTitle={running ? MATCH_LOCK_TITLE : PAGE_BUSY_TITLE}
                        onMatch={setMatchArtist}
                        onOpen={openArtistRow}
                        onSplit={setSplitArtist}
                        onLink={openIdentitySame}
                        onPersona={openIdentityPersona}
                        onIgnore={ignoreArtist}
                        onAcceptCredit={acceptCredit}
                        onDismissCredit={dismissCredit}
                      />
                      {sug && renderArtistSuggestionBody(sug)}
                    </div>
                  );
                }}
              />
            </div>
          )}
          {clusterFeatures.length > 0 && (
            <div className="mb-8" id="sec-artists-clusters-features">
              <h4 className="mb-0.5 flex items-center gap-1.5 text-sm font-semibold uppercase tracking-wide text-primary">
                <GitMerge size={14} />
                Resolve identities — features only ({clusterFeatures.length})
              </h4>
              <p className="mb-1.5 text-xs text-muted-foreground">
                Lookalike spellings that only appear as track credits. No need to worry about most
                of these: matched releases settle them on their own.
              </p>
              <div className="space-y-2">
                {clusterFeatures.map((c) => (
                  <ClusterCard
                    key={c.key}
                    cluster={c}
                    tone="feature"
                    busy={busy}
                    busyKey={busyKey}
                    applying={c.members.some(
                      (m) => m.artist_id != null && queuedArtistIds.has(m.artist_id),
                    )}
                    onMatch={(cluster, survivorId) => setClusterMatch({ cluster, survivorId })}
                    onMergeOnly={mergeCluster}
                    onMergeAndSplit={mergeAndSplitCluster}
                    onDismiss={dismissCluster}
                  />
                ))}
              </div>
            </div>
          )}
          {artistsUnmatchedFeatures.length > 0 && (
            <div className="mb-8" id="sec-artists-features">
              <h4 className="mb-0.5 flex items-center gap-1.5 text-sm font-semibold uppercase tracking-wide text-primary">
                <TriangleAlert size={14} />
                Unmatched artists with only features ({artistsUnmatchedFeatures.length})
              </h4>
              <p className="mb-1.5 text-xs text-muted-foreground">
                Credited on tracks or albums but own nothing here — usually resolved automatically
                once their albums are matched. Match albums first.
              </p>
              <WindowedList
                items={[...artistsUnmatchedFeatures].sort(readyFirst)}
                keyOf={(a) => a.artist_id}
                className="overflow-hidden rounded-md border border-primary/30"
                resetKey={`artists-features|${libraryId}|${artistFilter}`}
                renderRow={(a, i) => {
                  const sug = suggestionByArtist.get(a.artist_id);
                  return (
                    <div className={`${i === 0 ? "" : "border-t"} ${i % 2 === 1 ? "bg-muted/20" : ""}`}>
                      <ArtistRow
                        a={a}
                        first
                        disabled={!!sug}
                        locked={busy}
                  lockTitle={running ? MATCH_LOCK_TITLE : PAGE_BUSY_TITLE}
                        onMatch={setMatchArtist}
                        onOpen={openArtistRow}
                        onSplit={setSplitArtist}
                        onLink={openIdentitySame}
                        onPersona={openIdentityPersona}
                        onIgnore={ignoreArtist}
                        onAcceptCredit={acceptCredit}
                        onDismissCredit={dismissCredit}
                      />
                      {sug && renderArtistSuggestionBody(sug)}
                    </div>
                  );
                }}
              />
            </div>
          )}

          {artistsIdentified.length > 0 && (
            <>
              <h4 className="mb-1.5 flex items-center gap-1.5 text-sm font-semibold uppercase tracking-wide text-emerald-400">
                <CircleCheck size={14} className="-translate-y-px" />
                Identified ({artistsIdentified.length})
              </h4>
              <WindowedList
                items={artistsIdentified}
                keyOf={(a) => a.artist_id}
                className="overflow-hidden rounded-md border border-emerald-500/30"
                resetKey={`artists-identified|${libraryId}|${artistFilter}`}
                renderRow={(a, i) => (
                  <ArtistRow
                    a={a}
                    first={i === 0}
                    odd={i % 2 === 1}
                    locked={busy}
                  lockTitle={running ? MATCH_LOCK_TITLE : PAGE_BUSY_TITLE}
                    onMatch={setMatchArtist}
                    onOpen={openArtistRow}
                    onPersona={openIdentityPersona}
                  />
                )}
              />
            </>
          )}
          {artistsUnmatched.length === 0 && artistsIdentified.length === 0 && (
            <p className="px-1 py-2 text-xs text-muted-foreground">Nothing here.</p>
          )}
        </section>
      )}

      {/* Credit names that resolve to no artist. */}
      {pane === "credits" && unlinked.length > 0 && (
        <section>
          <h3 className="mb-1 text-xs font-semibold uppercase tracking-wide text-muted-foreground">
            Credits without an artist ({unlinked.length})
          </h3>
          <p className="mb-2 text-xs text-muted-foreground">
            These credit names don’t resolve to any artist page — usually because they look like an
            existing artist and creating a duplicate would have been a guess. Linking a name is a
            merge: everything credited to it moves to the artist you pick, durably. Undoable from
            History.
          </p>
          <div className="overflow-hidden rounded-md border border-primary/30">
            {unlinked.map((u, i) => (
              <div
                key={u.name}
                className={`flex items-center gap-3 px-3 py-1.5 text-sm ${i === 0 ? "" : "border-t"}`}
              >
                <span className="min-w-0 flex-1 truncate">
                  {u.name}
                  <span className="ml-1.5 text-[11px] text-muted-foreground">
                    {[
                      u.track_count > 0 && `${u.track_count} track${u.track_count === 1 ? "" : "s"}`,
                      u.album_count > 0 && `${u.album_count} album${u.album_count === 1 ? "" : "s"}`,
                    ]
                      .filter(Boolean)
                      .join(" · ")}
                  </span>
                </span>
                {/* One dialog for every answer; the lookalike the scanner
                    spotted leads its list, so the likely case is two clicks. */}
                <Button
                  size="sm"
                  variant="ghost"
                  className={`h-6 shrink-0 gap-1 px-2 text-xs ${
                    u.near_miss_id != null ? "text-primary hover:text-primary" : ""
                  }`}
                  disabled={busy}
                  onClick={() =>
                    setIdentitySource({
                      name: u.name,
                      artistId: null,
                      mode: "same",
                      suggested:
                        u.near_miss_id != null && u.near_miss_title
                          ? { id: u.near_miss_id, name: u.near_miss_title }
                          : null,
                    })
                  }
                >
                  <Equal size={12} />
                  {u.near_miss_title ? `Is “${u.near_miss_title}”?` : "Is really…"}
                </Button>
              </div>
            ))}
          </div>
        </section>
      )}
      {pane === "credits" && unlinked.length === 0 && (
        <p className="py-8 text-center text-sm text-muted-foreground">
          Every credit resolves to an artist.
        </p>
      )}

      {/* Matched, but the track lists disagree */}
      {pane === "gaps" && (review?.gaps.length ?? 0) > 0 && (
        <section>
          <h3 className="mb-1 text-xs font-semibold uppercase tracking-wide text-muted-foreground">
            Track lists that don’t line up ({review!.gaps.length})
          </h3>
          <p className="mb-2 text-xs text-muted-foreground">
            These albums matched, but some tracks couldn’t be paired with the release — the title
            was too different, or the file’s length is more than fifteen seconds off MusicBrainz’s.
            MusicBrainz data — title and artist credits — was <span className="font-medium">not</span>{" "}
            applied to those tracks, so they keep whatever their tags said.{" "}
            <span className="font-medium">Accept</span> says it’s the same song anyway and takes
            MusicBrainz’s title and credits for it. Or fix the tags at the source, rescan, then{" "}
            <span className="font-medium">Re-check</span>.{" "}
            <span className="font-medium">Partial</span> declares the missing tracks deliberate —
            you only keep part of this album — and holds through every future check.{" "}
            <span className="font-medium">Ignore</span> just hides the warning — it returns on the
            next check.
          </p>
          <div className="space-y-2">
            {review!.gaps.map((g) => {
              const mine = g.rows.filter((r) => r.side === "ours").length;
              const theirs = g.rows.length - mine;
              return (
                <div
                  key={`${g.album_id}:${g.release_label ?? ""}`}
                  data-gap-album={g.album_id}
                  className={`rounded-md border bg-primary/5 p-3 ${
                    // The focused card brightens its own border rather than
                    // drawing a ring outside it — a ring sits past the box
                    // and the pane's scroll edge clipped it on the left.
                    focus?.albumId === g.album_id ? "border-primary" : "border-primary/40"
                  }`}
                >
                  <div className="flex items-start justify-between gap-3">
                    <p className="min-w-0 break-words text-sm">
                      {/* The title opens the album page on THIS diff's release,
                          the same link the Albums pane's rows carry. */}
                      {onOpenAlbum ? (
                        <button
                          type="button"
                          onClick={() => onOpenAlbum(g.album_id, g.title, g.release_id)}
                          className="text-left font-medium underline-offset-2 hover:underline"
                          title="Open this album on this release"
                        >
                          {g.title}
                        </button>
                      ) : (
                        <span className="font-medium">{g.title}</span>
                      )}
                      {g.artist_title && (
                        <span className="text-muted-foreground"> — {g.artist_title}</span>
                      )}
                      {g.release_label && (
                        <span className="ml-1.5 rounded border border-muted-foreground/30 px-1 py-px text-[10px] text-muted-foreground">
                          {g.release_label}
                        </span>
                      )}
                      {/* leading-none: the text's line box equals its font
                          size, so items-center truly centers it on the icon
                          instead of on a taller box with descender room. */}
                      <span className="mt-1 flex items-center gap-1 text-xs leading-none text-primary/90">
                        <TriangleAlert size={12} className="shrink-0" />
                        {[
                          mine > 0 && `${mine} of your tracks unmatched`,
                          theirs > 0 && `${theirs} on the release missing here`,
                        ]
                          .filter(Boolean)
                          .join(" · ")}
                      </span>
                    </p>
                    <div className="flex shrink-0 gap-1.5">
                      {g.rows.filter(acceptable).length > 1 && (
                        <Button
                          size="sm"
                          variant="outline"
                          className="gap-1.5"
                          disabled={busy}
                          title="Every pairable track here is the same song — take MusicBrainz's title and credits for all of them"
                          onClick={() => acceptAll(g)}
                        >
                          {busyKey === `accept-all:${g.album_id}` && <Spinner className="size-3" />}
                          Accept all
                        </Button>
                      )}
                      <Button
                        size="sm"
                        variant="outline"
                        className="gap-1.5"
                        disabled={busy}
                        onClick={() => recheck(g.album_id)}
                      >
                        {busyKey === `recheck:${g.album_id}` && <Spinner className="size-3" />}
                        Re-check
                      </Button>
                      {theirs > 0 && (
                        <Button
                          size="sm"
                          variant="outline"
                          className="gap-1.5"
                          disabled={busy}
                          title="You deliberately keep only part of this album — the missing release tracks stop counting, durably. Undo from History."
                          onClick={() => markPartial(g.album_id)}
                        >
                          {busyKey === `partial:${g.album_id}` && <Spinner className="size-3" />}
                          Partial
                        </Button>
                      )}
                      <Button
                        size="sm"
                        variant="ghost"
                        disabled={busy}
                        onClick={() => dismissGaps(g.album_id)}
                      >
                        Ignore
                      </Button>
                    </div>
                  </div>
                  <ul className="mt-2 space-y-0.5">
                    {[...g.rows]
                      .sort((a, b) => (a.side === b.side ? 0 : a.side === "ours" ? -1 : 1))
                      .slice(0, 12)
                      .map((r) => (
                      <li
                        key={`${r.side}-${r.disc}-${r.position}`}
                        className="flex gap-2 text-xs text-muted-foreground"
                      >
                        <span className="shrink-0 tabular-nums opacity-70">
                          {r.disc}·{r.position}
                        </span>
                        <span className="min-w-0 break-words">
                          {r.side === "mb" ? (
                            <>
                              “{r.title}” — on MusicBrainz, nothing here
                            </>
                          ) : r.counterpart ? (
                            <>
                              “{r.title}” — MusicBrainz has “
                              <span className="text-foreground">{r.counterpart}</span>”
                              {r.title_off && r.length_off ? (
                                <span className="italic opacity-70"> — probably a different song</span>
                              ) : (
                                <>
                                  {r.length_off && (
                                    <span className="italic opacity-70"> — same title, length differs</span>
                                  )}
                                  <button
                                    type="button"
                                    disabled={busy}
                                    onClick={() => acceptTrack(g, r)}
                                    className="ml-1.5 rounded border border-border px-1.5 py-px text-[11px] text-foreground hover:bg-accent disabled:opacity-60"
                                    title="This is the same song — take MusicBrainz's title and credits for it"
                                  >
                                    {busyKey === `accept:${g.album_id}:${r.folder_path}:${r.disc}:${r.position}` ? (
                                      <Spinner className="size-3" />
                                    ) : (
                                      "Accept"
                                    )}
                                  </button>
                                </>
                              )}
                            </>
                          ) : (
                            <>“{r.title}” — nothing at this position on MusicBrainz</>
                          )}
                        </span>
                      </li>
                    ))}
                    {g.rows.length > 12 && (
                      <li className="text-xs text-muted-foreground">
                        …and {g.rows.length - 12} more
                      </li>
                    )}
                  </ul>
                </div>
              );
            })}
          </div>
        </section>
      )}

      {/* File-level notes. Both are long by nature and neither is actionable
          inside waverunner, so they collapse to a line you open on purpose. */}
      {pane === "files" && fallbacks.length > 0 && (
        <Collapsible
          title={`Incomplete tags (${fallbacks.length})`}
          note="Imported with fallbacks for the missing fields. They play normally — fix the tags externally and rescan."
          open
          onToggle={() => {}}
        >
          {fallbacks.map((f, i) => (
            <div key={f.track_id} className={`px-3 py-1.5 ${i > 0 ? "border-t" : ""}`}>
              <span className="block min-w-0 break-all font-mono text-xs">
                <FileWarning size={12} className="mr-1.5 inline text-muted-foreground" />
                {f.file_path}
              </span>
              <span className="block text-xs text-muted-foreground">missing {f.missing.join(", ")}</span>
            </div>
          ))}
        </Collapsible>
      )}

      {pane === "files" && issues.length > 0 && (
        <Collapsible
          title={`Damaged files (${issues.length})`}
          note="Files the scanner could not read, or whose tag structure silently misreads — fix at the source, then rescan."
          open
          onToggle={() => {}}
        >
          {issues.map((iss, i) => (
            <div key={iss.file_path} className={`px-3 py-1.5 ${i > 0 ? "border-t" : ""}`}>
              <span className="block min-w-0 break-all font-mono text-xs">
                <TriangleAlert size={12} className="mr-1.5 inline text-muted-foreground" />
                {iss.file_path}
              </span>
              <span className="block text-xs text-muted-foreground">{iss.reason}</span>
            </div>
          ))}
        </Collapsible>
      )}

      {/* Duplicate albums (user's ask, 2026-10-03): the same recordings
          twice, by content hash — a copy left behind. A pointer, not an
          action: waverunner never deletes files, and stacking a duplicate
          as a release adds nothing. "Keep both" is the standing answer. */}
      {pane === "files" && duplicates.length > 0 && (
        <Collapsible
          title={`Duplicate albums (${duplicates.length})`}
          note="Albums whose files are the same recordings — every track's content matches, whatever the tags say. waverunner never deletes files: remove one folder at the source, then rescan."
          open
          onToggle={() => {}}
        >
          {duplicates.map((g, gi) => {
            const first = g.albums[0];
            const sameTags = g.albums.every(
              (a) => a.title === first.title && a.credit === first.credit,
            );
            return (
              <div key={g.key} className={`px-3 py-2 ${gi > 0 ? "border-t" : ""}`}>
                <div className="mb-1.5 flex items-center justify-between gap-3">
                  <p className="min-w-0 truncate text-sm font-medium">
                    {first.title}
                    <span className="font-normal text-muted-foreground">
                      {" "}
                      — {g.albums.length} copies, {sameTags ? "identical" : "same files, different tags"}
                    </span>
                  </p>
                  <Button
                    size="sm"
                    variant="outline"
                    className="shrink-0 gap-1.5"
                    disabled={busy}
                    title="Both copies are meant to be here — this card never returns for these files"
                    onClick={() =>
                      run(`dup:${g.key}`, () =>
                        invoke("dismiss_duplicate_albums", { libraryId, key: g.key }),
                      )
                    }
                  >
                    {busyKey === `dup:${g.key}` && <Spinner className="size-3" />}
                    Keep both
                  </Button>
                </div>
                <div className="overflow-hidden rounded-md border">
                  {g.albums.map((a, i) => (
                    <div key={a.id} className={`px-2 py-1.5 ${i > 0 ? "border-t" : ""}`}>
                      <div className="flex min-w-0 items-baseline gap-2 text-sm">
                        {onOpenAlbum ? (
                          <button
                            type="button"
                            className="min-w-0 truncate text-left underline-offset-2 hover:underline"
                            title="Open this album’s page"
                            onClick={() => onOpenAlbum(a.id, a.title, null)}
                          >
                            {a.title}
                          </button>
                        ) : (
                          <span className="min-w-0 truncate">{a.title}</span>
                        )}
                        <span className="shrink-0 text-[11px] text-muted-foreground">
                          {a.credit || "no artist"} · {a.track_count}{" "}
                          {a.track_count === 1 ? "track" : "tracks"}
                        </span>
                      </div>
                      <span className="block min-w-0 break-all font-mono text-xs text-muted-foreground">
                        {a.folder_path}
                      </span>
                    </div>
                  ))}
                </div>
              </div>
            );
          })}
        </Collapsible>
      )}


      {/* Applied-changes log — an action per row, newest first, collapsed to a
          recent window. The label carries the album; the kinds line says what
          the action touched, so Undo's scope is visible before clicking. */}
      {pane === "history" && (review?.changes.length ?? 0) > 0 && (
        <section>
          <div className="mb-2 flex items-center gap-2">
            <h3 className="text-xs font-semibold uppercase tracking-wide text-muted-foreground">
              History ({review!.changes.length})
            </h3>
            {review!.changes.some((c) => c.undone) && (
              <button
                onClick={() => setHideUndone((v) => !v)}
                className="ml-auto text-xs text-muted-foreground hover:text-foreground"
              >
                {hideUndone ? "Show undone" : "Hide undone"}
              </button>
            )}
          </div>
          <div className="overflow-hidden rounded-md border">
            {visibleChanges.slice(0, changeLimit).map((c, i) => (
              <div
                key={c.id}
                className={`flex items-baseline gap-3 px-3 py-1.5 ${i > 0 ? "border-t" : ""} ${
                  c.undone ? "opacity-45" : ""
                }`}
              >
                <span className="w-16 shrink-0 text-[11px] tabular-nums text-muted-foreground">
                  {c.created_at.slice(5, 10)}
                </span>
                <span className="min-w-0 flex-1">
                  <span className="block truncate text-sm">{c.label}</span>
                  <span className="block truncate text-[11px] text-muted-foreground">
                    {KIND_LABELS(c.kinds)}
                    {c.change_count > 1 ? ` · ${c.change_count} changes` : ""}
                  </span>
                </span>
                {c.undone ? (
                  <span className="shrink-0 text-[11px] text-muted-foreground">undone</span>
                ) : (
                  <Button
                    size="sm"
                    variant="ghost"
                    className="h-6 shrink-0 gap-1 px-2 text-xs text-muted-foreground"
                    disabled={busy}
                    onClick={() => undo(c.id)}
                  >
                    {busyKey === `undo:${c.id}` ? <Spinner className="size-3" /> : <Undo2 size={12} />}
                    Undo
                  </Button>
                )}
              </div>
            ))}
            {visibleChanges.length > changeLimit && (
              <button
                onClick={() => setChangeLimit((n) => n + 50)}
                className="w-full border-t px-3 py-1.5 text-xs text-muted-foreground hover:text-foreground"
              >
                Show more of {visibleChanges.length}
              </button>
            )}
          </div>
        </section>
      )}

      {pane === "gaps" && (review?.gaps.length ?? 0) === 0 && (
        <p className="py-8 text-center text-sm text-muted-foreground">
          Every matched album's track list agrees with its release.
        </p>
      )}
      {pane === "files" && fallbacks.length === 0 && issues.length === 0 && duplicates.length === 0 && (
        <p className="py-8 text-center text-sm text-muted-foreground">
          Every file read cleanly and carried the tags it needed.
        </p>
      )}
      {pane === "history" && (review?.changes.length ?? 0) === 0 && (
        <p className="py-8 text-center text-sm text-muted-foreground">
          Nothing has been applied yet.
        </p>
      )}

      </>
      )}

      {/* Both stay MOUNTED while closed (open=false) so the shell can play
          their exit; the targets are read at confirm time. */}
      <SplitArtistDialog
        artistId={splitArtist?.artist_id ?? null}
        libraryId={libraryId}
        artistName={splitArtist?.title ?? ""}
        open={splitArtist !== null}
        queue={queueForArtist(splitArtist?.artist_id ?? null)}
        onOpenChange={(o) => {
          if (!o) {
            setSplitArtist(null);
            // An applied split reshapes the lists — refetch.
            refresh();
          }
        }}
      />
      <SplitArtistDialog
        artistId={mergeSplit?.survivorId ?? null}
        libraryId={libraryId}
        artistName={
          mergeSplit
            ? (mergeSplit.cluster.members.find((m) => m.artist_id === mergeSplit.survivorId)?.name ?? "")
            : ""
        }
        open={mergeSplit !== null}
        queue={queueForArtist(mergeSplit?.survivorId ?? null)}
        beforeSplit={
          mergeSplit ? () => runClusterMerge(mergeSplit.cluster, mergeSplit.survivorId) : undefined
        }
        onOpenChange={(o) => {
          if (!o) {
            setMergeSplit(null);
            // Confirmed: a merge and a split happened; cancelled: nothing
            // did. Refetch either way — cheap, and always right.
            refresh();
            onChanged?.();
          }
        }}
      />
      {clusterMatch && (
          <ClusterMatchDialog
            libraryId={libraryId}
            cluster={clusterMatch.cluster}
            survivorId={clusterMatch.survivorId}
            onOpenChange={(o) => !o && setClusterMatch(null)}
            onDone={() => {
              refresh();
              onChanged?.();
            }}
          />
        )}
      {identitySource && identitySource.mode === "same" && (
          <LinkArtistDialog
            libraryId={libraryId}
            sourceName={identitySource.name}
            sourceArtistId={identitySource.artistId}
            suggested={identitySource.suggested}
            onOpenChange={(o) => !o && setIdentitySource(null)}
            onDone={() => {
              refresh();
              onChanged?.();
            }}
            queue={queueForArtist(identitySource.artistId)}
          />
        )}
      {/* Persona needs a page of its own; the row buttons that open it only
          exist on artist rows, so the id is always there. */}
      {identitySource && identitySource.mode === "persona" && identitySource.artistId != null && (
          <PersonaDialog
            libraryId={libraryId}
            personaId={identitySource.artistId}
            personaName={identitySource.name}
            onOpenChange={(o) => !o && setIdentitySource(null)}
            onDone={() => {
              refresh();
              onChanged?.();
            }}
          />
        )}
      {matchArtist != null && (
          <MatchDialog
            kind="artist"
            entityId={matchArtist}
            open={matchArtist != null}
            queueApplies
            onOpenChange={(o) => !o && setMatchArtist(null)}
            onChanged={() => {
              refresh();
              onChanged?.();
            }}
          />
        )}
      {matchAlbum != null && (
          <MatchDialog
            kind="album"
            entityId={matchAlbum}
            open={matchAlbum != null}
            queueApplies
            onOpenChange={(o) => !o && setMatchAlbum(null)}
            onChanged={() => {
              refresh();
              onChanged?.();
            }}
          />
        )}
      {/* Combine, step 1: pick the album to fold together with. Step 2 is the
          shared configure dialog (keeper + mode), same as the grid's flow. */}
      <Dialog
        open={combinePartnerFor !== null}
        onOpenChange={(o) => !o && setCombinePartnerFor(null)}
      >
        {/* STATIC height (modal rule): the album list scrolls in the body. */}
        <DialogContent size="md" height="30rem">
          <DialogHeader>
            <DialogTitle>Combine “{combinePartnerFor?.title}” with…</DialogTitle>
          </DialogHeader>
          <Input
            autoFocus
            value={partnerFilter}
            onChange={(e) => setPartnerFilter(e.target.value)}
            className="h-8 shrink-0 text-sm"
            placeholder="Filter albums…"
          />
          <DialogBody className="-mx-1 px-1 pb-1">
          <div className="rounded-md border">
            {albums
              .filter(
                (a) =>
                  a.album_id !== combinePartnerFor?.album_id &&
                  (partnerFilter.trim() === "" ||
                    `${a.title} ${a.artist_title ?? ""}`
                      .toLowerCase()
                      .includes(partnerFilter.trim().toLowerCase())),
              )
              .slice(0, 50)
              .map((a, i) => (
                <button
                  key={a.album_id}
                  className={`flex w-full items-baseline gap-2 px-3 py-1.5 text-left text-sm hover:bg-accent/50 ${
                    i > 0 ? "border-t" : ""
                  }`}
                  onClick={() => {
                    const from = combinePartnerFor;
                    if (!from) return;
                    // The picker STAYS open underneath: the configure dialog
                    // opens as its child, which is the shell's change-over
                    // (fade out → resize → fade in). Closing the picker here
                    // made the shell play a close, then a fresh open. Cancel
                    // in the child morphs back to this list; confirm closes
                    // both (below); X / Escape clear the stack.
                    setCombineSelect({
                      libraryId,
                      picked: [
                        { id: from.album_id, title: from.title },
                        { id: a.album_id, title: a.title },
                      ],
                      keeperId: from.album_id,
                      mode: "merge",
                      busy: false,
                      configuring: true,
                    });
                  }}
                >
                  <span className="min-w-0 truncate">{a.title}</span>
                  {a.artist_title && (
                    <span className="min-w-0 shrink-0 truncate text-xs text-muted-foreground">
                      {a.artist_title}
                    </span>
                  )}
                </button>
              ))}
          </div>
          </DialogBody>
        </DialogContent>
      </Dialog>
      <CombineSelectedDialog
          selection={combineSelect ?? emptyCombineSelection}
          onKeeper={(id) => setCombineSelect((s) => (s ? { ...s, keeperId: id } : s))}
          onMode={(m) => setCombineSelect((s) => (s ? { ...s, mode: m } : s))}
          onOpenChange={(o) => {
            if (!o) setCombineSelect(null);
          }}
          onConfirm={async (targetReleaseFolder, title, discs, albumArtist, discStarts) => {
            const sel = combineSelect;
            if (!sel || sel.keeperId == null) return;
            setCombineSelect((s) => (s ? { ...s, busy: true } : s));
            // The picker beneath has done its job: it leaves NOW, under the
            // configure dialog (no visible change), so the close that ends
            // the job below is the last one and gets the shell's exit — two
            // dialogs closing in one update would race for it.
            setCombinePartnerFor(null);
            try {
              // Queued, like the Albums page's combine (user's call,
              // 2026-10-19): the title write and the combine run as one
              // job behind the sidebar line; the landing refreshes the app.
              await invoke("enqueue_combine_job", {
                libraryId,
                sourceIds: sel.picked.filter((p) => p.id !== sel.keeperId).map((p) => p.id),
                targetId: sel.keeperId,
                mode: sel.mode,
                targetReleaseFolder,
                albumArtist,
                discNames: discs.map((d) => ({ disc_no: d.discNo, title: d.title })),
                discBySource: sel.mode === "merge" && discStarts.length > 0 ? discStarts : null,
                trackSlots: null,
                title,
                label:
                  sel.mode === "merge"
                    ? `Combining ${sel.picked.length} albums into one track list`
                    : `Combining ${sel.picked.length} albums as separate releases`,
                matching: null,
              });
              setCombineSelect(null);
            } catch (e) {
              toast.error(String(e));
              setCombineSelect((s) => (s ? { ...s, busy: false } : s));
            }
          }}
        />
      </div>
      {/* THE FOOTER (user's call, 2026-09-26): every work banner lives under
          the pane, so the top reserves nothing. Top to bottom — the apply
          queue (work already ordered, landing), the matching pass (what the
          next pass will do, or the running pass). Each list caps at four
          rows and scrolls; the pane above takes whatever height is left. */}
      {/* Decisions applying in the background. Neutral tone; the running
          item spins, the waiting ones can still be pulled back. */}
      {(queuedForLib.length > 0 || settledForLib.length > 0 || settling) && (
        <div className="shrink-0 border-t bg-muted/30 px-4 py-3">
          <div className="flex items-center gap-3">
            <Spinner className="size-3.5 shrink-0 text-muted-foreground" />
            <p className="min-w-0 flex-1 text-sm">
              {queuedForLib.length > 0
                ? `Applying ${queuedForLib.length} ${queuedForLib.length === 1 ? "match" : "matches"}…`
                : "Refreshing the page…"}
            </p>
          </div>
          <ul className="-mr-4 mt-1 max-h-[70px] space-y-0.5 overflow-y-auto pl-[26px] pr-72">
            {queuedForLib.map((q) => (
              <li
                key={q.id}
                className="flex min-w-0 items-baseline gap-1.5 text-xs text-muted-foreground"
              >
                <span className="shrink-0">•</span>
                <span className="min-w-0 truncate">{q.label}</span>
                {q.id === applyQueue.runningId ? (
                  <span className="shrink-0 italic">applying…</span>
                ) : (
                  <button
                    onClick={() => cancelApply(q.id)}
                    className="shrink-0 underline underline-offset-2 hover:text-foreground disabled:pointer-events-none disabled:opacity-50"
                  >
                    Cancel
                  </button>
                )}
              </li>
            ))}
          </ul>
        </div>
      )}
      {/* A running pass takes the pass banner's slot: it's consuming that
          queue, so the queue box would only repeat the question. */}
      {onlineEnabled && running && (
        <MatchRunStrip libraryId={libraryId} className="shrink-0 border-t" />
      )}
      {/* Everything the next matching pass will do, in one place: albums and
          artists MusicBrainz has never been asked about (the old post-scan
          question's numbers) and the queue — matches to cash in, re-checks.
          No question, no "not now": while there's work, this shows, and a
          pass is what clears it. "Unmatch" per queue line rather than
          "Undo": undoing means forgetting the match. */}
      {onlineEnabled && !running && passWorkCount > 0 && (
        // Two rows: a header row (icon, title, the fixed controls — they
        // never scroll), then the list under it at FULL width, so its
        // scrollbar sits on the banner's right edge.
        <div className="shrink-0 border-t bg-primary/5 px-4 py-3">
          <div className="flex items-center gap-3">
            {/* Pinned to the title line (3px = centred on a 20px text-sm
                line) so a subtitle underneath doesn't pull it down. */}
            <RefreshCw size={14} className="mt-[3px] shrink-0 self-start text-primary" />
            <div className="min-w-0 flex-1">
              <p className="text-sm">{passItemsLabel(passWorkCount)}</p>
              {/* Unprinted tracks and no pass queued behind the job (their
                  call, 2026-10-20): the banner's subtitle, in the accent,
                  flush under the title — never a bullet. Running or stopped
                  alike; hidden once the pass is queued. */}
              {(fingerprintJob || fingerprintLeft > 0) && !passQueued && (
                <p className="flex items-center gap-1.5 text-xs text-primary">
                  <TriangleAlert size={12} className="shrink-0" />
                  <span className="min-w-0 truncate">
                    {fingerprintJob
                      ? "Fingerprinting is still running — it's highly advised to let it finish first."
                      : "Some tracks aren't fingerprinted yet — it's highly advised to run fingerprinting first."}
                  </span>
                </p>
              )}
            </div>
            {/* Estimate + button, centred on each other — or the queued
                line while a pass waits on the fingerprint job. */}
            {passQueued ? (
              renderPassQueued()
            ) : (
              <div className="flex shrink-0 items-center gap-3">
                {/* MusicBrainz allows ~1 request per second — the estimate is
                    requests, not work: ~3 per album, ~1.5 per artist. */}
                <span className="text-[11px] text-muted-foreground">
                  about {passEstimateMinutes} {passEstimateMinutes === 1 ? "minute" : "minutes"}
                </span>
                <Button
                  size="sm"
                  variant="outline"
                  className="shrink-0 gap-1.5"
                  disabled={busy || running}
                  onClick={rerunMatching}
                >
                  <RefreshCw size={13} />
                  {running ? "Pass running…" : "Run pass now"}
                </Button>
              </div>
            )}
          </div>
          {/* Four rows, then it scrolls. The right padding is the SAME in
              every footer list — one cutoff line, set to clear this
              banner's estimate + button with room to spare — so a long row
              never runs under the controls above it. Twice the gap when
              the subtitle is showing, so the list reads as its own block. */}
          <ul
            className={`-mr-4 max-h-[70px] space-y-0.5 overflow-y-auto pl-[26px] pr-72 ${
              (fingerprintJob || fingerprintLeft > 0) && !passQueued ? "mt-2" : "mt-1"
            }`}
          >
            {uncheckedAlbums > 0 && (
              <li className="flex min-w-0 items-baseline gap-1.5 text-xs text-muted-foreground">
                <span className="shrink-0">•</span>
                <span className="min-w-0 truncate">
                  Check {uncheckedAlbums} {uncheckedAlbums === 1 ? "album" : "albums"} MusicBrainz hasn't been
                  asked about yet
                </span>
              </li>
            )}
            {uncheckedArtists > 0 && (
              <li className="flex min-w-0 items-baseline gap-1.5 text-xs text-muted-foreground">
                <span className="shrink-0">•</span>
                <span className="min-w-0 truncate">
                  Look up {uncheckedArtists} {uncheckedArtists === 1 ? "artist" : "artists"} without a
                  MusicBrainz id
                </span>
              </li>
            )}
            {/* Fingerprints (their call, 2026-10-20): albums whose prints
                have answered since the pass last heard them are re-examined
                — a bucket of their own. Albums the running job hasn't
                finished are said too: a pass now leaves them for the next. */}
            {fingerprintAlbums > 0 && (
              <li className="flex min-w-0 items-baseline gap-1.5 text-xs text-muted-foreground">
                <span className="shrink-0">•</span>
                <span className="min-w-0 truncate">
                  Re-check {fingerprintAlbums} {fingerprintAlbums === 1 ? "album" : "albums"} whose
                  fingerprints have come back
                </span>
              </li>
            )}
            {/* Requests that failed on their last try — said, listed, and
                retried by the next pass (user's call, 2026-09-27: loud, but
                never retried on their own). One bucket line, then each item
                by name; the error rides the tooltip. */}
            {passFailures.length > 0 && (
              <li className="flex min-w-0 items-baseline gap-1.5 text-xs text-muted-foreground">
                <span className="shrink-0">•</span>
                <span className="min-w-0 truncate">
                  Retry {passFailures.length} {passFailures.length === 1 ? "request" : "requests"} that
                  failed last time — MusicBrainz was unavailable
                </span>
              </li>
            )}
            {passFailures.map((f) => (
              <li
                key={`${f.kind}:${f.target}`}
                className="flex min-w-0 items-baseline gap-1.5 pl-4 text-xs text-muted-foreground"
                title={f.error}
              >
                <span className="shrink-0">·</span>
                <span className="min-w-0 truncate">
                  {f.label}
                  {f.attempts > 1 ? ` — failed ${f.attempts} passes in a row` : ""}
                </span>
              </li>
            ))}
            {pendingPass.map((p) => (
              <li
                key={p.id}
                className="flex min-w-0 items-baseline gap-1.5 text-xs text-muted-foreground"
              >
                <span className="shrink-0">•</span>
                <span className="min-w-0 truncate">{p.label}</span>
                {/* Album-match rows (bare album-id targets) offer Unmatch.
                    Re-check rows queued by ONE merge/link carry that change's
                    History batch and undo it right here (the undo clears the
                    row); rows from several changes, or older rows without
                    the link, point at History instead of guessing. */}
                {/^\d+$/.test(p.target) ? (
                  <button
                    onClick={() =>
                      run(`passunmatch:${p.id}`, () =>
                        invoke("mb_unmatch_entity", {
                          kind: "album",
                          entityId: parseInt(p.target, 10),
                        }),
                      )
                    }
                    disabled={busy}
                    className="shrink-0 underline underline-offset-2 hover:text-foreground disabled:pointer-events-none disabled:opacity-50"
                  >
                    {busyKey === `passunmatch:${p.id}` ? <Spinner className="size-3" /> : "Unmatch"}
                  </button>
                ) : p.batch_id != null ? (
                  <button
                    onClick={() => undo(p.batch_id as number)}
                    disabled={busy}
                    className="shrink-0 underline underline-offset-2 hover:text-foreground disabled:pointer-events-none disabled:opacity-50"
                  >
                    {busyKey === `undo:${p.batch_id}` ? <Spinner className="size-3" /> : "Undo"}
                  </button>
                ) : (
                  <button
                    onClick={() => goTo("history")}
                    // Navigation, not a decision: open during a pass too.
                    disabled={busyKey !== null}
                    className="shrink-0 underline underline-offset-2 hover:text-foreground disabled:pointer-events-none disabled:opacity-50"
                  >
                    see History
                  </button>
                )}
              </li>
            ))}
          </ul>
        </div>
      )}
      {/* Nothing queued, no pass running: the way to run a pass anyway
          (user's call, 2026-09-27). A pass with an empty queue still does
          work — every phase finds its own (band members, credit harvest,
          dates, retries of what failed last time) — and this is the only
          place to start one once step 0 has retired. Same frame as the
          queue banner with one row, and the queue banner takes its place
          the moment anything is queued. */}
      {onlineEnabled && !running && passWorkCount === 0 && (
        <div className="shrink-0 border-t bg-muted/30 px-4 py-3">
          <div className="flex items-center gap-3">
            <RefreshCw size={14} className="shrink-0 text-muted-foreground" />
            <p className="min-w-0 flex-1 text-sm">Nothing is queued for the next matching pass</p>
            {passQueued ? (
              renderPassQueued()
            ) : (
              <Button
                size="sm"
                variant="outline"
                className="shrink-0 gap-1.5"
                disabled={busy || running}
                onClick={rerunMatching}
              >
                <RefreshCw size={13} />
                Run pass now
              </Button>
            )}
          </div>
          <ul className="-mr-4 mt-1 max-h-[70px] space-y-0.5 overflow-y-auto pl-[26px] pr-72">
            <li className="flex min-w-0 items-baseline gap-1.5 text-xs text-muted-foreground">
              <span className="shrink-0">•</span>
              <span className="min-w-0 truncate">
                You can still run one — it picks up anything new on MusicBrainz and re-tries
                whatever failed last time
              </span>
            </li>
          </ul>
        </div>
      )}
    </div>
    </div>
  );
}

/** A one-shot landing target for the center; `nonce` makes repeats fire. */
export interface CenterFocus {
  pane: "gaps";
  albumId: number;
  nonce: number;
}

