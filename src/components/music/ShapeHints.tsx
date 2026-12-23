import { useEffect, useRef, useState, type ReactNode } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { Disc3, Layers, Link2, RefreshCw, Wrench } from "lucide-react";
import { toast } from "@/lib/toast";
import { Button } from "@/components/ui/button";
import { Spinner } from "@/components/ui/spinner";
import { Tooltip, TooltipContent, TooltipProvider, TooltipTrigger } from "@/components/ui/tooltip";
import type { ShapeHintLite } from "@/types";
import { MbDot } from "./MbDot";
import { useHeldAlbums } from "@/lib/backgroundJobs";
import { useServerLibrary } from "@/lib/serverLibrary";
import { notifyPendingWorkChanged } from "./PendingWork";

/** Shape hints — albums that look like ONE album (music_shape.rs). The
 *  scanner groups by tags; a box ripped per film, a compilation whose files
 *  name each track's group as ALBUMARTIST, a two-disc set tagged "(CD1)" /
 *  "(CD2)" land as several albums. The detector runs at the end of every
 *  scan and the Albums page shows what it found: a banner with a count, a
 *  pill on every member card (both from the grid payload, see
 *  EntriesResponse.shape_hints), and this review list. Every hint is a
 *  suggestion — Combine opens the ordinary combine dialog with the group
 *  picked and the mode set, nothing is chosen for you (not even the keeper),
 *  and "Keep apart" is a standing no for exactly that group. Where the discs
 *  land on one another whatever the files say, Match as one release leads:
 *  the numbers come from the release on MusicBrainz (2026-12-23).
 *
 *  A SERVER library (Jellyfin with the waverunner plugin, signed in as an
 *  administrator — nowhere else are its hints shown at all) has no combine:
 *  its albums are the server's. There an Editions hint is accepted by
 *  LINKING the albums as releases of one album, a link kept in the plugin
 *  (remote.rs, server_link_releases) that the library's next refresh turns
 *  into one album card; the list starts that refresh when it closes. Hints
 *  that would need a merge — discs of one set, albums split by their tags —
 *  are listed with no action: only the files on the server can fix those
 *  (their calls, 2026-12-21). */

export interface ShapeMember {
  album_id: number;
  title: string;
  /** The credit line as the card shows it. */
  credit: string;
  /** The same credit, one entry per name, each linkable when it has a page. */
  credits: { name: string; artist_id: number | null }[];
  /** Folder leaf — tells same-titled members apart. */
  folder: string;
  /** The subfolder its files sit in below that folder ("Disc 1"), when the
   *  scanner folded one into the album folder; null when the files sit in
   *  the folder itself or across several subfolders. */
  subfolder: string | null;
  /** Library-relative path of that folder line (album folder plus the
   *  subfolder when there is one) — what its link opens in Explorer. */
  folder_rel: string;
  year: string | null;
  track_count: number;
  mb_state: string | null;
}

/** The review list's form: a hint with its members hydrated. */
export interface ShapeHint extends ShapeHintLite {
  /** Mode merge: the discs land on one another even with the numbers in
   *  `disc_map`, so a merge can't go through as it opens. */
  overlap: boolean;
  folder: string;
  members: ShapeMember[];
}

export interface ShapeHints {
  hints: ShapeHint[];
  /** Groups kept apart earlier that the detector still finds. */
  dismissed: number;
}

export const KIND_LABEL: Record<string, string> = {
  split_folder: "Split by tags",
  discs: "Discs of one set",
  editions: "Editions",
};

export function fetchShapeHints(libraryId: string): Promise<ShapeHints> {
  return invoke<ShapeHints>("get_album_shape_hints", { libraryId });
}

/** The pill on a member card: how many albums the hint joins. Amber like
 *  the "needs a look" vocabulary elsewhere; the hover text says why. */
export function ShapeHintPill({ size, reason, onClick }: { size: number; reason: string; onClick: () => void }) {
  return (
    <span
      role="button"
      tabIndex={-1}
      title={`Looks like one album with ${size - 1} ${size - 1 === 1 ? "other" : "others"} — ${reason}. Click to review.`}
      onClick={(e) => {
        e.stopPropagation();
        onClick();
      }}
      onDoubleClick={(e) => e.stopPropagation()}
      className="ml-1.5 inline-flex -translate-y-px cursor-pointer items-center gap-0.5 rounded-full border border-primary/50 px-1.5 align-middle text-[10px] font-normal text-primary hover:bg-primary/15"
    >
      <Layers size={10} />
      {size}
    </span>
  );
}

