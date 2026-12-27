import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { toast } from "@/lib/toast";
import { Button } from "@/components/ui/button";
import { Spinner } from "@/components/ui/spinner";
import { Skeleton, useHandoff } from "@/components/ui/skeleton";
import { TmdbMatchDialog } from "@/components/TmdbMatchDialog";
import { TmdbShowMatchDialog } from "@/components/TmdbShowMatchDialog";
import { fetchShowSeasons } from "@/components/tmdbMatchEngine";
import { VideoMatchBanner } from "@/components/LibraryRunUi";
import { useLibraryRuns } from "@/hooks/libraryRuns";
import type { Library, MovieDetail, ShowDetail, TmdbBulkTargets } from "@/types";
import { CircleSlash, Film, Tv } from "lucide-react";

/** The video metadata center — the persistent analog of the music one: the
 *  bulk matcher's banner, how matched the library is, every unmatched
 *  movie/show with its last attempt status ('notfound' / 'ambiguous' / never
 *  tried), each resolvable through the per-entry match dialogs or ignored,
 *  and the ignored ones at the end. */

interface UnmatchedRow {
  id: number;
  title: string;
  year: string | null;
  status: string | null;
  detail: string | null;
  /** Set aside by hand: out of the bulk match and the totals. */
  ignored: boolean;
}

type Kind = "movie" | "show";

interface VideoMatchReport {
  movies: UnmatchedRow[];
  shows: UnmatchedRow[];
  total_movies: number;
  matched_movies: number;
  total_shows: number;
  matched_shows: number;
}

function statusLabel(status: string | null): { text: string; className: string } {
  if (status === "notfound") return { text: "no TMDB results", className: "text-destructive" };
  if (status === "ambiguous") return { text: "needs review", className: "text-primary" };
  return { text: "not attempted", className: "text-muted-foreground" };
}

