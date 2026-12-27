import { useState } from "react";
import { TMDB_TOKEN_SETTING, isTmdbReadToken } from "@/lib/tmdbToken";
import { Sparkles } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Spinner } from "@/components/ui/spinner";
import { fmtEta, useLibraryRuns, type MatchRun, type ScanRun } from "@/hooks/libraryRuns";
import type { Library, TmdbBulkTargets } from "@/types";

/** The in-page faces of a library run (see hooks/libraryRuns): the scan
 *  view that stands in for a library while it's being built, and the banner
 *  that asks about / shows the matching pass above a browsable library. */

/** The matching pass's phases, in the order the backend runs them (see
 *  music_mb::enrich). Artist images are NOT a phase any more — they're a
 *  background job the pass hands off to at its end. */
export const MATCH_STAGES = [
  ["albums", "Matching albums"],
  // Releases of group-matched albums, from the prints (2026-10-20).
  ["releases", "Resolving releases"],
  ["titles", "Applying track titles"],
  ["artist-ids", "Identifying artists"],
  ["artist-credits", "Reading album credits"],
  ["memberships", "Reading band members"],
  ["dates", "Filling release dates"],
  ["artist-search", "Searching artists"],
  // The flush at the end: one scoped rescan over every album the pass
  // matched — re-reading their files (the disk churn), then rebuilding
  // them — and the shape detector after it (their ask, 2026-10-20: the
  // strip used to sit on "Searching artists" through all of it).
  ["apply-read", "Re-reading matched files"],
  ["apply", "Applying matches"],
  ["hints", "Updating suggestions"],
] as const;
/** "finish" = what follows the last album or title: the work over the
 *  library as a whole (removing what is gone, sorting out artists, hearts,
 *  playlists). It has no count; the line under the headline names the step
 *  (their ask, 2026-12-20: the screen sat on the last item through it). */
const SCAN_STAGES = [
  ["read-tags", "Reading tags"],
  ["build", "Building the library"],
  ["finish", "Finishing up"],
] as const;
/** A server library has no files to read: its scan is the server's
 *  catalogue, then the covers it doesn't have yet, then the same build. */
const SERVER_SCAN_STAGES = [
  ["fetch", "Reading the server's catalogue"],
  ["covers", "Fetching covers"],
  ["build", "Building the library"],
  ["finish", "Finishing up"],
] as const;
/** Is this scan a sync from a media server? The run doesn't carry the
 *  library's source — its stages say so. */
function isServerScan(run: ScanRun) {
  return run.phase === "fetch" || run.phase === "covers" || "fetch" in run.sub;
}

/** Segmented progress across a run's stages: one thin segment per stage,
 *  filled as stages finish, the current one pulsing. Finished stages carry
 *  their item count in the segment's hover title. */
function StageBar({
  stages,
  currentKey,
  sub,
  className = "",
}: {
  stages: readonly (readonly [string, string])[];
  currentKey: string | null | undefined;
  sub: Record<string, { done: number; total: number }>;
  className?: string;
}) {
  const currentIdx = stages.findIndex(([k]) => k === currentKey);
  return (
    <div className={`flex gap-1 ${className}`}>
      {stages.map(([key, label], i) => {
        const state =
          currentIdx === -1 ? "pending" : i < currentIdx ? "done" : i === currentIdx ? "current" : "pending";
        const p = sub[key];
        return (
          <span
            key={key}
            title={state === "done" && p ? `${label} · ${p.total}` : label}
            className={`h-1 flex-1 rounded-full ${
              state === "done" ? "bg-primary" : state === "current" ? "animate-pulse bg-primary/60" : "bg-border"
            }`}
          />
        );
      })}
    </div>
  );
}

function stageLine(stages: readonly (readonly [string, string])[], currentKey: string | null | undefined) {
  const idx = stages.findIndex(([k]) => k === currentKey);
  if (idx === -1) return "Starting…";
  return `Stage ${idx + 1} of ${stages.length} · ${stages[idx][1]}`;
}