/** The strip above the Albums grid: one line and a Review button, in the
 *  pending-work strip's palette and height (user's call, 2026-10-18). */
export function ShapeHintsBanner({ count, onReview }: { count: number; onReview: () => void }) {
  return (
    <div className="mb-4 flex items-center gap-3 rounded-md border border-primary/25 bg-primary/5 px-3 py-1.5">
      <Layers size={13} className="shrink-0 text-primary" />
      <p className="min-w-0 flex-1 truncate text-xs">
        {count} suggested {count === 1 ? "combine" : "combines"}
      </p>
      <Button size="sm" variant="outline" className="h-6 shrink-0 gap-1.5 px-2 text-xs" onClick={onReview}>
        Review
      </Button>
    </div>
  );
}

/** A clickable name inside a truncating line. Not a <button>: Chromium
 *  lays a button out as an atomic inline-block whatever its display, and
 *  a truncating line elides an atomic box WHOLE — a credit that ran past
 *  the line vanished into the "…" and took the dot behind it with it
 *  (2026-10-18). A span is text, so the ellipsis clips inside the name.
 *  role="link" gets the pointer from App.css's base rule. */
function InlineLink({
  className,
  title,
  onClick,
  children,
}: {
  className: string;
  title?: string;
  onClick: () => void;
  children: ReactNode;
}) {
  return (
    <span
      role="link"
      tabIndex={0}
      className={className}
      title={title}
      onClick={onClick}
      onKeyDown={(e) => {
        if (e.key === "Enter" || e.key === " ") {
          e.preventDefault();
          onClick();
        }
      }}
    >
      {children}
    </span>
  );
}