export function VideoMetadataCenter({
  library,
  onChanged,
}: {
  library: Library;
  /** Metadata changed (a match applied) — the host invalidates caches. */
  onChanged?: () => void;
}) {
  const libraryId = library.id;
  const run = useLibraryRuns().runFor(libraryId);
  const matching = run?.kind === "match";
  const [report, setReport] = useState<VideoMatchReport | null>(null);
  // What the banner works from. Cleared as a run starts or ends: it must
  // come back counting what the run left, not what it started with.
  const [work, setWork] = useState<{ targets: TmdbBulkTargets; settings: Record<string, string> } | null>(null);
  useLayoutEffect(() => setWork(null), [matching]);
  const [loading, setLoading] = useState(true);
  const bodyRef = useRef<HTMLDivElement | null>(null);
  const [reviewing, setReviewing] = useState<{ kind: Kind; row: UnmatchedRow } | null>(null);
  const [reviewingDetail, setReviewingDetail] = useState<MovieDetail | ShowDetail | null>(null);
  // Row whose Match… button is fetching its detail — that button shows a spinner.
  const [openingId, setOpeningId] = useState<number | null>(null);

  // The list and the banner are read together so they land together. Only
  // the latest read counts: one that began before a match or an ignore must
  // not put the title back.
  const readRef = useRef(0);
  const refresh = useCallback(async () => {
    const read = ++readRef.current;
    try {
      const [next, targets, settings] = await Promise.all([
        invoke<VideoMatchReport>("get_video_match_report", { libraryId }),
        invoke<TmdbBulkTargets>("get_tmdb_bulk_targets", { libraryId }),
        invoke<Record<string, string>>("get_settings"),
      ]);
      if (read !== readRef.current) return;
      setReport(next);
      setWork({ targets, settings });
    } catch (e) {
      console.error("Failed to load match report:", e);
    } finally {
      if (read === readRef.current) setLoading(false);
    }
  }, [libraryId]);

  // On arrival, and again as a run starts or ends.
  useEffect(() => {
    void refresh();
  }, [refresh, matching]);

  // Adding the TMDB token (or turning OMDB on) while the banner is up.
  useEffect(() => {
    const onSaved = () => void refresh();
    window.addEventListener("waverunner:settings-saved", onSaved);
    return () => window.removeEventListener("waverunner:settings-saved", onSaved);
  }, [refresh]);

  const setIgnored = useCallback(
    async (row: UnmatchedRow, ignored: boolean) => {
      try {
        await invoke("set_tmdb_ignored", { entryId: row.id, ignored });
      } catch (e) {
        toast.error(String(e));
      }
      await refresh();
    },
    [refresh],
  );

  const openReview = useCallback(async (kind: Kind, row: UnmatchedRow) => {
    setOpeningId(row.id);
    try {
      if (kind === "movie") {
        setReviewingDetail(await invoke<MovieDetail>("get_movie_detail", { entryId: row.id }));
      } else {
        setReviewingDetail(await invoke<ShowDetail>("get_show_detail", { showId: row.id }));
      }
      setReviewing({ kind, row });
    } catch (e) {
      toast.error(String(e));
    } finally {
      setOpeningId(null);
    }
  }, []);

  const applied = useCallback(() => {
    onChanged?.();
    void refresh();
  }, [onChanged, refresh]);

  const { stage, skeletonSeen, shown, contentVisible } = useHandoff(!loading && !!report, bodyRef);

  const listed = (kind: Kind, ignored: boolean) =>
    ((kind === "movie" ? report?.movies : report?.shows) ?? [])
      .filter((row) => row.ignored === ignored)
      .map((row) => ({ kind, row }));
  const movies = listed("movie", false);
  const shows = listed("show", false);
  const ignored = [...listed("movie", true), ...listed("show", true)];

  const section = (icon: React.ReactNode, label: string, rows: { kind: Kind; row: UnmatchedRow }[]) =>
    rows.length > 0 && (
      <div className="flex flex-col gap-1.5">
        <p className="flex items-center gap-1.5 text-xs font-semibold uppercase tracking-wide text-muted-foreground">
          {icon}
          {label}
        </p>
        <div className="flex flex-col gap-1">
          {rows.map(({ kind, row }) => {
            const st = statusLabel(row.status);
            return (
              <div
                key={row.id}
                className="flex items-center justify-between gap-2 rounded-md border border-border px-3 py-1.5"
              >
                <span className={`min-w-0 flex-1 truncate text-sm ${row.ignored ? "text-muted-foreground" : ""}`}>
                  {row.title}
                  {row.year ? ` (${row.year})` : ""}
                </span>
                {!row.ignored && <span className={`shrink-0 text-xs ${st.className}`}>{st.text}</span>}
                {/* Not while a run is on: it already has its list. */}
                <Button
                  size="sm"
                  variant="ghost"
                  className="gap-1.5"
                  disabled={matching}
                  onClick={() => void setIgnored(row, !row.ignored)}
                >
                  <CircleSlash size={13} />
                  {row.ignored ? "Un-ignore" : "Ignore"}
                </Button>
                <Button
                  size="sm"
                  variant="outline"
                  className="gap-1.5"
                  disabled={openingId !== null}
                  onClick={() => void openReview(kind, row)}
                >
                  {openingId === row.id && <Spinner className="size-3" />}
                  Match…
                </Button>
              </div>
            );
          })}
        </div>
      </div>
    );

  return (
    <>
    {shown && work && !matching && (
      <VideoMatchBanner
        library={library}
        targets={work.targets}
        settings={work.settings}
        afterScan={run?.kind === "prompt"}
        className="-mx-4 -mt-2 mb-2 shrink-0"
      />
    )}
    <div className="flex min-h-0 flex-1 flex-col overflow-y-auto overflow-x-hidden pb-4">
      <div ref={bodyRef} className="relative">
      {/* Skeleton after 500ms, then out / content in — the same hand-off as
          the dialogs (a spinner-then-pop read as a double load). */}
      {!shown && skeletonSeen && (
        <div
          className={`absolute inset-x-0 top-0 flex flex-col gap-4 transition-opacity duration-200 ${
            stage === "hidden" ? "" : "opacity-0"
          }`}
        >
          <Skeleton className="h-3.5 w-64" />
          <div className="flex flex-col gap-1.5">
            <Skeleton className="h-3 w-32" />
            <Skeleton className="h-9 w-full rounded-md" />
            <Skeleton className="h-9 w-full rounded-md" />
            <Skeleton className="h-9 w-full rounded-md" />
          </div>
        </div>
      )}
      {report && (
        <div
          className={`flex flex-col gap-4 transition-opacity duration-200 will-change-[opacity] ${
            contentVisible ? "opacity-100" : "opacity-0"
          }`}
        >
          <p className="text-sm text-muted-foreground">
            {[
              report.total_movies > 0
                ? `${report.matched_movies} of ${report.total_movies} movies matched`
                : null,
              report.total_shows > 0
                ? `${report.matched_shows} of ${report.total_shows} shows matched`
                : null,
              ignored.length > 0 ? `${ignored.length} ignored` : null,
            ]
              .filter(Boolean)
              .join(" · ") || "No movies or shows in this library."}
          </p>

          {movies.length === 0 && shows.length === 0 && (
            <p className="text-sm text-muted-foreground">
              Everything is matched to TMDB{ignored.length > 0 ? " or ignored" : ""}. New files
              picked up by a rescan will show up here until they're matched.
            </p>
          )}

          {section(<Film size={13} />, "Unmatched movies", movies)}
          {section(<Tv size={13} />, "Unmatched shows", shows)}
          {section(<CircleSlash size={13} />, "Ignored", ignored)}
        </div>
      )}
      </div>

      {/* Both stay MOUNTED while closed (open=false) so the shell can play
          their exit; the row is read at apply time. */}
      <TmdbMatchDialog
        open={reviewing?.kind === "movie"}
        onOpenChange={(o) => {
          if (!o) {
            setReviewing(null);
            setReviewingDetail(null);
          }
        }}
        entryId={reviewing?.row.id ?? 0}
        entryTitle={reviewing?.row.title ?? ""}
        entryYear={reviewing?.row.year ?? null}
        currentDetail={reviewingDetail as MovieDetail | null}
        onApplied={applied}
      />
      <TmdbShowMatchDialog
        open={reviewing?.kind === "show"}
        onOpenChange={(o) => {
          if (!o) {
            setReviewing(null);
            setReviewingDetail(null);
          }
        }}
        entryId={reviewing?.row.id ?? 0}
        entryTitle={reviewing?.row.title ?? ""}
        entryYear={reviewing?.row.year ?? null}
        currentDetail={reviewingDetail as ShowDetail | null}
        onApplied={() => {
          if (!reviewing) return;
          const { id, title } = reviewing.row;
            applied();
            // A confirmed show pulls its seasons/episodes — the bulk pass
            // deliberately skips them for unconfirmed shows.
            void (async () => {
              try {
                const toastId = toast.loading(`${title}: fetching seasons…`);
                const result = await fetchShowSeasons(libraryId, id, { seasons: true, episodes: true });
                if (result == null) {
                  toast.dismiss(toastId);
                  return;
                }
                if (result.failed > 0) {
                  toast.error(`${title}: ${result.failed} season fetches failed`, { id: toastId });
                } else {
                  toast.success(`${title}: seasons & episodes updated`, { id: toastId });
                }
                onChanged?.();
                void refresh(); // the banner's season and episode counts
              } catch (e) {
                toast.error(String(e));
              }
            })();
          }}
      />
    </div>
    </>
  );
}