// ---------------------------------------------------------------------------
// Scan view
// ---------------------------------------------------------------------------

/** Stands in for the library's page while its scan runs. */
export function LibraryScanView({ run }: { run: ScanRun }) {
  const { stopScan } = useLibraryRuns();
  const server = isServerScan(run);
  const stages = server ? SERVER_SCAN_STAGES : SCAN_STAGES;
  // A stage whose total isn't known yet (the server is still listing what
  // it has) shows no count instead of "0/0".
  const phased = run.phase != null && !!run.total;
  const headline =
    run.phase === "read-tags"
      ? "Reading file tags"
      : run.phase === "fetch"
        ? "Reading the server's catalogue"
        : run.phase === "covers"
          ? "Fetching covers"
          : run.phase === "build"
            ? "Building your library"
            : run.phase === "finish"
              ? "Finishing up"
              : "Scanning your library…";
  return (
    <main className="flex flex-1 flex-col items-center justify-center overflow-hidden bg-background px-6 text-center">
      <div className="flex w-full max-w-md flex-col items-center gap-3">
        <Spinner className="size-6" />
        <p className="text-sm font-medium">
          {run.firstScan ? "Creating" : server ? "Refreshing" : "Rescanning"} “{run.name}”
        </p>
        <p className="w-full min-w-0 truncate text-sm">
          {headline}
          {phased ? ` — ${Math.min((run.done ?? 0) + 1, run.total!)}/${run.total}` : ""}
        </p>
        <p className="min-h-4 w-full min-w-0 truncate text-xs text-muted-foreground">
          {run.folder || (server ? "Asking the server what it has…" : "Reading folders…")}
        </p>
        {/* Music scans have two honest halves with known totals; video scans
            emit no phase, so the bar never shows for them. */}
        {Object.keys(run.sub).length > 0 && (
          <div className="w-56">
            <StageBar stages={stages} currentKey={run.phase} sub={run.sub} className="mt-1" />
            <p className="mt-1.5 text-[11px] text-muted-foreground">{stageLine(stages, run.phase)}</p>
          </div>
        )}
        {/* Reading: drive spin-up and file sizes make the pace lurch, so an
            honest placeholder. Building: a known album count at a steady
            cost — the per-phase estimate, once it has enough behind it. */}
        <p className="text-xs text-muted-foreground">
          {run.etaSecs != null
            ? fmtEta(run.etaSecs)
            : run.phase === "finish"
              ? "nearly done"
              : "indeterminate time remaining"}
        </p>
        {/* Rescans stop safely: the read phase writes nothing and the build
            phase stops between artists — a later rescan completes the rest.
            A stopped CREATE leaves the library resumable from the sidebar. */}
        <Button
          variant="outline"
          size="sm"
          className="mt-1"
          disabled={run.stopRequested}
          onClick={() => void stopScan(run.libraryId)}
        >
          {run.stopRequested ? "Stopping…" : run.firstScan ? "Stop & finish later" : server ? "Stop refresh" : "Stop rescan"}
        </Button>
      </div>
    </main>
  );
}

// ---------------------------------------------------------------------------
// Match banner
// ---------------------------------------------------------------------------

/** The running pass's detail — stage bar, sweep, Skip remaining — at
 *  the top of the library's Metadata page (where the sidebar line leads). */
export function MatchRunStrip({ libraryId, className }: { libraryId: string; className?: string }) {
  const { runFor } = useLibraryRuns();
  const run = runFor(libraryId);
  if (run?.kind !== "match") return null;
  return <MatchRunning run={run} className={className} />;
}

function bannerClass(extra = "") {
  return `flex flex-col gap-2 border-b border-primary/25 bg-primary/5 px-4 py-2 ${extra}`;
}