/** One hint in the review list. */
function HintCard({
  hint,
  libraryId,
  busy,
  held,
  highlighted,
  server,
  onCombine,
  onMatchRelease,
  onLink,
  onDismiss,
  onOpenAlbum,
  onOpenArtist,
}: {
  hint: ShapeHint;
  /** The folder lines open their folder in Explorer under this library. */
  libraryId: string | null;
  busy: boolean;
  /** A server library's hint: linked (editions) or listed for fixing in the
   *  files (everything else), never combined. Its folder lines are the
   *  server's folders, where the server said them: plain text, not links. */
  server?: boolean;
  onLink?: (hint: ShapeHint) => void;
  /** A member is held by a queued combine: no combine from here until it
   *  lands (the group may not even exist afterwards). */
  held?: boolean;
  /** The card a pill click asked for: outlined in the pill's primary gold
   *  for a moment, then fades back. */
  highlighted?: boolean;
  onCombine: (hint: ShapeHint) => void;
  /** Match as one release on the group; absent on a library kept offline. */
  onMatchRelease?: (hint: ShapeHint) => void;
  onDismiss: (hint: ShapeHint) => void;
  onOpenAlbum?: (albumId: number, title: string) => void;
  onOpenArtist?: (artistId: number, name: string) => void;
}) {
  const link = "rounded-sm hover:underline focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-ring";
  // The folder column only earns its space when it tells members apart; a
  // split folder's members all share one, and that one goes in the header.
  // A server library's member has a folder only where the server said
  // where its files are; otherwise it is empty and no line shows.
  const folders = new Set(hint.members.map((m) => m.folder));
  const sharedFolder = folders.size === 1 ? hint.members[0]?.folder || null : null;
  // On a server library only whole albums that are editions of one another
  // can be joined (as linked releases); the rest is the files' to fix.
  const linkable = !!server && hint.kind === "editions";
  // Discs that land on one another: the release on MusicBrainz is what can
  // number them, so matching to it leads and Merge comes second.
  const byRelease = !server && hint.overlap && !!onMatchRelease;
  // Discs-of-one-set rows always carry their folder line (user's call,
  // 2026-10-19): under a shared folder it's the subfolder each disc's files
  // sit in ("Disc 1", "Disc 2"), the one thing that tells the discs apart.
  const folderLine = (m: ShapeMember): string | null => {
    if (!sharedFolder) return (m.subfolder ? `${m.folder}/${m.subfolder}` : m.folder) || null;
    if (hint.kind === "discs") return m.subfolder ?? m.folder;
    return null;
  };
  const rows = hint.members.map((m) => ({ m, line: folderLine(m) }));
  // The folder line opens that folder in Explorer (user's call, 2026-10-19).
  const openFolder = (rel: string) => {
    if (!libraryId) return;
    invoke("open_library_folder", { libraryId, rel }).catch((e) => toast.error(String(e)));
  };
  return (
    <div
      data-hint-key={hint.key}
      className={`rounded-md border transition-colors duration-700 ${highlighted ? "border-primary/60" : ""}`}
    >
      <div className="flex items-start gap-3 px-3 py-2">
        <div className="min-w-0 flex-1">
          <p className="flex flex-wrap items-center gap-x-2 text-sm font-medium">
            {KIND_LABEL[hint.kind] ?? hint.kind}
            <span
              className={`rounded-full border px-1.5 text-[10px] font-normal ${
                hint.confidence === "high"
                  ? "border-emerald-500/40 text-emerald-300"
                  : "border-primary/40 text-primary"
              }`}
            >
              {hint.confidence === "high" ? "likely" : "possible"}
            </span>
            <span className="text-xs font-normal text-muted-foreground">
              {server
                ? linkable
                  ? "separate releases"
                  : "one track list"
                : hint.mode === "merge"
                  ? "one track list"
                  : "separate releases"}
              {!server && hint.album_artist ? ` · as ${hint.album_artist}` : ""}
              {!server && !hint.overlap && hint.disc_map && hint.disc_map.length > 0 ? " · discs renumbered" : ""}
            </span>
          </p>
          <p className="text-xs text-muted-foreground">
            {hint.reason}
            {byRelease && " — match these as one release to take the numbers from MusicBrainz"}
            {sharedFolder && (
              <>
                {" · "}
                <span className="font-mono text-[11px]" title="Folder">
                  {sharedFolder}
                </span>
              </>
            )}
          </p>
        </div>
        <div className="flex shrink-0 items-center gap-1">
          {held && (
            <span className="mr-1 flex items-center gap-1.5 text-[11px] text-primary">
              combining
              <Spinner className="size-3" />
            </span>
          )}
          {byRelease && (
            <Button
              size="sm"
              variant="outline"
              className="h-7 gap-1.5 text-xs"
              disabled={busy || held}
              onClick={() => onMatchRelease?.(hint)}
            >
              <Disc3 size={12} />
              Match as one release…
            </Button>
          )}
          {!server ? (
            <Button
              size="sm"
              variant="outline"
              className="h-7 gap-1.5 text-xs"
              disabled={busy || held}
              title={held ? "An album here is in a running combine — wait for it to land" : undefined}
              onClick={() => onCombine(hint)}
            >
              <Layers size={12} />
              {hint.mode === "merge" ? "Merge…" : "Separate releases…"}
            </Button>
          ) : linkable ? (
            // The app's own tooltip here too (their call, 2026-12-21).
            <TooltipProvider>
              <Tooltip>
                <TooltipTrigger
                  render={
                    <Button
                      size="sm"
                      variant="outline"
                      className="h-7 gap-1.5 text-xs"
                      disabled={busy}
                      onClick={() => onLink?.(hint)}
                    />
                  }
                >
                  <Link2 size={12} />
                  Link as releases
                </TooltipTrigger>
                <TooltipContent>
                  These become one album here, with a release each. The link is kept in the
                  server’s waverunner plugin; the server and its other apps still show separate
                  albums.
                </TooltipContent>
              </Tooltip>
            </TooltipProvider>
          ) : (
            // A status pill, outlined like the "likely" one, with a wrench:
            // as plain text it looked like the Dismiss button beside it,
            // and it is not one. The app's own tooltip, not the system's
            // (both their calls, 2026-12-21).
            <TooltipProvider>
              <Tooltip>
                <TooltipTrigger
                  render={
                    <span className="mr-1 inline-flex cursor-default items-center gap-1 rounded-full border px-2 py-0.5 text-[11px] text-muted-foreground" />
                  }
                >
                  <Wrench size={11} className="shrink-0" />
                  {/* top-px: the words have no descenders, so centred as a
                      line box their letters sat a pixel and a half above
                      the pill's middle, where the wrench is (measured in
                      their screenshot, 2026-12-21). */}
                  <span className="relative top-px">Fix in the files</span>
                </TooltipTrigger>
                <TooltipContent>
                  These tracks seem to belong on a single album release, which waverunner cannot
                  fix. If this suggestion is correct, fix the tags or folders on the server then
                  refresh the library - otherwise dismiss it.
                </TooltipContent>
              </Tooltip>
            </TooltipProvider>
          )}
          <Button size="sm" variant="ghost" className="h-7 text-xs text-muted-foreground" disabled={busy} onClick={() => onDismiss(hint)}>
            Dismiss
          </Button>
        </div>
      </div>
      {/* The list's inset reads as the rows' 12px side padding top and
          bottom: 6px here + the row's 4px + the text line's own leading
          lands the glyphs 12px from the border (user's call, 2026-10-18).
          The rows themselves stay tight. */}
      <ul className="border-t py-1.5">
        {rows.map(({ m, line }) => (
          <li key={m.album_id} className="px-3 py-1 text-xs">
            {/* Line one: title · credits, track count, year. A differing
                folder — the one place the user finds folder names useful,
                a box's disc subfolders — gets a line of its own underneath
                rather than a column that fights the title (user's call,
                2026-10-18, after two rounds of the column cutting titles). */}
            <div className="flex items-baseline gap-2">
              {/* The title and each credited name open their pages (user's
                  call, 2026-10-18); a name without a page stays plain. */}
              <span className="min-w-0 flex-1 truncate" title={`${m.title}${m.credit ? ` · ${m.credit}` : ""}`}>
                {onOpenAlbum ? (
                  <InlineLink className={`text-foreground ${link}`} onClick={() => onOpenAlbum(m.album_id, m.title)}>
                    {m.title}
                  </InlineLink>
                ) : (
                  <span className="text-foreground">{m.title}</span>
                )}
                {m.credits.length > 0 ? (
                  <span className="text-muted-foreground">
                    {" · "}
                    {m.credits.map((c, i) => (
                      <span key={`${c.name}-${i}`}>
                        {i > 0 && " · "}
                        {c.artist_id != null && onOpenArtist ? (
                          <InlineLink className={link} onClick={() => onOpenArtist(c.artist_id!, c.name)}>
                            {c.name}
                          </InlineLink>
                        ) : (
                          c.name
                        )}
                      </span>
                    ))}
                  </span>
                ) : (
                  m.credit && <span className="text-muted-foreground"> · {m.credit}</span>
                )}
                <MbDot state={m.mb_state} className="ml-1.5 -translate-y-px" />
              </span>
              <span className="w-16 shrink-0 text-right text-muted-foreground">
                {m.track_count} {m.track_count === 1 ? "track" : "tracks"}
              </span>
              <span className="w-10 shrink-0 text-right text-muted-foreground">{m.year ?? ""}</span>
            </div>
            {line && (
              <div className="truncate font-mono text-[11px] leading-snug text-muted-foreground">
                {server ? (
                  // The server's folder: where the files to fix are. Not
                  // one this computer can open.
                  <span title="Folder on the server">{line}</span>
                ) : (
                  <InlineLink className={link} title="Open in Explorer" onClick={() => openFolder(m.folder_rel)}>
                    {line}
                  </InlineLink>
                )}
              </div>
            )}
          </li>
        ))}
      </ul>
    </div>
  );
}


