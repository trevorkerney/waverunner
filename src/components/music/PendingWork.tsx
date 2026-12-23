import { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { Button } from "../ui/button";
import { useLibraryRuns } from "@/hooks/libraryRuns";
import { useBackgroundJobs } from "@/lib/backgroundJobs";
import { useMbHidden } from "@/lib/mbVisibility";
import { RefreshCw, Sparkles, TriangleAlert } from "lucide-react";

/** The deferred-work queue a music library carries: applied matches a
 *  MATCHING PASS cashes in (stamping the artists their credits prove), plus
 *  what the pass will look at on its own. (Edits, splits and combines apply
 *  on the spot since the tag layer — nothing waits on a rescan any more.)
 *  The metadata center's banner is the full view; these pieces are the
 *  outside-the-center layer — a sidebar badge (ambient) and a library-page
 *  strip (actionable) — so queued work is never invisible. */

/** An applied match a matching pass has yet to cash in. */
export interface PendingPassRow {
  id: number;
  target: string;
  label: string;
  batch_id: number | null;
}

/** Anything that changes the queue announces it with this so every
 *  badge/strip refetches without prop threading. */
export function notifyPendingWorkChanged() {
  window.dispatchEvent(new Event("waverunner:pending-work-changed"));
}

/** What the next pass will do besides the queue rows: albums MusicBrainz
 *  has never been asked about (plus retry-eligible ones) and artists whose
 *  identity matched evidence can derive. Each bucket counts as ONE queued
 *  item — the banner lists it as one line. Zero when online metadata is off
 *  for the library (the pass won't run). */
export interface PendingPassBuckets {
  uncheckedAlbums: number;
  uncheckedArtists: number;
  /** Items whose last request failed — the pass retries them, and they
   *  stay listed until one goes through (or is settled by hand). */
  failedRequests: number;
  /** Not-found / uncertain albums whose tracks' fingerprints have answered
   *  since the pass last heard them — the next pass re-examines them. */
  fingerprintAlbums: number;
}

/** One item whose MusicBrainz request failed on its last try (user's call,
 *  2026-09-27: failures are said, listed, and retried by the next pass —
 *  never silently, never on their own). */
export interface FetchFailureRow {
  kind: string;
  target: string;
  label: string;
  phase: string;
  error: string;
  /** Passes in a row it has failed. */
  attempts: number;
  last_failed_at: string;
}

/** The one number every surface shows for the pass: queue rows + one per
 *  non-empty bucket. */
export function passItemCount(pass: PendingPassRow[], buckets: PendingPassBuckets): number {
  return (
    pass.length +
    (buckets.uncheckedAlbums > 0 ? 1 : 0) +
    (buckets.uncheckedArtists > 0 ? 1 : 0) +
    (buckets.failedRequests > 0 ? 1 : 0) +
    (buckets.fingerprintAlbums > 0 ? 1 : 0)
  );
}

export function passItemsLabel(n: number): string {
  return `${n} ${n === 1 ? "item" : "items"} queued for the next matching pass`;
}

const NO_BUCKETS: PendingPassBuckets = {
  uncheckedAlbums: 0,
  uncheckedArtists: 0,
  failedRequests: 0,
  fingerprintAlbums: 0,
};

interface PendingSnapshot {
  pass: PendingPassRow[];
  buckets: PendingPassBuckets;
  failures: FetchFailureRow[];
  /** Online metadata is on for the library. */
  online: boolean;
}

/** One fetch per library at a time, shared by every hook instance. The
 *  sidebar badge, the library strip and the metadata page all listen to the
 *  same events, so they all refetch in the same tick — three copies of four
 *  round-trips each, parsed on the main thread, for one answer. Joiners
 *  await the in-flight promise instead. */
const inflight = new Map<string, Promise<PendingSnapshot>>();

/** Last snapshot per library. An instance mounting for a library seen
 *  before renders from this in its FIRST commit and refetches behind it —
 *  otherwise the banner lands one round-trip after the page and shoves the
 *  content down. The sidebar badges fetch every music library at startup,
 *  so by the time a page opens, its library is usually already here. */
const lastSnapshot = new Map<string, PendingSnapshot>();

function fetchPending(libraryId: string): Promise<PendingSnapshot> {
  const running = inflight.get(libraryId);
  if (running) return running;
  const p = (async () => {
    const [pass, ms, ls, failures] = await Promise.all([
      invoke<PendingPassRow[]>("get_pending_pass", { libraryId }),
      invoke<{
        unchecked: number;
        unchecked_artists: number;
        failed_requests: number;
        fingerprint_albums: number;
      }>("music_match_state", { libraryId }),
      invoke<Record<string, string>>("get_library_settings", { libraryId }),
      invoke<FetchFailureRow[]>("get_fetch_failures", { libraryId }),
    ]);
    const online = ls["online_metadata"] !== "off";
    const snap: PendingSnapshot = {
      pass,
      buckets: online
        ? {
            uncheckedAlbums: ms.unchecked,
            uncheckedArtists: ms.unchecked_artists,
            failedRequests: ms.failed_requests,
            fingerprintAlbums: ms.fingerprint_albums ?? 0,
          }
        : NO_BUCKETS,
      failures: online ? failures : [],
      online,
    };
    lastSnapshot.set(libraryId, snap);
    return snap;
  })();
  inflight.set(libraryId, p);
  p.finally(() => {
    if (inflight.get(libraryId) === p) inflight.delete(libraryId);
  }).catch(() => {});
  return p;
}

/** The pass queue, live: fetched on mount (a few cheap queries) and again on
 *  every event that can change it. The metadata center's banners read from
 *  here too, so the badge, the strip and the banners always agree — and the
 *  banners don't wait on the center's slow review fetch. */
export function usePendingWork(libraryId: string | null) {
  const cached = libraryId ? lastSnapshot.get(libraryId) : undefined;
  const [pass, setPass] = useState<PendingPassRow[]>(() => cached?.pass ?? []);
  const [buckets, setBuckets] = useState<PendingPassBuckets>(() => cached?.buckets ?? NO_BUCKETS);
  const [failures, setFailures] = useState<FetchFailureRow[]>(() => cached?.failures ?? []);
  const [online, setOnline] = useState(() => cached?.online ?? false);
  const refetch = useCallback(async () => {
    if (!libraryId) {
      setPass([]);
      setBuckets(NO_BUCKETS);
      setFailures([]);
      setOnline(false);
      return;
    }
    // A library switch on a mounted instance: show its last snapshot now,
    // not the previous library's rows until the fetch lands.
    const known = lastSnapshot.get(libraryId);
    if (known) {
      setPass(known.pass);
      setBuckets(known.buckets);
      setFailures(known.failures);
      setOnline(known.online);
    }
    try {
      const snap = await fetchPending(libraryId);
      setPass(snap.pass);
      setBuckets(snap.buckets);
      setFailures(snap.failures);
      setOnline(snap.online);
    } catch {
      // Library mid-delete or backend busy — keep the last known state.
    }
  }, [libraryId]);
  useEffect(() => {
    void refetch();
    const onDom = () => void refetch();
    // Mutating sites dispatch pending-work-changed; rescans announce through
    // library-rescanned; applies/unmatches/undos and pass completion all emit
    // music-enrich-done from the backend; scan-state end covers rescans.
    window.addEventListener("waverunner:pending-work-changed", onDom);
    window.addEventListener("waverunner:library-rescanned", onDom);
    const unEnrich = listen("music-enrich-done", () => void refetch());
    const unScan = listen<{ state: string }>("scan-state", (e) => {
      if (e.payload.state !== "started") void refetch();
    });
    // Fingerprints coming in can add albums to look at again.
    const unPrints = listen("acoustid-done", () => void refetch());
    return () => {
      window.removeEventListener("waverunner:pending-work-changed", onDom);
      window.removeEventListener("waverunner:library-rescanned", onDom);
      unEnrich.then((fn) => fn());
      unScan.then((fn) => fn());
      unPrints.then((fn) => fn());
    };
  }, [refetch]);
  return { pass, buckets, failures, online, passItems: passItemCount(pass, buckets), refetch };
}

/** Where a library stands before its matching pass (src-tauri/src/
 *  pass_gate.rs). No pass runs while a track has yet to be fingerprinted or
 *  a combine suggestion to be answered (their call, 2026-12-22): the backend
 *  refuses it, and the buttons and sentences around one go by this. */
export interface PassSteps {
  /** Tracks never fingerprinted. */
  tracks_left: number;
  /** The fingerprint job is on. */
  fingerprinting: boolean;
  /** Combine suggestions neither combined nor dismissed. */
  combines: number;
  /** A combine is running, or waiting its turn. */
  combining: boolean;
  /** A pass is queued: it starts by itself once nothing is left to wait for. */
  queued: boolean;
  /** What a pass waits for, worded to follow "can't be run until" or "starts
   *  by itself once". Null: nothing — it can run. */
  waiting_for: string | null;
}

/** Last answer per library, so a page opening again decides in its first
 *  commit instead of growing a button a round-trip later. */
const lastSteps = new Map<string, PassSteps>();

/** The steps before the pass, live: fetched on mount and again on every
 *  event that can change them, and only while `enabled` (a strip with
 *  nothing to show asks nothing). Null until the first answer. */
export function usePassSteps(libraryId: string, enabled = true) {
  const [answer, setAnswer] = useState<{ libraryId: string; steps: PassSteps } | null>(null);
  // Only the newest question's answer counts: several events land together.
  const asked = useRef(0);
  const refetch = useCallback(async () => {
    const mine = ++asked.current;
    try {
      const steps = await invoke<PassSteps>("music_pass_steps", { libraryId });
      if (mine !== asked.current) return;
      lastSteps.set(libraryId, steps);
      setAnswer({ libraryId, steps });
    } catch {
      // Library mid-delete or backend busy — keep the last known state.
    }
  }, [libraryId]);
  // The jobs a pass waits for, by id: the fingerprinting, and anything
  // holding albums (a combine). One starting or ending asks again; their
  // progress ticks don't.
  const jobs = useBackgroundJobs();
  const jobsKey = jobs
    .filter(
      (j) =>
        j.library_id === libraryId &&
        (j.kind === "acoustid-fingerprint" || (j.album_ids ?? []).length > 0),
    )
    .map((j) => j.id)
    .join("|");
  useEffect(() => {
    if (enabled) void refetch();
  }, [enabled, refetch, jobsKey]);
  useEffect(() => {
    if (!enabled) return;
    const again = () => void refetch();
    window.addEventListener("waverunner:pending-work-changed", again);
    window.addEventListener("waverunner:library-rescanned", again);
    const unEnrich = listen("music-enrich-done", again);
    const unScan = listen<{ state: string }>("scan-state", (e) => {
      if (e.payload.state !== "started") again();
    });
    const unPrints = listen("acoustid-done", again);
    return () => {
      // An answer still on its way is for nobody.
      asked.current++;
      window.removeEventListener("waverunner:pending-work-changed", again);
      window.removeEventListener("waverunner:library-rescanned", again);
      unEnrich.then((fn) => fn());
      unScan.then((fn) => fn());
      unPrints.then((fn) => fn());
    };
  }, [enabled, refetch]);
  /** Queue the pass behind what it waits for, or take it off the queue. */
  const queuePass = useCallback(
    async (queued: boolean) => {
      await invoke("music_queue_pass", { libraryId, queued });
      await refetch();
    },
    [libraryId, refetch],
  );
  // Another library's answer (the strip stays mounted across a switch)
  // is no answer for this one.
  const steps = answer?.libraryId === libraryId ? answer.steps : (lastSteps.get(libraryId) ?? null);
  return { steps, queuePass };
}

/** The sidebar's Metadata row's ONE attention slot: matches waiting on a
 *  matching pass (gold triangle; music). Opens the metadata center — the
 *  full picture lives there. Silent when nothing applies. (A span, not a
 *  button: the row itself renders as a button and buttons can't nest —
 *  same trick as the row's chevron.) */
export function LibraryAttentionBadge({
  libraryId,
  format,
}: {
  libraryId: string;
  format: string;
}) {
  // Only music carries the pass queue; other formats skip the fetch.
  const { passItems } = usePendingWork(format === "music" ? libraryId : null);
  if (passItems === 0) return null;
  return (
    // h-5 matches the row's one-line text height (the same trick its chevron
    // uses), so the icon centers on the title's first line even when a long
    // library name wraps in the items-start row.
    <span
      onClick={(e) => {
        e.stopPropagation();
        window.dispatchEvent(
          new CustomEvent("waverunner:open-music-center", { detail: { libraryId } }),
        );
      }}
      title={`${passItemsLabel(passItems)} — open Metadata`}
      // No hover treatment: it's a status mark that happens to be
      // clickable, not a button — the row it sits in already highlights.
      className="flex h-5 w-5 shrink-0 cursor-pointer items-center justify-center text-primary"
    >
      <TriangleAlert size={13} />
    </span>
  );
}

/** The actionable layer: a one-line strip under the library's toolbar naming
 *  the pass queue, with the action it wants. */
export function PendingWorkStrip({ libraryId }: { libraryId: string }) {
  const { passItems: passItemsAll, online } = usePendingWork(libraryId);
  // "Show MusicBrainz outside this page" off: the matching-pass queue is
  // MusicBrainz work, so it stays on the Metadata page.
  const mbHidden = useMbHidden(libraryId);
  const passItems = mbHidden ? 0 : passItemsAll;
  // A running pass IS the queue being worked — the strip would sit there
  // still saying "waiting" (the queue only clears when the pass lands),
  // reading as if the click did nothing. The Metadata page shows the pass.
  const { runs } = useLibraryRuns();
  const passRunning = runs[libraryId]?.kind === "match";
  const shown = !passRunning && passItems > 0;
  // The pass is offered from here only once it can run (their call,
  // 2026-12-22): what it waits for is dealt with on the Metadata page, where
  // Review leads. Not offered until the answer is in, so the button never
  // shows and then leaves.
  const { steps } = usePassSteps(libraryId, shown);
  const passReady = online && steps != null && steps.waiting_for === null;
  if (!shown) return null;
  // App's run controller starts the pass; its progress lives on the Metadata
  // page, so the click goes there too — otherwise it starts silently behind
  // whatever page this strip is on.
  const runPass = () => {
    window.dispatchEvent(
      new CustomEvent("waverunner:open-music-center", { detail: { libraryId } }),
    );
    window.dispatchEvent(
      new CustomEvent("waverunner:open-match", { detail: { libraryId } }),
    );
  };
  return (
    <div className="flex items-center gap-3 border-b border-primary/25 bg-primary/5 px-4 py-1.5">
      {/* Pass-waiting = the running pass's palette (primary tint, primary
          icon, plain text), so the two read as one thing. */}
      <TriangleAlert size={13} className="shrink-0 text-primary" />
      <p className="min-w-0 flex-1 truncate text-xs">{passItemsLabel(passItems)}</p>
      {passReady && (
        <Button
          size="sm"
          variant="outline"
          className="h-6 shrink-0 gap-1.5 px-2 text-xs"
          onClick={runPass}
        >
          <RefreshCw size={12} />
          Run matching pass
        </Button>
      )}
      <button
        type="button"
        className="shrink-0 text-xs text-muted-foreground underline underline-offset-2 hover:text-foreground"
        onClick={() =>
          window.dispatchEvent(
            new CustomEvent("waverunner:open-music-center", { detail: { libraryId } }),
          )
        }
      >
        <Sparkles size={12} className="mr-1 inline -translate-y-px" />
        Review
      </button>
    </div>
  );
}
