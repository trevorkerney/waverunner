import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { useDeselectOnBackgroundClick } from "./useTrackSelection";
import { toast } from "@/lib/toast";
import { Play, Disc3, Pencil, ListPlus, ListStart, ListEnd, ListChecks, HardDriveDownload, SquareCheckBig, X } from "lucide-react";
import { RenameDialog } from "../RenameDialog";
import { Spinner } from "../ui/spinner";
import { Skeleton, useSkeletonDelay } from "../ui/skeleton";
import { useHeldAlbums } from "@/lib/backgroundJobs";
import { MusicAlbumDetail, MusicRelease, MusicQueueItem, MusicTrack } from "../../types";
import {
  ContextMenu,
  ContextMenuTrigger,
  ContextMenuContent,
  ContextMenuItem,
} from "../ui/context-menu";
import { TrackEditDialog, AlbumEditDialog } from "./EditDialogs";
import { BulkEditDialog } from "./BulkEditDialog";
import { MatchDialog, MbStatusChip } from "./MatchDialog";
import { NoteBlock } from "../NoteBlock";
import { PlayingIndicator } from "./PlayingIndicator";
import { LoveButton, LoveMenuItem } from "./LoveButton";
import { RevealMenuItem } from "./RevealMenuItem";
import { CodecBadge } from "./CodecBadge";
import { releaseCover, releaseTitle, queueFromRelease, defaultRelease, fmtTrackTime, fmtAlbumRuntime, trackDisplayTitle } from "./musicQueue";
import { CoversDialog, CoversMenuItem } from "../CoversDialog";
import { ReleasePicker, releaseLabel } from "./ReleasePicker";
import { useMbHidden } from "@/lib/mbVisibility";
import { isLiked, releaseWithLikes, useLikedOnly, useLovedVersion } from "@/lib/likedFilter";
import { useTagWriting } from "@/lib/tagWriting";
import { TagWriteDialog, TagWriteScope } from "./TagWriteDialog";
import { MATCH_LOCK_TITLE, useMatchLock } from "@/hooks/libraryRuns";
import { useServerLibrary } from "@/lib/serverLibrary";

/** The header cover: a fixed-width box that holds its final size BEFORE
 *  the image paints, so the title beside it and the tracks below never
 *  move when it lands. The image is decoded off-screen first; until then
 *  the box is square (the common case — a non-square cover adjusts the box
 *  once its size is known, one small move instead of a 320px one), with a
 *  skeleton in it past the usual 500ms. */
function HeaderCover({ src }: { src: string }) {
  const [dims, setDims] = useState<{ src: string; w: number; h: number } | null>(null);
  const ready = dims?.src === src;
  const skeleton = useSkeletonDelay(!ready);
  useEffect(() => {
    let live = true;
    const img = new Image();
    img.src = src;
    img
      .decode()
      .catch(() => {})
      .then(() => {
        if (!live) return;
        // A failed decode still shows the (broken) image at square size
        // rather than a skeleton forever.
        setDims({ src, w: img.naturalWidth || 1, h: img.naturalHeight || 1 });
      });
    return () => {
      live = false;
    };
  }, [src]);
  return (
    <div
      className="w-80 overflow-hidden rounded-[3px] bg-muted shadow-md"
      style={{ aspectRatio: ready ? `${dims!.w} / ${dims!.h}` : "1 / 1" }}
    >
      {ready ? (
        <img src={src} alt="" className="block h-full w-full" draggable={false} />
      ) : skeleton ? (
        <Skeleton className="h-full w-full rounded-[3px]" />
      ) : null}
    </div>
  );
}

interface AlbumDetailPageProps {
  entryId: number;
  getFullCoverUrl: (filePath: string) => string;
  onNavigateToArtist: (artistId: number, artistTitle: string) => void;
  onPlayQueue: (items: MusicQueueItem[], startIndex: number) => void;
  /** Track id currently in the now-playing bar, for row highlighting. */
  currentTrackId: number | null;
  /** Whether that track is actively playing — freezes the equalizer when false. */
  playing?: boolean;
  /** One-shot request: scroll a track's row into view and select it (the
   *  now-playing bar's title link), and/or switch the page onto a release
   *  (the metadata center's album links). A fresh nonce re-fires on repeat
   *  clicks. */
  focusRequest?: { trackId?: number; releaseId?: number; nonce: number } | null;
  /** Metadata was edited — the host invalidates its grid caches. */
  onMetadataChanged?: () => void;
  /** Title changed via an edit — the host patches breadcrumbs/nav state. */
  onTitleChanged?: (entryId: number, newTitle: string) => void;
  /** Opens the host's add-to-playlist dialog for a track row. */
  onAddToPlaylist?: (track: { id: number; title: string }) => void;
  /** "Play next" / "Add to queue" context items. */
  onEnqueue?: (items: MusicQueueItem[], mode: "next" | "last") => void;
}