/** Last list per library, so the page coming back (Back from an album
 *  opened here) renders whole in its first commit — the scroll position it
 *  is restored to exists at once — and refetches behind it. */
const lastHints = new Map<string, { data: ShapeHints; online: boolean }>();

/** The newest pill request already landed on: the page mounts again on
 *  every return to it, and a request it has served must not pull the scroll
 *  back to that card. */
let servedFocusNonce = 0;

/** Server libraries: albums linked as releases that the library's next
 *  refresh has yet to build as one album, per library. Kept outside the
 *  page so the count survives a trip to an album and back; a refresh of the
 *  library finishing clears it. */
const linksWaiting = new Map<string, number>();
let linkWatcher = false;
function watchLinkedLibraries() {
  if (linkWatcher) return;
  linkWatcher = true;
  void listen<{ libraryId: string; state: string }>("scan-state", (e) => {
    if (e.payload.state === "finished") linksWaiting.delete(e.payload.libraryId);
  });
}

function scrollParentOf(el: HTMLElement | null): HTMLElement | null {
  let node = el?.parentElement ?? null;
  while (node) {
    const oy = getComputedStyle(node).overflowY;
    if (oy === "auto" || oy === "scroll") return node;
    node = node.parentElement;
  }
  return null;
}

/** The suggestions page: every open hint, likely ones first. A page and
 *  not the dialog it was until 2026-12-22 (their call): it has a place in
 *  the history, so an album or artist opened from a suggestion goes Back to
 *  the suggestions, where they were. Fetches the hydrated hints itself (the
 *  grid payload only carries ids), and again after each of its own
 *  actions. Renders inside the host's scroller. */