/** TMDB matching for a video library: the pass checkboxes + request estimate,
 *  at the top of its Metadata page. Up for as long as a movie or show is
 *  unmatched and not ignored (user's call, 2026-12-26 — it used to come up
 *  only after a scan). `afterScan` is that post-scan question still being
 *  open: with everything matched it still offers the elective work (seasons,
 *  episodes, ratings), and can be declined. The run itself is the shared
 *  engine (tmdbMatchEngine), hosted by the controller; the host fetches
 *  `targets` and `settings`, so the counts follow its matches and ignores. */
export function VideoMatchBanner({
  library,
  targets,
  settings,
  afterScan,
  className = "",
}: {
  library: Library;
  targets: TmdbBulkTargets;
  settings: Record<string, string>;
  afterScan: boolean;
  className?: string;
}) {
  const { startMatch, skipMatch } = useLibraryRuns();
  const [busy, setBusy] = useState<"start" | "skip" | null>(null);
  const savedToken = settings[TMDB_TOKEN_SETTING]?.trim() ?? "";
  // "wrong" = something is saved, but it isn't the long token.
  const token = !savedToken ? "none" : isTmdbReadToken(savedToken) ? "ok" : "wrong";
  const omdbEnabled = settings["omdb_enabled"] === "true" && Boolean(settings["omdb_api_key"]?.trim());
  const rtEnabled = settings["rt_scraper_enabled"] === "true";
  const [doMovies, setDoMovies] = useState(true);
  const [doShows, setDoShows] = useState(true);
  const [doSeasons, setDoSeasons] = useState(true);
  const [doEpisodes, setDoEpisodes] = useState(true);
  const [doWebisodes, setDoWebisodes] = useState(false);
  const [doRatings, setDoRatings] = useState(false);

  const unmatchedShows = targets.shows.filter((s) => !s.tmdb_id);
  const matchableShowIds = new Set(
    targets.shows.filter((s) => s.tmdb_id != null || doShows).map((s) => s.id),
  );
  const seasonsNeeding = targets.seasons.filter(
    (se) => !se.season_done && matchableShowIds.has(se.show_id),
  );
  const episodeSeasonsNeeding = targets.seasons.filter(
    (se) => !se.episodes_done && matchableShowIds.has(se.show_id),
  );
  const eligibleWebisodeShows = targets.webisodes.filter((w) => matchableShowIds.has(w.show_id));
  const ratingsCount = targets.all_movies.length + targets.all_shows.length;

  const unmatched = targets.movies.length + unmatchedShows.length;
  const elective =
    seasonsNeeding.length +
    episodeSeasonsNeeding.length +
    eligibleWebisodeShows.length +
    (omdbEnabled ? ratingsCount : 0);
  if (unmatched === 0 && !(afterScan && elective > 0)) return null;

  const workCount =
    (doMovies ? targets.movies.length : 0) +
    (doShows ? unmatchedShows.length : 0) +
    (doSeasons ? seasonsNeeding.length : 0) +
    (doEpisodes ? episodeSeasonsNeeding.length : 0) +
    (doWebisodes ? eligibleWebisodeShows.length : 0) +
    (doRatings ? ratingsCount : 0);
  const apiHits =
    (doMovies ? targets.movies.length * 2 : 0) +
    (doShows ? unmatchedShows.length * 2 : 0) +
    (doSeasons ? seasonsNeeding.length : 0) +
    (doEpisodes ? episodeSeasonsNeeding.length : 0) +
    (doWebisodes ? eligibleWebisodeShows.length : 0) +
    (doRatings ? ratingsCount * (rtEnabled ? 3 : 1) : 0);
  const canStart = token === "ok" && workCount > 0;

  const box = (label: string, count: number, checked: boolean, onChange: (v: boolean) => void, note?: string) => {
    const inert = count === 0;
    return (
      <label
        className={`flex items-center gap-2 rounded-md border border-border px-2 py-1 text-xs ${
          inert ? "cursor-not-allowed opacity-50" : "cursor-pointer hover:bg-accent/40"
        }`}
      >
        <Checkbox checked={checked && !inert} onCheckedChange={(v) => onChange(v === true)} disabled={inert} />
        <span className={count === 0 ? "text-muted-foreground" : ""}>{label}</span>
        <span className="text-muted-foreground">
          {count}
          {note ? ` ${note}` : ""}
        </span>
      </label>
    );
  };

  return (
    <div className={bannerClass(className)}>
      <div className="flex items-center gap-3">
        <Sparkles size={14} className="shrink-0 text-primary" />
        <div className="min-w-0 flex-1">
          <p className="text-sm font-medium">Match against TMDB</p>
          <p className="text-xs text-muted-foreground">
            Fills in posters, plots, cast, genres and more. Only confident matches are applied
            automatically; anything ambiguous is set aside for your review. Estimated API
            requests: <span className="font-medium text-foreground">{apiHits}</span>
          </p>
          {token !== "ok" && (
            <p className="mt-1 text-xs text-destructive">
              {token === "none"
                ? "No TMDB API token configured. Add one in Settings first."
                : "The TMDB key in Settings isn't the long API Read Access Token. Replace it there first."}
            </p>
          )}
        </div>
        {unmatched === 0 && (
          <Button
            size="sm"
            variant="outline"
            className="h-7 shrink-0 text-xs"
            disabled={busy !== null}
            onClick={async () => {
              setBusy("skip");
              await skipMatch(library.id);
            }}
          >
            {busy === "skip" ? <Spinner className="size-3.5" /> : "Not now"}
          </Button>
        )}
        <Button
          size="sm"
          className="h-7 shrink-0 text-xs"
          disabled={busy !== null || !canStart}
          onClick={async () => {
            setBusy("start");
            await startMatch(library, {
              total: workCount,
              cfg: {
                targets,
                doMovies,
                doShows,
                doSeasons,
                doEpisodes,
                doWebisodes,
                doRatings,
                unmatchedShows,
                seasonsNeeding,
                episodeSeasonsNeeding,
                eligibleWebisodeShows,
              },
            });
            setBusy(null);
          }}
        >
          {busy === "start" ? <Spinner className="size-3.5" /> : "Start matching"}
        </Button>
      </div>
      <div className="flex flex-wrap gap-2 pl-7">
        {box("Movies", targets.movies.length, doMovies, setDoMovies, "unmatched")}
        {box("TV shows", unmatchedShows.length, doShows, (v) => {
          setDoShows(v);
          if (!v) {
            setDoSeasons(false);
            setDoEpisodes(false);
            setDoWebisodes(false);
          }
        }, "unmatched")}
        {box("Seasons", seasonsNeeding.length, doSeasons, setDoSeasons, "to fetch")}
        {box("Episodes", episodeSeasonsNeeding.length, doEpisodes, setDoEpisodes, "season fetches")}
        {omdbEnabled && box("Ratings", ratingsCount, doRatings, setDoRatings, "titles")}
        {targets.webisodes.length > 0 &&
          box("Webisodes", eligibleWebisodeShows.length, doWebisodes, setDoWebisodes, "shows (fuzzy)")}
      </div>
    </div>
  );
}