/** The video center as a page body (the sidebar's Metadata row). Per-library
 *  opt-out: the whole video center is TMDB/OMDB-backed, so an opted-out
 *  library gets the notice (with the way back on) instead. */
export function VideoMetadataCenterPage({
  library,
  onChanged,
}: {
  library: Library;
  onChanged?: () => void;
}) {
  const libraryId = library.id;
  const [online, setOnline] = useState<boolean | null>(null);
  useEffect(() => {
    setOnline(null);
    void invoke<Record<string, string>>("get_library_settings", { libraryId })
      .then((ls) => setOnline(ls["online_metadata"] !== "off"))
      .catch(() => setOnline(true));
  }, [libraryId]);
  if (online === null) {
    return (
      <div className="flex flex-1 items-center justify-center">
        <Spinner className="size-6" />
      </div>
    );
  }
  if (!online) {
    return (
      <div className="flex flex-1 flex-col items-center justify-center gap-3 text-center">
        <p className="max-w-md text-sm text-muted-foreground">
          Online metadata is off for this library — nothing here talks to TMDB or OMDB, and
          movies and shows aren’t matched.
        </p>
        <Button
          variant="outline"
          onClick={async () => {
            try {
              await invoke("set_library_setting", {
                libraryId,
                key: "online_metadata",
                value: "on",
              });
              setOnline(true);
            } catch (e) {
              toast.error(String(e));
            }
          }}
        >
          Turn on
        </Button>
      </div>
    );
  }
  return <VideoMetadataCenter key={libraryId} library={library} onChanged={onChanged} />;
}