export function AlbumDetailPage({
  entryId,
  getFullCoverUrl,
  onNavigateToArtist,
  onPlayQueue,
  currentTrackId,
  playing,
  focusRequest,
  onMetadataChanged,
  onTitleChanged,
  onAddToPlaylist,
  onEnqueue,
}: AlbumDetailPageProps) {
  const [detail, setDetail] = useState<MusicAlbumDetail | null>(null);
  // A queued combine holds this album (user's call, 2026-10-19): a banner,
  // and the page beneath it goes inert until the job lands. The backend
  // refuses its edits meanwhile too, so this is the courtesy, not the lock.
  const isHeld = useHeldAlbums().has(entryId);
  // Per-library "hide MusicBrainz outside the center" (center map toggle).
  const mbHidden = useMbHidden(detail?.library_id);
  // A server library is browse-and-play: no edit or cover tools. ("Add to
  // playlist" comes as a prop only where the library has playlists.)
  const server = useServerLibrary();
  // A pass on this library holds the page's own writes (re-check, disc
  // names); the dialogs it opens lock themselves.
  const locked = useMatchLock(detail?.library_id);
  // Per-library tag-writing opt-in: the Write-to-files actions exist only when on.
  const tagWriting = useTagWriting(detail?.library_id);
  const [writeScope, setWriteScope] = useState<TagWriteScope | null>(null);
  const [loading, setLoading] = useState(true);
  const [releaseId, setReleaseId] = useState<number | null>(null);
  // Single click selects a row; double click (or the hover play button)
  // plays. Ctrl/Cmd-click toggles rows into a multi-selection and
  // Shift-click extends it from the anchor (the last plain click) — the
  // bulk editor works on the selection.
  const [selectedTrackId, setSelectedTrackId] = useState<number | null>(null);
  const [selectedIds, setSelectedIds] = useState<Set<number>>(() => new Set());
  // Document-level so "background" includes the page space BELOW a short
  // track list — a container-scoped handler ends where the content does.
  useDeselectOnBackgroundClick(
    useCallback(() => {
      setSelectedTrackId(null);
      setSelectedIds(new Set());
    }, []),
  );
  const [editTrackId, setEditTrackId] = useState<number | null>(null);
  const [bulkOpen, setBulkOpen] = useState(false);
  const [editAlbumOpen, setEditAlbumOpen] = useState(false);
  const [reloadKey, setReloadKey] = useState(0);
  // A MusicBrainz track-list check is in flight (one network round trip).
  const [checking, setChecking] = useState(false);
  // MusicBrainz matching: which entity the dialog is on, and a nonce that
  // makes the status chips refetch after a match/unmatch.
  const [matchOpen, setMatchOpen] = useState(false);
  const [mbKey, setMbKey] = useState(0);
  // Release whose label is being renamed in the versions menu.
  const [renameRelease, setRenameRelease] = useState<MusicRelease | null>(null);
  /** Disc being named via the header pencil (multi-disc sets). */
  const [renameDisc, setRenameDisc] = useState<number | null>(null);
  /** The unified covers menu, scoped to the ACTIVE release. */
  const [coversOpen, setCoversOpen] = useState(false);

  // Navigations clear the page (spinner); edit-triggered refetches are silent
  // and keep the selected release when it still exists.
  const lastEntryRef = useRef(entryId);
  // Last loaded title, so a silent post-edit refetch can tell the host about
  // a rename (breadcrumb label) without firing on ordinary navigations.
  const lastTitleRef = useRef<string | null>(null);
  useEffect(() => {
    let cancelled = false;
    const navigated = lastEntryRef.current !== entryId;
    lastEntryRef.current = entryId;
    if (navigated) {
      setLoading(true);
      setDetail(null);
      setReleaseId(null);
      setSelectedTrackId(null);
      setSelectedIds(new Set());
      lastTitleRef.current = null;
    }
    invoke<MusicAlbumDetail>("get_album_detail", { entryId })
      .then((d) => {
        if (cancelled) return;
        if (!navigated && lastTitleRef.current !== null && lastTitleRef.current !== d.title) {
          onTitleChanged?.(entryId, d.title);
        }
        lastTitleRef.current = d.title;
        setDetail(d);
        setReleaseId((prev) =>
          !navigated && prev != null && d.releases.some((r) => r.id === prev)
            ? prev
            : defaultRelease(d)?.id ?? null,
        );
      })
      .catch((e) => console.error("Failed to load album:", e))
      .finally(() => {
        if (!cancelled) setLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [entryId, reloadKey]);

  const handleSaved = () => {
    setReloadKey((k) => k + 1);
    onMetadataChanged?.();
    // A track or album edit is a library change like a scan landing: the
    // shape hints were recomputed behind it (every edit's scoped rescan
    // ends with a refresh), and the surfaces showing them — the Suggested
    // combines dialog, the card pills — reload on this signal, as the
    // Tracks page and the pass queue already do (their find, 2026-10-20).
    window.dispatchEvent(new Event("waverunner:library-rescanned"));
  };

  // A metadata-center apply/undo (or rescan) landed while this page is open —
  // silently refetch so the credit line, title, and covers update in place.
  // Scrobbles too: a play count ticking over shouldn't need a manual reload.
  useEffect(() => {
    const onRescanned = () => {
      setReloadKey((k) => k + 1);
      // The MB chip fetches its own status and keys off mbKey — without this
      // it keeps showing the state from before a metadata-center match/undo
      // until you navigate away and back.
      setMbKey((k) => k + 1);
    };
    window.addEventListener("waverunner:library-rescanned", onRescanned);
    window.addEventListener("waverunner:track-scrobbled", onRescanned);
    return () => {
      window.removeEventListener("waverunner:library-rescanned", onRescanned);
      window.removeEventListener("waverunner:track-scrobbled", onRescanned);
    };
  }, []);


  // Consume the focus request once per nonce: select the row and scroll it to
  // the viewport center. Waits for detail so the rows exist to scroll to.
  const focusConsumedRef = useRef(0);
  useEffect(() => {
    if (!focusRequest || !detail || focusConsumedRef.current === focusRequest.nonce) return;
    focusConsumedRef.current = focusRequest.nonce;
    // A release the page still holds — switch onto it (the versions menu
    // does the same thing by hand).
    if (focusRequest.releaseId != null && detail.releases.some((r) => r.id === focusRequest.releaseId)) {
      setReleaseId(focusRequest.releaseId);
    }
    if (focusRequest.trackId != null) {
      const trackId = focusRequest.trackId;
      setSelectedTrackId(trackId);
      setSelectedIds(new Set([trackId]));
      requestAnimationFrame(() => {
        document
          .querySelector(`[data-music-track-id="${trackId}"]`)
          ?.scrollIntoView({ block: "center", behavior: "smooth" });
      });
    }
  }, [focusRequest, detail]);

  const fullRelease = useMemo(
    () => detail?.releases.find((r) => r.id === releaseId) ?? null,
    [detail, releaseId]
  );
  // Under the library's liked-only filter (its heart in the sidebar) the
  // release IS its hearted tracks: what the page lists, adds up and plays.
  const { likedOnly } = useLikedOnly(detail?.library_id);
  const hearts = useLovedVersion(likedOnly);
  const release = useMemo(
    () =>
      likedOnly && fullRelease
        ? { ...fullRelease, tracks: fullRelease.tracks.filter(isLiked) }
        : fullRelease,
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [likedOnly, fullRelease, hearts],
  );
  // Arriving under it (or switching it on here): a version with a hearted
  // track, when the one on show has none. Picking another by hand stands.
  useLayoutEffect(() => {
    if (!likedOnly || !detail) return;
    setReleaseId(
      (prev) => releaseWithLikes(detail, detail.releases.find((r) => r.id === prev) ?? null)?.id ?? prev,
    );
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [likedOnly, detail?.id]);

  const discs = useMemo(() => {
    if (!release) return [];
    const byDisc = new Map<number, MusicTrack[]>();
    for (const t of release.tracks) {
      const d = t.disc_number ?? 1;
      if (!byDisc.has(d)) byDisc.set(d, []);
      byDisc.get(d)!.push(t);
    }
    return [...byDisc.entries()].sort((a, b) => a[0] - b[0]);
  }, [release]);
  // The rows in the order the page lists them — Shift ranges and the bulk
  // editor's renumbering both follow it.
  const orderedIds = useMemo(() => discs.flatMap(([, tracks]) => tracks.map((t) => t.id)), [discs]);
  const selectedInOrder = useMemo(
    () => orderedIds.filter((id) => selectedIds.has(id)),
    [orderedIds, selectedIds],
  );
  // The bulk editor edits the tracks it was OPENED on — its own copy of the
  // selection, so nothing that clears the page's selection meanwhile can
  // empty the dialog under the person (a click on its own labels did,
  // 2026-10-20).
  const [bulkIds, setBulkIds] = useState<number[]>([]);
  const openBulk = () => {
    setBulkIds(selectedInOrder);
    setBulkOpen(true);
  };

  /** Row click: plain selects just this row; Ctrl/Cmd toggles it; Shift
   *  selects the run from the anchor to it. */
  const clickRow = (e: React.MouseEvent, id: number) => {
    if (e.shiftKey && selectedTrackId != null && orderedIds.includes(selectedTrackId)) {
      const a = orderedIds.indexOf(selectedTrackId);
      const b = orderedIds.indexOf(id);
      const [lo, hi] = a < b ? [a, b] : [b, a];
      setSelectedIds((s) => {
        const next = e.ctrlKey || e.metaKey ? new Set(s) : new Set<number>();
        for (const x of orderedIds.slice(lo, hi + 1)) next.add(x);
        return next;
      });
      return;
    }
    if (e.ctrlKey || e.metaKey) {
      setSelectedIds((s) => {
        const next = new Set(s);
        if (next.has(id)) next.delete(id);
        else next.add(id);
        return next;
      });
      setSelectedTrackId(id);
      return;
    }
    setSelectedTrackId(id);
    setSelectedIds(new Set([id]));
  };
  /** Right-click: a row outside the selection becomes the selection; one
   *  inside keeps it (the menu then acts on all of them). */
  const contextRow = (id: number) => {
    if (!selectedIds.has(id)) {
      setSelectedTrackId(id);
      setSelectedIds(new Set([id]));
    }
  };

  if (loading || !detail) {
    return (
      <div className="absolute inset-0 flex items-center justify-center text-muted-foreground">
        <Spinner className="size-6" />
      </div>
    );
  }

  // Everything a release owns swaps with the picker: cover, title, year,
  // tracks, time. Album-level values are the fallback.
  const cover = releaseCover(detail, release);
  const totalSecs = release?.tracks.reduce((acc, t) => acc + (t.runtime_secs ?? 0), 0) ?? 0;
  const playFrom = (index: number) => {
    if (!release) return;
    onPlayQueue(queueFromRelease(detail, release), index);
  };
  return (
    // Held: everything but the banner (the first child) dims and ignores
    // the pointer — one wrapper, no restructuring of the page below.
    <div
      className={`px-6 pb-8 ${
        isHeld ? "[&>*:not(:first-child)]:pointer-events-none [&>*:not(:first-child)]:opacity-50" : ""
      }`}
    >
      {isHeld && (
        <div className="mt-4 flex items-center gap-2 rounded-md border border-primary/25 bg-primary/5 px-3 py-1.5 text-xs">
          <Spinner className="size-3" />
          This album is being combined. The page updates when the job lands; edits wait until then.
        </div>
      )}
      {/* Header */}
      <div className="flex items-end gap-5 py-6">
        {/* Right-click the art: the covers menu for the ACTIVE release. */}
        <ContextMenu>
          <ContextMenuTrigger render={<div className="shrink-0" />}>
            {cover ? (
              <HeaderCover src={getFullCoverUrl(cover)} />
            ) : (
              <div className="flex h-80 w-80 items-center justify-center rounded-[3px] bg-muted text-muted-foreground">
                <Disc3 size={56} />
              </div>
            )}
          </ContextMenuTrigger>
          {/* Covers is this menu's only item — no item, no menu. */}
          {!server && (
            <ContextMenuContent>
              <CoversMenuItem onOpen={() => setCoversOpen(true)} />
            </ContextMenuContent>
          )}
        </ContextMenu>
        {/* flex-1: the column runs to the page's right edge, so the note
            below can too (the title's hover buttons still trail the title —
            they follow its text, not the column's edge). */}
        <div className="min-w-0 flex-1 pb-1">
          <p className="text-xs font-semibold uppercase tracking-wide text-muted-foreground">
            {detail.album_type || "album"}
          </p>
          {/* Long titles wrap up to three lines before the ellipsis; the
              hover actions sit on the first line (items-start + a top nudge
              that centers a 24px button on the 40px line box). */}
          <h1 className="group/title flex min-w-0 items-start gap-2 font-heading text-4xl font-bold">
            <span className="line-clamp-3 break-words">{releaseTitle(detail, release)}</span>
            {!server && (
              <button
                onClick={() => setEditAlbumOpen(true)}
                className="mt-2 shrink-0 rounded p-1 text-muted-foreground opacity-0 transition-opacity hover:text-foreground group-hover/title:opacity-100"
                title="Edit album metadata"
              >
                <Pencil size={16} />
              </button>
            )}
            {/* Re-compare this album's tracks against the release it matched.
                A track whose title disagrees with MusicBrainz never received
                MB's credits — this is how that surfaces (and how it clears
                once the tags are fixed and rescanned). */}
            {detail.mb_matched && !detail.is_sound && !mbHidden && (
              <button
                onClick={async () => {
                  setChecking(true);
                  try {
                    const g = await invoke<{ ours: number; mb: number }>("mb_recheck_album", {
                      albumId: detail.id,
                    });
                    setMbKey((k) => k + 1);
                    const parts = [
                      g.ours > 0 && `${g.ours} of your tracks unmatched`,
                      g.mb > 0 && `${g.mb} on the release missing here`,
                    ].filter(Boolean);
                    toast[parts.length === 0 ? "success" : "warning"](
                      parts.length === 0
                        ? "Every track lines up with MusicBrainz."
                        : `${parts.join(" · ")} — see the metadata center.`,
                    );
                  } catch (e) {
                    toast.error(String(e));
                  } finally {
                    setChecking(false);
                  }
                }}
                disabled={checking || locked}
                className="mt-2 shrink-0 rounded p-1 text-muted-foreground opacity-0 transition-opacity hover:text-foreground group-hover/title:opacity-100 disabled:opacity-40"
                title="Check track list against MusicBrainz"
              >
                {checking ? <Spinner className="size-4" /> : <ListChecks size={16} />}
              </button>
            )}
            {tagWriting && !detail.is_sound && (
              <button
                onClick={() => setWriteScope({ kind: "album", id: detail.id })}
                className="mt-2 shrink-0 rounded p-1 text-muted-foreground opacity-0 transition-opacity hover:text-foreground group-hover/title:opacity-100"
                title="Write tags to files"
              >
                <HardDriveDownload size={16} />
              </button>
            )}
          </h1>
          <p className="mt-1 truncate text-sm text-muted-foreground">
            {/* Multi-artist albums show the full credit, each name linking to
                its artist page; single-artist albums keep the lone owner. */}
            {detail.artist_credits.length >= 2 ? (
              detail.artist_credits.map((c, i) => (
                <span key={`${c.name}-${i}`}>
                  {i > 0 && " · "}
                  {c.artist_id != null ? (
                    <button
                      className="font-medium text-foreground hover:underline"
                      onClick={() => onNavigateToArtist(c.artist_id!, c.name)}
                    >
                      {c.name}
                    </button>
                  ) : (
                    <span className="font-medium text-foreground">{c.name}</span>
                  )}
                </span>
              ))
            ) : detail.artist_id != null && detail.artist_title != null ? (
              <button
                className="font-medium text-foreground hover:underline"
                onClick={() => onNavigateToArtist(detail.artist_id!, detail.artist_title!)}
              >
                {detail.artist_title}
              </button>
            ) : null}
            {(() => {
              const hasArtist =
                detail.artist_credits.length >= 2 ||
                (detail.artist_id != null && detail.artist_title != null);
              const parts = [
                release?.year ?? detail.year,
                release
                  ? likedOnly
                    ? `${release.tracks.length} of ${fullRelease!.tracks.length} tracks`
                    : `${release.tracks.length} tracks`
                  : null,
                fmtAlbumRuntime(totalSecs) || null,
              ].filter(Boolean);
              // No leading separator on artist-less albums.
              return hasArtist
                ? parts.map((part) => ` · ${part}`).join("")
                : parts.join(" · ");
            })()}
          </p>
          {detail.genres.length > 0 && (
            <p className="mt-0.5 truncate text-xs text-muted-foreground">{detail.genres.join(", ")}</p>
          )}
          {!detail.is_sound && !mbHidden && (
            <div className="mt-1.5">
              <MbStatusChip
                kind="album"
                entityId={detail.id}
                reloadKey={mbKey}
                releaseId={releaseId}
                onClick={() => setMatchOpen(true)}
              />
            </div>
          )}
          <div className="mt-3 flex items-center gap-2.5">
            <button
              onClick={() => playFrom(0)}
              disabled={!release || release.tracks.length === 0}
              className="flex items-center gap-2 rounded-full bg-foreground px-5 py-2 text-sm font-medium text-background hover:opacity-90 disabled:opacity-40"
            >
              <Play size={15} className="translate-x-px" />
              Play
            </button>
            {release && releaseId != null && (
              <ReleasePicker
                detail={detail}
                releaseId={releaseId}
                onPick={setReleaseId}
                getFullCoverUrl={getFullCoverUrl}
                onRename={setRenameRelease}
                onChanged={() => setReloadKey((k) => k + 1)}
                mbHidden={mbHidden}
              />
            )}
          </div>
          {/* The user's own notes, display only (user's call, 2026-09-27:
              nothing here on an album without one): the album's, edited in
              Edit album, then the version on show's — the pressing, the
              rip, what's different about this copy — edited from the
              versions picker and keyed to its folder like the pin and disc
              names, so it travels with the version. The version note is
              prefixed with its label when there are versions to tell apart;
              a lone version's (a combine can leave one) shows unprefixed. */}
          <NoteBlock
            kind="entry"
            subjectId={detail.id}
            editable={false}
            reloadKey={reloadKey}
            className="mt-3"
          />
          {release && (
            <NoteBlock
              kind="release"
              subjectId={release.id}
              prefix={detail.releases.length > 1 ? releaseLabel(release) : undefined}
              editable={false}
              reloadKey={reloadKey}
              className="mt-1.5"
            />
          )}
        </div>
      </div>

      {/* The selection strip: shows once two or more rows are picked, and
          carries the bulk editor. Select all / clear beside it. (Not on a
          server library: the strip exists for the editor.) */}
      {selectedIds.size >= 2 && !server && (
        <div className="mb-2 flex items-center gap-3 rounded-md border border-primary/25 bg-primary/5 px-3 py-1.5 text-xs">
          <SquareCheckBig size={13} className="shrink-0 text-primary" />
          {/* translate-y-px on the text pieces: the glyphs ride a pixel high
              in their line box (font metrics), so with the icons centred the
              words read as high (user's call, 2026-10-20). */}
          <span className="min-w-0 flex-1 translate-y-px truncate">
            {selectedIds.size} of {orderedIds.length} tracks selected
          </span>
          <button
            type="button"
            disabled={locked}
            title={locked ? MATCH_LOCK_TITLE : undefined}
            onClick={openBulk}
            className="flex shrink-0 items-center gap-1 underline underline-offset-2 hover:text-foreground disabled:opacity-40"
          >
            <Pencil size={12} />
            <span className="translate-y-px">Edit {selectedIds.size} tracks…</span>
          </button>
          {selectedIds.size < orderedIds.length && (
            <button
              type="button"
              onClick={() => setSelectedIds(new Set(orderedIds))}
              className="shrink-0 translate-y-px underline underline-offset-2 hover:text-foreground"
            >
              Select all
            </button>
          )}
          <button
            type="button"
            onClick={() => {
              setSelectedIds(new Set());
              setSelectedTrackId(null);
            }}
            // No nudge: the X is centred on the strip as measured, and a
            // pixel down read as too low (tried 2026-10-20).
            className="flex shrink-0 items-center gap-1 text-muted-foreground hover:text-foreground"
            title="Clear selection"
          >
            <X size={13} />
          </button>
        </div>
      )}

      {/* Track list */}
      {likedOnly && release?.tracks.length === 0 && (
        <p className="py-8 text-center text-sm text-muted-foreground">No liked tracks on this album.</p>
      )}
      {discs.map(([discNo, tracks]) => (
        <div key={discNo} className="mb-4">
          {(release?.disc_count ?? 1) > 1 && (
            <p className="group/disc mb-1 flex items-center gap-1.5 px-2 pt-2 text-xs font-semibold uppercase tracking-wide text-muted-foreground">
              <Disc3 size={13} /> Disc {discNo}
              {(release?.disc_titles.find((d) => d.disc === discNo)?.title ?? "") !== "" && (
                // The dash is its own flex item so the row's gap sits on BOTH
                // sides of it — a "— Name" string put a 6px gap before the
                // dash and a 4px space after it.
                <>
                  <span>—</span>
                  <span>{release!.disc_titles.find((d) => d.disc === discNo)!.title}</span>
                </>
              )}
              {!server && (
                <button
                  type="button"
                  disabled={locked}
                  title={locked ? MATCH_LOCK_TITLE : "Name this disc"}
                  onClick={() => setRenameDisc(discNo)}
                  className="opacity-0 transition-opacity hover:text-foreground group-hover/disc:opacity-100 disabled:opacity-40"
                >
                  <Pencil size={11} />
                </button>
              )}
            </p>
          )}
          <div>
            {tracks.map((t) => {
              const queueIndex = release!.tracks.indexOf(t);
              const isCurrent = currentTrackId === t.id;
              const isSelected = selectedIds.has(t.id);
              // Every row names its artist — even when it's the album artist.
              const trackArtist = t.artist_name ?? detail.artist_title;
              // The menu acts on the whole selection when this row is in a
              // multi-selection.
              const inBulk = selectedIds.size >= 2 && selectedIds.has(t.id);
              return (
                <ContextMenu key={t.id}>
                  <ContextMenuTrigger
                    render={
                      <button
                        data-music-track-id={t.id}
                        onClick={(e) => clickRow(e, t.id)}
                        onContextMenu={() => contextRow(t.id)}
                        onDoubleClick={() => playFrom(queueIndex)}
                        className={`group flex w-full items-center gap-3 rounded-md px-2 py-1.5 text-left ${
                          isSelected ? "bg-accent" : "hover:bg-accent/50"
                        }`}
                      />
                    }
                  >
                  <span className="relative w-6 shrink-0 text-right font-mono text-xs text-muted-foreground">
                    <span className="group-hover:invisible">{t.track_number ?? "–"}</span>
                    {/* The hover play button still plays on a single click. */}
                    <Play
                      size={13}
                      onClick={(e) => {
                        e.stopPropagation();
                        playFrom(queueIndex);
                      }}
                      className="invisible absolute right-0 top-1/2 -translate-y-1/2 group-hover:visible"
                    />
                  </span>
                  <span className="min-w-0 flex-1">
                    <span className="flex min-w-0 items-baseline gap-1.5 text-sm">
                      <span className={`truncate ${isCurrent ? "font-semibold text-primary" : ""}`}>
                        {trackDisplayTitle(t.title, t.file_path)}
                      </span>
                      {isCurrent && <PlayingIndicator paused={!playing} className="shrink-0" />}
                      <LoveButton
                        trackId={t.id}
                        loved={t.loved}
                        reveal="group-hover:opacity-100"
                        className="ml-1.5"
                      />
                    </span>
                    {/* Full credit list, comma-separated, no "feat." framing —
                        names the library knows as artists link to their pages. */}
                    <span className="block truncate text-xs text-muted-foreground">
                      {t.credits.length > 0
                        ? t.credits.map((c, i) => (
                            <span key={`${c.name}-${i}`}>
                              {i > 0 && ", "}
                              {c.artist_id != null ? (
                                <span
                                  role="link"
                                  className="cursor-pointer hover:underline"
                                  onClick={(e) => {
                                    e.stopPropagation();
                                    onNavigateToArtist(c.artist_id!, c.name);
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
                        : trackArtist}
                    </span>
                  </span>
                  {t.play_count > 0 && (
                    <span className="shrink-0 text-[10px] text-muted-foreground" title="Play count">
                      {t.play_count}×
                    </span>
                  )}
                  <CodecBadge codec={t.codec} bitrate={t.bitrate_kbps} mode={t.bitrate_mode} />
                  <span className="w-12 shrink-0 text-right font-mono text-xs text-muted-foreground">
                    {fmtTrackTime(t.runtime_secs)}
                  </span>
                  </ContextMenuTrigger>
                  <ContextMenuContent>
                    {onEnqueue && (
                      <>
                        <ContextMenuItem
                          onClick={() => onEnqueue([queueFromRelease(detail, release!)[queueIndex]], "next")}
                        >
                          <ListStart size={14} />
                          Play next
                        </ContextMenuItem>
                        <ContextMenuItem
                          onClick={() => onEnqueue([queueFromRelease(detail, release!)[queueIndex]], "last")}
                        >
                          <ListEnd size={14} />
                          Add to queue
                        </ContextMenuItem>
                      </>
                    )}
                    {server ? null : inBulk ? (
                      <ContextMenuItem onClick={openBulk}>
                        <Pencil size={14} />
                        Edit {selectedIds.size} tracks…
                      </ContextMenuItem>
                    ) : (
                      <ContextMenuItem onClick={() => setEditTrackId(t.id)}>
                        <Pencil size={14} />
                        Edit metadata
                      </ContextMenuItem>
                    )}
                    {tagWriting && (
                      <ContextMenuItem onClick={() => setWriteScope({ kind: "track", id: t.id })}>
                        <HardDriveDownload size={14} />
                        Write tags to file…
                      </ContextMenuItem>
                    )}
                    {/* No per-track matching on album tracks: an album's tracks
                        match through its release pin, all of them together. */}
                    <LoveMenuItem resolve={() => ({ id: t.id, loved: t.loved })} />
                    {onAddToPlaylist && (
                      <ContextMenuItem
                        onClick={() =>
                          onAddToPlaylist({ id: t.id, title: trackDisplayTitle(t.title, t.file_path) })
                        }
                      >
                        <ListPlus size={14} />
                        Add to playlist
                      </ContextMenuItem>
                    )}
                    <RevealMenuItem resolve={() => t.id} />
                  </ContextMenuContent>
                </ContextMenu>
              );
            })}
          </div>
        </div>
      ))}
      <MatchDialog
        kind="album"
        entityId={detail.id}
        open={matchOpen}
        onOpenChange={setMatchOpen}
        releaseId={releaseId}
        releaseLabel={release ? releaseLabel(release) : null}
        onChanged={() => {
          setMbKey((k) => k + 1);
          setReloadKey((k) => k + 1);
          onMetadataChanged?.();
        }}
      />
      <TrackEditDialog
        trackId={editTrackId}
        libraryId={detail?.library_id}
        open={editTrackId !== null}
        onOpenChange={(o) => {
          if (!o) setEditTrackId(null);
        }}
        onSaved={handleSaved}
      />
      <BulkEditDialog
        libraryId={detail.library_id}
        trackIds={bulkIds}
        releases={detail.releases.map((r) => ({
          id: r.id,
          label: r.label,
          folder: r.folder,
          folder_path: r.folder_path,
        }))}
        open={bulkOpen}
        onOpenChange={setBulkOpen}
        onSaved={() => {
          // The tracks may have moved albums or releases — the selection
          // no longer names rows on this page.
          setSelectedIds(new Set());
          setSelectedTrackId(null);
          handleSaved();
        }}
      />
      <AlbumEditDialog
        albumId={editAlbumOpen ? entryId : null}
        libraryId={detail?.library_id}
        open={editAlbumOpen}
        onOpenChange={setEditAlbumOpen}
        onSaved={handleSaved}
      />
      <TagWriteDialog
        scope={writeScope}
        libraryId={detail?.library_id}
        onOpenChange={(o) => {
          if (!o) setWriteScope(null);
        }}
        onDone={handleSaved}
      />
      {/* Both stay MOUNTED while closed (open=false) so the shell can play
          their exit; the target is read at submit time. */}
      <RenameDialog
        open={renameRelease !== null}
        onOpenChange={(o) => {
          if (!o) setRenameRelease(null);
        }}
        title="Rename release label"
        initialValue={renameRelease?.label ?? "1"}
        onSubmit={async (v) => {
          if (!renameRelease) return;
          await invoke("set_release_label", { releaseId: renameRelease.id, label: v });
          setReloadKey((k) => k + 1);
        }}
      />
      <RenameDialog
        open={renameDisc != null && release !== null}
        onOpenChange={(o) => {
          if (!o) setRenameDisc(null);
        }}
        title={`Name disc ${renameDisc ?? ""}`}
        initialValue={release?.disc_titles.find((d) => d.disc === renameDisc)?.title ?? ""}
        onSubmit={async (v) => {
          if (renameDisc == null || !release) return;
          await invoke("set_disc_title", {
            releaseId: release.id,
            discNo: renameDisc,
            title: v,
          });
          setReloadKey((k) => k + 1);
        }}
      />
      {release && (
        <CoversDialog
          open={coversOpen}
          onOpenChange={setCoversOpen}
          target={{
            kind: "release",
            libraryId: detail.library_id,
            albumId: detail.id,
            releaseId: release.id,
            title: releaseTitle(detail, release),
          }}
          getCoverUrl={getFullCoverUrl}
          onChanged={handleSaved}
        />
      )}
    </div>
  );
}