/** Full-bleed strip, as tall as its content; `className` carries the host's
 *  negative margins so it runs edge to edge of the section it tops. */
function MatchRunning({ run, className = "" }: { run: MatchRun; className?: string }) {
  const { skipMatch } = useLibraryRuns();
  // Two-step skip: the button is one click away from abandoning a long pass.
  const [confirmSkip, setConfirmSkip] = useState(false);
  const p = run.progress;
  const music = run.format === "music";
  const headline = !music
    ? "Matching against TMDB"
    : p?.phase === "artist-ids"
      ? "Identifying artists from matched albums"
      : p?.phase === "memberships"
        ? "Reading band members on MusicBrainz"
      : p?.phase === "artist-credits"
        ? "Reading album credits on MusicBrainz"
        : p?.phase === "dates"
          ? "Fetching original release dates"
          : p?.phase === "releases"
            ? "Resolving releases from fingerprints"
          : p?.phase === "titles"
            ? "Applying track titles from matched releases"
            : p?.phase === "artist-search"
              ? "Searching artists on MusicBrainz"
              : p?.phase === "apply-read"
                ? "Re-reading the matched albums' files"
                : p?.phase === "apply"
                  ? "Applying matches to the library"
                  : p?.phase === "hints"
                    ? "Updating combine suggestions"
                    : "Matching against MusicBrainz";
  return (
    <div className={`flex flex-col gap-2 bg-primary/5 px-4 py-2 ${className}`}>
      <div className="flex items-center gap-3">
        <Spinner className="size-3.5 shrink-0 text-primary" />
        <div className="min-w-0 flex-1">
          <p className="truncate text-sm font-medium">
            {headline}
            {p ? ` — ${Math.min(p.done + 1, p.total)}/${p.total}` : "…"}
            {music && run.sweep != null && (
              <span className="ml-2 text-xs font-normal text-muted-foreground">
                sweep {run.sweep} of up to 3
              </span>
            )}
            {run.retrying && (
              <span className="ml-2 text-xs font-normal text-muted-foreground">retrying what failed</span>
            )}
            {/* Live: requests that failed so far — the queue banner lists
                them once the pass ends. "Will be retried" without saying
                when (their call, 2026-12-24): at the stage's end, on a later
                sweep or on a later pass. */}
            {music && run.failed > 0 && (
              <span className="ml-2 text-xs font-normal text-red-300">
                {run.failed} failed · will be retried
              </span>
            )}
          </p>
          {run.pausedFor != null ? (
            <p className="truncate text-xs text-primary">
              MusicBrainz is overloaded, trying again{" "}
              {run.pausedFor === 0
                ? "now…"
                : `in ${run.pausedFor} ${run.pausedFor === 1 ? "minute" : "minutes"}`}
            </p>
          ) : (
            <p className="truncate text-xs text-muted-foreground">
              {p?.name ?? "Starting…"}
              {p?.etaSecs != null ? ` · ${fmtEta(p.etaSecs)}` : ""}
            </p>
          )}
        </div>
        {music && (
          // A column centred on the row, so the bar + two-line label sit
          // level with the headline + byline beside them.
          <div className="hidden w-40 shrink-0 md:flex md:flex-col md:justify-center">
            <StageBar stages={MATCH_STAGES} currentKey={p?.phase} sub={run.sub} />
            {/* Wraps to two lines, never an ellipsis (their call, 2026-10-20).
                Plain wrapping capped at two line-heights — the line-clamp box
                left slack under the text and threw the cluster off centre. */}
            <p className="mt-1 max-h-[2lh] overflow-hidden text-[10px] leading-tight text-muted-foreground">
              {stageLine(MATCH_STAGES, p?.phase)}
            </p>
          </div>
        )}
        {run.skipRequested ? (
          <Button variant="outline" size="sm" disabled className="h-7 shrink-0 gap-1.5 text-xs">
            <Spinner className="size-3" />
            Skipping…
          </Button>
        ) : confirmSkip ? (
          <div className="flex shrink-0 items-center gap-2">
            <span className="text-xs text-muted-foreground">Skip the rest?</span>
            <Button variant="outline" size="sm" className="h-7 text-xs" onClick={() => setConfirmSkip(false)}>
              Keep going
            </Button>
            <Button
              size="sm"
              className="h-7 text-xs"
              onClick={() => {
                setConfirmSkip(false);
                void skipMatch(run.libraryId);
              }}
            >
              Skip remaining
            </Button>
          </div>
        ) : (
          <Button variant="outline" size="sm" className="h-7 shrink-0 text-xs" onClick={() => setConfirmSkip(true)}>
            Skip remaining
          </Button>
        )}
      </div>
    </div>
  );
}