export function ShapeHintsPage({
  libraryId,
  onCombine,
  onMatchRelease,
  onChanged,
  onOpenAlbum,
  onOpenArtist,
  focus,
  onRefreshLibrary,
}: {
  libraryId: string;
  /** Opens the combine dialog on the hint's group, over this page. */
  onCombine: (hint: ShapeHint) => void;
  /** Opens Match as one release on the hint's group, over this page. */
  onMatchRelease: (hint: ShapeHint) => void;
  /** Hints changed (dismissed, restored, recomputed) — the host refreshes
   *  the grid payload the Albums banner and pills read. */
  onChanged: () => void;
  /** A member's title / credited name was clicked: the host navigates. */
  onOpenAlbum?: (albumId: number, title: string) => void;
  onOpenArtist?: (artistId: number, name: string) => void;
  /** The hint a card's pill was clicked for: the page lands with that card
   *  at the top and outlines it for a moment. Once per request. */
  focus?: { key: string; nonce: number } | null;
  /** A server library: albums were linked as releases here, and the user
   *  asked for the refresh from the server that builds them as one album. */
  onRefreshLibrary?: (libraryId: string) => void;
}) {
  const [busy, setBusy] = useState(false);
  const [settling, setSettling] = useState(false);
  const inert = busy || settling;
  const cached = lastHints.get(libraryId);
  const [data, setData] = useState<ShapeHints | null>(() => cached?.data ?? null);
  // Online metadata on for this library: the header then says not to sweat
  // titles and disc names, since the match sets them (their call,
  // 2026-10-19). Read with the hints so both land in one paint.
  const [online, setOnline] = useState(() => cached?.online ?? false);
  const heldAlbums = useHeldAlbums();
  const load = async () => {
    try {
      const [hints, ls] = await Promise.all([
        fetchShapeHints(libraryId),
        invoke<Record<string, string>>("get_library_settings", { libraryId }).catch(
          () => ({}) as Record<string, string>,
        ),
      ]);
      const on = ls["online_metadata"] !== "off";
      lastHints.set(libraryId, { data: hints, online: on });
      setData(hints);
      setOnline(on);
    } catch (e) {
      toast.error(String(e));
    }
  };
  useEffect(() => {
    const known = lastHints.get(libraryId);
    setData(known?.data ?? null);
    setOnline(known?.online ?? false);
    void load();
    // A combine landing refreshes the library — reload the list so the
    // merged group is gone. The buttons stay inert through the reload and
    // 400ms past it (the metadata page's settle rule): cards shift as
    // groups leave, and a click meant for one must not land on the next
    // (user's call, 2026-10-19).
    let settle: number | null = null;
    const on = () => {
      setSettling(true);
      if (settle != null) window.clearTimeout(settle);
      void load().finally(() => {
        settle = window.setTimeout(() => setSettling(false), 400);
      });
    };
    window.addEventListener("waverunner:library-rescanned", on);
    return () => {
      window.removeEventListener("waverunner:library-rescanned", on);
      if (settle != null) window.clearTimeout(settle);
      setSettling(false);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [libraryId]);
  const hints = data?.hints ?? [];
  const server = useServerLibrary();
  // Links made on a server library take effect at its next refresh from
  // the server. The dialog asked for that refresh when it closed; a page is
  // left and come back to all the time, so the refresh is a button here and
  // the count waits with it.
  const [linked, setLinked] = useState(() => linksWaiting.get(libraryId) ?? 0);
  useEffect(() => {
    watchLinkedLibraries();
    setLinked(linksWaiting.get(libraryId) ?? 0);
    const un = listen<{ libraryId: string; state: string }>("scan-state", (e) => {
      if (e.payload.libraryId === libraryId && e.payload.state === "finished") setLinked(0);
    });
    return () => {
      un.then((fn) => fn());
    };
  }, [libraryId]);
  // The pill's card: once the list is in, scroll the page so the card sits
  // at the top (clamped — a short list doesn't move) and outline it
  // briefly. Two frames late: a page just navigated to has its scroll set
  // to the top a frame after it mounts, and that must not undo this.
  const rootRef = useRef<HTMLDivElement | null>(null);
  const flashTimer = useRef<number | null>(null);
  const [flashKey, setFlashKey] = useState<string | null>(null);
  const loaded = data !== null;
  useEffect(() => {
    if (!focus || !loaded || focus.nonce <= servedFocusNonce) return;
    let frame = requestAnimationFrame(() => {
      frame = requestAnimationFrame(() => {
        const root = rootRef.current;
        const scroller = scrollParentOf(root);
        const card = root?.querySelector<HTMLElement>(`[data-hint-key="${CSS.escape(focus.key)}"]`);
        servedFocusNonce = focus.nonce;
        if (!scroller || !card) return;
        const pad = parseFloat(getComputedStyle(scroller).paddingTop) || 0;
        scroller.scrollTop += card.getBoundingClientRect().top - scroller.getBoundingClientRect().top - pad;
        setFlashKey(focus.key);
        if (flashTimer.current != null) window.clearTimeout(flashTimer.current);
        flashTimer.current = window.setTimeout(() => setFlashKey(null), 1500);
      });
    });
    return () => cancelAnimationFrame(frame);
  }, [focus, loaded]);
  useEffect(
    () => () => {
      if (flashTimer.current != null) window.clearTimeout(flashTimer.current);
    },
    [],
  );
  const run = async (job: () => Promise<unknown>) => {
    setBusy(true);
    try {
      await job();
      await load();
      onChanged();
      // The matching pass waits until no suggestion is left: the surfaces
      // that offer it count them again.
      notifyPendingWorkChanged();
    } catch (e) {
      toast.error(String(e));
    } finally {
      setBusy(false);
    }
  };
  // No toast (user's call, 2026-10-18): the card leaving the list is the
  // confirmation.
  const dismiss = (hint: ShapeHint) => run(() => invoke("dismiss_album_shape_hint", { libraryId, key: hint.key }));
  const restore = () => run(() => invoke<number>("restore_album_shape_hints", { libraryId }));
  const recompute = () => run(() => invoke<number>("refresh_album_shape_hints", { libraryId }));
  // A server library's Editions hint: the albums are linked on the server,
  // and the card leaves the list (no toast, as with a dismiss — the line
  // above the list keeps count and says what happens next).
  const link = (hint: ShapeHint) =>
    run(async () => {
      await invoke("server_link_releases", { libraryId, albumIds: hint.member_ids });
      const n = (linksWaiting.get(libraryId) ?? 0) + 1;
      linksWaiting.set(libraryId, n);
      setLinked(n);
    });

  return (
    <div ref={rootRef} className="flex min-w-0 flex-col gap-3">
      {/* The header: the Loose tracks page's shape (kicker, title, one
          line of counts), with the page's two actions on the right. */}
      <div className="flex items-end gap-3">
        <div className="min-w-0 flex-1">
          <p className="text-xs font-semibold uppercase tracking-wide text-muted-foreground">music</p>
          <h1 className="min-w-0 truncate font-heading text-3xl font-bold">Suggested combines</h1>
          <p className="mt-1 truncate text-sm text-muted-foreground">
            {data === null
              ? "\u00a0"
              : [
                  `${hints.length} ${hints.length === 1 ? "suggestion" : "suggestions"}`,
                  data.dismissed > 0 ? `${data.dismissed} dismissed` : null,
                ]
                  .filter(Boolean)
                  .join(" · ")}
          </p>
        </div>
        {(data?.dismissed ?? 0) > 0 && (
          <Button variant="ghost" size="sm" className="shrink-0 text-muted-foreground" disabled={inert} onClick={restore}>
            Restore {data!.dismissed} dismissed
          </Button>
        )}
        <TooltipProvider>
          <Tooltip>
            <TooltipTrigger
              render={
                <Button variant="outline" size="sm" className="shrink-0 gap-1.5" disabled={inert} onClick={recompute} />
              }
            >
              {busy ? <Spinner className="size-3" /> : <RefreshCw size={13} />}
              Recompute
            </TooltipTrigger>
            <TooltipContent>Run the detector again now</TooltipContent>
          </Tooltip>
        </TooltipProvider>
      </div>
      {server ? (
        <p className="max-w-4xl text-sm text-muted-foreground">
          Albums that look like one album, found from titles, credits, tags and the server’s folders
          at the last refresh. This library’s albums are the server’s, so nothing is combined here.
          Editions can be linked as releases of one album: the link is kept in the server’s
          waverunner plugin, and the server’s other apps still show separate albums. Discs of one
          set and albums split by their tags have to be fixed in the files on the server.
        </p>
      ) : (
        <p className="max-w-4xl text-sm text-muted-foreground">
          Albums that look like one album, found from titles, credits and folders at the last scan.
          Nothing here is applied on its own: Merge or Separate releases opens the combine dialog
          with the group picked, and you choose which album keeps its info.
        </p>
      )}
      {/* One box for both notes (their calls, 2026-10-19/20). Neither note
          is true of a server library (no right-click combine, no combine
          dialog), so it has no box. */}
      {!server && (
        <div className="space-y-1.5 rounded-md border border-primary/30 bg-primary/5 px-3 py-2 text-xs text-muted-foreground">
          {/* Their rule, 2026-12-22 (pass_gate.rs). */}
          {online && hints.length > 0 && (
            <p className="text-foreground">
              The matching pass can’t run until every suggestion here is combined or dismissed.
            </p>
          )}
          <p>
            Some combines might not show up here. The scan reads titles, credits, disc numbers and
            folders, and albums that belong together without looking alike won’t be listed. Go
            through the library and check — any albums can be selected and combined from the
            right-click menu.
          </p>
          {online && (
            <p>
              Don’t sweat the title or disc names in the combine dialog. A MusicBrainz match sets
              the album’s title and names its discs afterwards, and a rename covers the rest. What a
              combine ideally gets right is the tracks: together, on the right disc numbers, in the
              right order.
            </p>
          )}
        </div>
      )}
      {linked > 0 && (
        <div className="flex items-center gap-3 rounded-md border border-primary/25 bg-primary/5 px-3 py-1.5">
          <Link2 size={13} className="shrink-0 text-primary" />
          <p className="min-w-0 flex-1 truncate text-xs">
            {linked} linked — {linked === 1 ? "it becomes" : "they become"} one album each at the
            library’s next refresh from the server.
          </p>
          <Button
            size="sm"
            variant="outline"
            className="h-6 shrink-0 gap-1.5 px-2 text-xs"
            disabled={inert}
            onClick={() => onRefreshLibrary?.(libraryId)}
          >
            <RefreshCw size={12} />
            Refresh now
          </Button>
        </div>
      )}
      {data === null ? null : hints.length === 0 ? (
        <p className="text-sm text-muted-foreground">Nothing looks split right now.</p>
      ) : (
        hints.map((h) => (
          <HintCard
            key={h.key}
            hint={h}
            libraryId={libraryId}
            busy={inert}
            held={h.members.some((m) => heldAlbums.has(m.album_id))}
            highlighted={flashKey === h.key}
            server={server}
            onCombine={onCombine}
            onMatchRelease={online ? onMatchRelease : undefined}
            onLink={link}
            onDismiss={dismiss}
            onOpenAlbum={onOpenAlbum}
            onOpenArtist={onOpenArtist}
          />
        ))
      )}
    </div>
  );
}
