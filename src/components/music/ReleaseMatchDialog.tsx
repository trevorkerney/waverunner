import { useEffect, useMemo, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { openUrl } from "@tauri-apps/plugin-opener";
import { ChevronDown, ChevronRight, Search } from "lucide-react";
import {
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  useContentSwap,
} from "../ui/dialog";
import { Button } from "../ui/button";
import { Input } from "../ui/input";
import { Spinner } from "../ui/spinner";
import { FadeIn, SkeletonRows } from "../ui/skeleton";
import { toast } from "@/lib/toast";
import { GroupReleaseBrowser, type GroupRelease } from "./GroupReleaseBrowser";
import { useMbBusy } from "./MbBusy";
import { fmtTrackTime } from "./musicQueue";

/** Match-driven combine (user's ask, 2026-10-18): a set of albums that are
 *  really ONE MusicBrainz release — a box ripped per disc, an album split by
 *  its tags. The picker is the match dialog's (user's call, 2026-10-19):
 *  search release GROUPS (a pasted group or release id/URL resolves
 *  directly), then the group's releases in the same browser the album page
 *  uses. The backend then places every track on the release's media by
 *  title and length (the matcher's own witnesses) and reports the plan;
 *  each album opens into its track-by-track mapping, and a track the
 *  solver couldn't place is put on one of the release's free slots by hand
 *  (the user confirming the slot, as Accept does on the differ page).
 *  Confirming combines the albums with the disc and track numbers the
 *  release gives them, then pins it — which pairs every track by
 *  construction. Nothing is written before the confirmation. */

/** A row of the group search — mirrors MatchDialog's MbCandidateRow. */
interface MbCandidateRow {
  /** "release-group" names the album; "release" (a pasted release id) one pressing. */
  kind: string;
  mbid: string;
  title: string;
  subtitle: string;
  detail: string | null;
  score: number;
  en_name: string | null;
}

interface PlanTrack {
  track_id: number;
  title: string;
  own_disc: number;
  number: number;
  runtime_secs: number | null;
  disc: number | null;
  position: number | null;
  mb_title: string | null;
  mb_length_ms: number | null;
  /** Placed by length alone on the one slot left for it (the title
   *  drifted) — shown in gold, rejectable; confirmed at its slot after the
   *  pin, as Accept does on the differ page. */
  likely: boolean;
  reason: string | null;
}

interface PlanAlbum {
  album_id: number;
  title: string;
  credit: string | null;
  track_count: number;
  placed: number;
  media: number[];
  tracks: PlanTrack[];
}

interface PlanMedium {
  disc: number;
  title: string | null;
  track_count: number;
  filled: number;
}

interface TrackSlot {
  track_id: number;
  disc_no: number;
  track_no: number;
}

interface FreeSlot {
  disc: number;
  position: number;
  title: string;
  length_ms: number | null;
}

interface ReleasePlan {
  release_id: string;
  release_title: string | null;
  group_title: string | null;
  date: string | null;
  album_artist: string | null;
  media: PlanMedium[];
  albums: PlanAlbum[];
  unplaced: number;
  ok: boolean;
  slots: TrackSlot[];
  free_slots: FreeSlot[];
}

/** Slots the user put tracks on themselves, by track id. */
type Manual = Record<number, FreeSlot>;

type Step = "groups" | "releases" | "plan";

const ranges = (nums: number[]) => {
  const out: string[] = [];
  let i = 0;
  while (i < nums.length) {
    let j = i;
    while (j + 1 < nums.length && nums[j + 1] === nums[j] + 1) j++;
    out.push(j > i ? `${nums[i]}–${nums[j]}` : `${nums[i]}`);
    i = j + 1;
  }
  return out.join(", ");
};

const norm = (s: string) => s.toLowerCase().replace(/[^\p{L}\p{N}]+/gu, "");
const fmtMs = (ms: number | null) => (ms == null ? "–:––" : fmtTrackTime(Math.round(ms / 1000)));
const deltaMs = (secs: number | null, ms: number | null) =>
  secs == null || ms == null ? null : Math.abs(secs * 1000 - ms);
/** The matcher's windows: within 5s is agreement, past 15s a veto. */
const LOOSE_MS = 5000;
const VETO_MS = 15000;

/** The plan as it stands with the user's say folded in: their own
 *  placements, and the likely placements they set aside. */
function effectivePlan(plan: ReleasePlan, manual: Manual, rejected: Set<number>) {
  const byHand = new Set(Object.values(manual).map((m) => `${m.disc}:${m.position}`));
  const setAside: FreeSlot[] = [];
  const albums = plan.albums.map((a) => {
    const tracks = a.tracks.map((t) => {
      const m = manual[t.track_id];
      if (m) {
        return { ...t, disc: m.disc, position: m.position, mb_title: m.title, mb_length_ms: m.length_ms, likely: false, reason: null, byHand: true };
      }
      if (t.likely && rejected.has(t.track_id) && t.disc != null && t.position != null) {
        setAside.push({ disc: t.disc, position: t.position, title: t.mb_title ?? "", length_ms: t.mb_length_ms });
        return {
          ...t,
          disc: null,
          position: null,
          mb_title: null,
          mb_length_ms: null,
          likely: false,
          reason: "set aside — it was placed by length alone",
          byHand: false,
        };
      }
      return { ...t, byHand: false };
    });
    const placed = tracks.filter((t) => t.disc != null).length;
    const likely = tracks.filter((t) => t.disc != null && t.likely).length;
    const media = [...new Set(tracks.map((t) => t.disc).filter((d): d is number => d != null))].sort((x, y) => x - y);
    return { ...a, tracks, placed, likely, media };
  });
  const free = [...plan.free_slots, ...setAside]
    .filter((s) => !byHand.has(`${s.disc}:${s.position}`))
    .sort((x, y) => x.disc - y.disc || x.position - y.position);
  const unplaced = albums.reduce((n, a) => n + (a.track_count - a.placed), 0);
  const ok = unplaced === 0 && albums.every((a) => a.media.length > 0);
  const media = plan.media.map((m) => ({
    ...m,
    filled:
      m.filled +
      Object.values(manual).filter((x) => x.disc === m.disc).length -
      setAside.filter((x) => x.disc === m.disc).length,
  }));
  const slots: TrackSlot[] = [
    ...plan.slots.filter((s) => !rejected.has(s.track_id) || manual[s.track_id]),
    ...Object.entries(manual).map(([id, m]) => ({ track_id: Number(id), disc_no: m.disc, track_no: m.position })),
  ];
  // Slots the pin won't pair on its own (no title witness): confirmed
  // after the match, as Accept does.
  const forced: [number, number][] = albums.flatMap((a) =>
    a.tracks
      .filter((t) => t.disc != null && t.position != null && (t.likely || t.byHand))
      .map((t) => [t.disc!, t.position!] as [number, number]),
  );
  return { albums, unplaced, ok, media, free, slots, forced };
}

/** The combine-info read, as far as this dialog needs it. */
interface PickInfo {
  id: number;
  artist: string | null;
  track_count: number;
  editions: { discs: { disc_no: number; tracks: { track_no: number | null }[] }[] }[];
}

/** How many discs the picks really are. Files that claim one place (every
 *  film of a box tagged disc 1) are different discs; files that share a disc
 *  number and fill different places (one disc split into several albums by
 *  its tags) are the same one. So: for each disc number, the most times any
 *  one of its track numbers is taken. */
function countDiscs(info: PickInfo[]): number {
  const takenBy = new Map<number, Map<number | null, number>>();
  for (const edition of info.flatMap((a) => a.editions)) {
    for (const d of edition.discs) {
      const taken = takenBy.get(d.disc_no) ?? new Map<number | null, number>();
      for (const n of new Set(d.tracks.map((t) => t.track_no))) taken.set(n, (taken.get(n) ?? 0) + 1);
      takenBy.set(d.disc_no, taken);
    }
  }
  return [...takenBy.values()].reduce((n, taken) => n + Math.max(1, ...taken.values()), 0);
}

export function ReleaseMatchDialog({
  open,
  libraryId,
  picked,
  onOpenChange,
  onDone,
}: {
  open: boolean;
  libraryId: string | null;
  picked: { id: number; title: string }[];
  onOpenChange: (open: boolean) => void;
  /** The combine and the match landed: the host drops the selection and
   *  refreshes the grid. */
  onDone: () => void;
}) {
  const [step, setStep] = useState<Step>("groups");
  const [query, setQuery] = useState("");
  const [artist, setArtist] = useState("");
  const [results, setResults] = useState<MbCandidateRow[] | null>(null);
  const [searching, setSearching] = useState(false);
  const [searchKey, setSearchKey] = useState(0);
  const [group, setGroup] = useState<{ id: string; title: string } | null>(null);
  const [groupReleases, setGroupReleases] = useState<GroupRelease[] | null>(null);
  const [loadingReleases, setLoadingReleases] = useState(false);
  const [chosen, setChosen] = useState<{ id: string; title: string } | null>(null);
  const [plan, setPlan] = useState<ReleasePlan | null>(null);
  const [planning, setPlanning] = useState(false);
  const [applying, setApplying] = useState(false);
  // The user's own placements and which albums are open to their tables.
  const [manual, setManual] = useState<Manual>({});
  const [rejected, setRejected] = useState<Set<number>>(() => new Set());
  const [expanded, setExpanded] = useState<Set<number>>(() => new Set());
  // What the picks hold, to set against the releases' own counts (user's
  // ask, 2026-10-19; discs instead of albums 2026-12-23): from the same
  // combine-info read that seeds the artist.
  const [ours, setOurs] = useState<{ discs: number; tracks: number } | null>(null);
  const mbBusy = useMbBusy();
  const { shown, visible } = useContentSwap(step);
  const busy = searching || planning || applying;
  const eff = useMemo(() => (plan ? effectivePlan(plan, manual, rejected) : null), [plan, manual, rejected]);

  const runSearch = async (q: string, a: string) => {
    if (!q.trim()) return;
    setSearching(true);
    try {
      const rows = await invoke<MbCandidateRow[]>("mb_search_entity", {
        kind: "album",
        query: q.trim(),
        context: a.trim() || null,
        artistMbid: null,
      });
      setResults(rows);
      setSearchKey((k) => k + 1);
    } catch (e) {
      toast.error(String(e));
    } finally {
      setSearching(false);
    }
  };

  // On open: the album field starts EMPTY (user's call, 2026-10-19 — what
  // the titles share was junk like "Star Wars - Episode"), and the artist
  // is only the credit MOST of the picks carry (a box's bonus disc credited
  // to its interviewers must not win). No search runs until they type.
  const openGen = useRef(0);
  useEffect(() => {
    if (!open) return;
    const gen = ++openGen.current;
    setStep("groups");
    setResults(null);
    setGroup(null);
    setGroupReleases(null);
    setChosen(null);
    setPlan(null);
    setManual({});
    setRejected(new Set());
    setExpanded(new Set());
    setOurs(null);
    setQuery("");
    setArtist("");
    void (async () => {
      let a = "";
      let held: { discs: number; tracks: number } | null = null;
      try {
        const info = await invoke<PickInfo[]>("get_combine_info", {
          albumIds: picked.map((p) => p.id),
        });
        held = { discs: countDiscs(info), tracks: info.reduce((n, x) => n + x.track_count, 0) };
        const counts = new Map<string, { name: string; n: number }>();
        for (const x of info) {
          const name = x.artist?.trim();
          if (!name) continue;
          const key = name.toLowerCase();
          counts.set(key, { name, n: (counts.get(key)?.n ?? 0) + 1 });
        }
        const top = [...counts.values()].sort((x, y) => y.n - x.n)[0];
        if (top && top.n * 2 > info.length) a = top.name;
      } catch {
        /* the fields just start empty */
      }
      if (gen !== openGen.current) return;
      setArtist(a);
      setOurs(held);
    })();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open]);

  // A group picked: its releases, the cached list first (instant when the
  // prefetch or an earlier open had it), then the fresh one swapped in.
  useEffect(() => {
    if (!open || !group) return;
    let stale = false;
    setGroupReleases(null);
    setLoadingReleases(true);
    (async () => {
      const cached = await invoke<GroupRelease[] | null>("mb_group_releases_cached", {
        groupId: group.id,
        currentReleaseId: null,
      });
      if (stale) return;
      if (cached) {
        setGroupReleases(cached);
        setLoadingReleases(false);
      }
      const fresh = await invoke<GroupRelease[]>("mb_group_releases", { groupId: group.id, currentReleaseId: null });
      if (!stale) setGroupReleases(fresh);
    })()
      .catch((e) => {
        if (!stale) toast.error(String(e));
      })
      .finally(() => {
        if (!stale) setLoadingReleases(false);
      });
    return () => {
      stale = true;
    };
  }, [open, group]);

  const pick = (c: MbCandidateRow) => {
    if (c.kind === "release") {
      void choose(c.mbid, c.title, "groups");
    } else {
      setGroup({ id: c.mbid, title: c.title });
      setStep("releases");
    }
  };

  /** Plan onto a release; on failure, back to where the pick was made. */
  const choose = async (releaseId: string, title: string, from: Step) => {
    if (!libraryId) return;
    setChosen({ id: releaseId, title });
    setPlan(null);
    setManual({});
    setRejected(new Set());
    setStep("plan");
    setPlanning(true);
    try {
      const p = await invoke<ReleasePlan>("plan_release_match", {
        libraryId,
        albumIds: picked.map((p) => p.id),
        mbReleaseId: releaseId,
      });
      setPlan(p);
      // Albums with a miss open on their tables, so the misses are in view.
      setExpanded(new Set(p.albums.filter((a) => a.placed < a.track_count).map((a) => a.album_id)));
    } catch (e) {
      toast.error(String(e));
      setStep(from);
    } finally {
      setPlanning(false);
    }
  };

  const back = () => {
    if (step === "plan") setStep(group ? "releases" : "groups");
    else if (step === "releases") setStep("groups");
  };

  const toggle = (albumId: number) =>
    setExpanded((prev) => {
      const next = new Set(prev);
      if (next.has(albumId)) next.delete(albumId);
      else next.add(albumId);
      return next;
    });

  const confirm = async () => {
    if (!libraryId || !plan || !eff || !eff.ok) return;
    // The keeper: the album placing the most tracks (its row survives —
    // the release's title and credits land on it from the pin anyway).
    const keeper = eff.albums.reduce((b, a) =>
      a.placed > b.placed || (a.placed === b.placed && a.track_count > b.track_count) ? a : b,
    );
    setApplying(true);
    try {
      // Queued (user's call, 2026-10-19): one job behind a sidebar line —
      // the merge with the plan's disc and track numbers, the pin, the
      // partial declaration when a medium of the release has nothing of
      // theirs, and the slot confirmations for likely and hand-placed
      // tracks (no title witness, so the pin alone wouldn't pair them).
      // The landing refreshes the grid; a failure is a persistent toast.
      await invoke("enqueue_combine_job", {
        libraryId,
        sourceIds: eff.albums.filter((a) => a.album_id !== keeper.album_id).map((a) => a.album_id),
        targetId: keeper.album_id,
        mode: "merge",
        targetReleaseFolder: null,
        albumArtist: null,
        discNames: null,
        discBySource: null,
        trackSlots: eff.slots,
        title: null,
        label: `Matching ${picked.length} albums as one release`,
        matching: {
          mb_release_id: plan.release_id,
          partial: eff.media.some((m) => m.filled === 0),
          forced: eff.forced,
        },
      });
      onDone();
    } catch (e) {
      toast.error(String(e));
    } finally {
      setApplying(false);
    }
  };

  const fade = `transition-opacity duration-200 ${visible ? "opacity-100" : "opacity-0"}`;
  // The picks' own size leads the picker steps, so a release's track count
  // can be read against it (a box with a DVD runs a few past it).
  // One line for the step at hand and nothing about the next one (their go,
  // 2026-12-23); the title is the button's own words.
  const hold = ours
    ? `${ours.discs} ${ours.discs === 1 ? "disc" : "discs"}, ${ours.tracks} ${ours.tracks === 1 ? "track" : "tracks"}. `
    : "";
  const description =
    shown === "groups"
      ? `${hold}Search for the album they all belong to.`
      : shown === "releases"
        ? `${hold}Pick the release of “${group?.title ?? ""}” that you have.`
        : "Where your tracks land on the release. Open an album to see its tracks, or to place any that didn’t fit. Nothing changes until you confirm.";

  return (
    <Dialog open={open} onOpenChange={(o) => !busy && onOpenChange(o)}>
      {/* Static (modal rule): the lists and the plan scroll in the body. */}
      <DialogContent size="2xl" height="xl">
        <DialogHeader>
          <DialogTitle>Match as one release</DialogTitle>
          <DialogDescription>{description}</DialogDescription>
        </DialogHeader>
        {/* -ml-1 / pl-1 and -mt-1 / pt-1: the scroll region clips on every
            side, and the search field's focus ring sits a hair outside its
            box — the field is the body's first thing, so the top needs the
            inset too (the review and combine dialogs only need the left). */}
        <DialogBody
          className={`-ml-1 -mr-4 -mt-1 flex min-w-0 flex-col gap-3 pl-1 pr-4 pt-1 [scrollbar-gutter:stable] ${fade}`}
        >
          {shown === "groups" ? (
            <>
              <form
                className="flex gap-2"
                onSubmit={(e) => {
                  e.preventDefault();
                  void runSearch(query, artist);
                }}
              >
                <Input
                  value={query}
                  onChange={(e) => setQuery(e.target.value)}
                  placeholder="Album title or a MusicBrainz id / URL"
                  className="h-8 text-sm"
                  disabled={busy}
                />
                <Input
                  value={artist}
                  onChange={(e) => setArtist(e.target.value)}
                  placeholder="Artist"
                  className="h-8 w-48 shrink-0 text-sm"
                  disabled={busy}
                />
                <Button type="submit" size="sm" variant="outline" className="h-8 gap-1.5" disabled={busy || !query.trim()}>
                  {searching ? <Spinner className="size-3" /> : <Search size={13} />}
                  Search
                </Button>
              </form>
              {searching ? (
                <div className="rounded-md border">
                  <SkeletonRows rows={5} />
                  {mbBusy && (
                    <p className="border-t px-3 py-1.5 text-[11px] text-muted-foreground">MusicBrainz is busy — retrying…</p>
                  )}
                </div>
              ) : (
                results && (
                  <FadeIn key={searchKey} className="rounded-md border">
                    {results.length === 0 && <p className="px-3 py-2 text-xs text-muted-foreground">No results.</p>}
                    {results.map((c, i) => (
                      <div
                        key={c.mbid}
                        className={`flex items-center justify-between gap-2 px-3 py-1.5 hover:bg-accent/50 ${i > 0 ? "border-t" : ""}`}
                      >
                        <span className="min-w-0">
                          <span className="block break-words text-sm">
                            {c.title}
                            {c.kind === "release" && <span className="ml-1.5 text-[11px] text-primary">one release</span>}
                          </span>
                          <span className="block break-words text-xs text-muted-foreground">
                            {[c.subtitle, c.detail].filter(Boolean).join(" · ")}
                          </span>
                          <span className="block break-all font-mono text-[10px] text-muted-foreground/70">{c.mbid}</span>
                        </span>
                        <span className="flex shrink-0 items-center gap-2">
                          <button
                            type="button"
                            onClick={() => void openUrl(`https://musicbrainz.org/${c.kind}/${c.mbid}`)}
                            className="text-[11px] text-muted-foreground underline-offset-2 hover:text-foreground hover:underline"
                          >
                            view on MB
                          </button>
                          <Button size="sm" className="gap-1.5" disabled={busy} onClick={() => pick(c)}>
                            {c.kind === "release" ? "Use" : "View releases"}
                          </Button>
                        </span>
                      </div>
                    ))}
                  </FadeIn>
                )
              )}
            </>
          ) : shown === "releases" ? (
            <GroupReleaseBrowser
              key={group?.id ?? "none"}
              releases={groupReleases}
              loading={loadingReleases}
              mbBusy={mbBusy}
              currentId={null}
              held={busy}
              applyingId={planning ? (chosen?.id ?? null) : null}
              applyLabel="Use"
              viewLabel="view on MB"
              onApply={(id) =>
                void choose(id, groupReleases?.find((r) => r.release_id === id)?.title ?? group?.title ?? "", "releases")
              }
            />
          ) : planning || !plan || !eff ? (
            <p className="flex items-center gap-2 text-sm text-muted-foreground">
              <Spinner className="size-3" />
              Placing {picked.length} albums on “{chosen?.title}”…
            </p>
          ) : (
            <>
              <div className="min-w-0">
                <p className="truncate text-sm font-medium">
                  {plan.release_title ?? plan.group_title ?? chosen?.title}
                  {plan.date && <span className="ml-1.5 text-[11px] font-normal text-muted-foreground">{plan.date}</span>}
                </p>
                {/* The release's media, one row each: how full it ends up
                    and what that means. An empty medium is allowed (a
                    box's DVD) — the match is partial there, as it would be
                    by hand (user's call, 2026-10-19: a table, not a
                    wrapped line). */}
                <table className="mt-1 w-full text-[11px]">
                  <tbody>
                    {eff.media.map((m) => {
                      const status =
                        m.filled === m.track_count
                          ? "complete"
                          : m.filled === 0
                            ? "nothing of yours — left empty"
                            : `${m.track_count - m.filled} of its tracks not yours`;
                      return (
                        <tr key={m.disc} className={m.filled === 0 ? "text-primary" : "text-muted-foreground"}>
                          <td className="w-12 whitespace-nowrap py-0.5 pr-2 text-right tabular-nums">Disc {m.disc}</td>
                          <td className="min-w-0 py-0.5 pr-2">
                            <span className="block truncate text-foreground/80" title={m.title ?? undefined}>
                              {m.title ?? ""}
                            </span>
                          </td>
                          <td className="w-14 whitespace-nowrap py-0.5 pr-2 text-right tabular-nums">
                            {m.filled}/{m.track_count}
                          </td>
                          <td className="w-44 whitespace-nowrap py-0.5 text-right">{status}</td>
                        </tr>
                      );
                    })}
                  </tbody>
                </table>
              </div>
              <ul className="flex flex-col gap-1">
                {eff.albums.map((a) => {
                  const whole = a.placed === a.track_count && a.media.length > 0;
                  const isOpen = expanded.has(a.album_id);
                  return (
                    <li key={a.album_id} className="rounded-md border">
                      <button
                        type="button"
                        onClick={() => toggle(a.album_id)}
                        className="flex w-full items-baseline gap-2 px-3 py-1.5 text-left hover:bg-accent/50"
                      >
                        <span className="shrink-0 self-center text-muted-foreground">
                          {isOpen ? <ChevronDown size={12} /> : <ChevronRight size={12} />}
                        </span>
                        <span className="min-w-0 flex-1 truncate text-sm" title={`${a.title}${a.credit ? ` · ${a.credit}` : ""}`}>
                          {a.title}
                          {a.credit && <span className="text-muted-foreground"> · {a.credit}</span>}
                        </span>
                        <span className={`shrink-0 text-[11px] ${whole ? "text-muted-foreground" : "text-destructive"}`}>
                          {a.media.length > 0 ? `disc ${ranges(a.media)} · ` : ""}
                          {a.placed}/{a.track_count} placed
                          {a.likely > 0 && <span className="text-primary"> · {a.likely} likely</span>}
                        </span>
                      </button>
                      {isOpen && (
                        // table-fixed: the title cell truncates instead of
                        // the longest title widening the table past the
                        // body (it pushed the slot column off the edge).
                        <table className="w-full table-fixed border-t text-[11px]">
                          <tbody>
                            {a.tracks.map((t) => {
                              // Own numbering: plain for an album wholly on
                              // disc 1, "disc.track" on every row otherwise.
                              const showDisc = a.tracks.some((x) => x.own_disc !== 1);
                              const placed = t.disc != null;
                              const likely = placed && t.likely;
                              const titleDiffers = placed && t.mb_title != null && norm(t.mb_title) !== norm(t.title);
                              const d = placed ? deltaMs(t.runtime_secs, t.mb_length_ms) : null;
                              const loose = d != null && d > LOOSE_MS && d <= VETO_MS;
                              const far = d != null && d > VETO_MS;
                              // Free slots for a miss: the album's own media
                              // first, then the rest, closest length first.
                              const options = placed
                                ? []
                                : [...eff.free].sort((x, y) => {
                                    const ax = a.media.includes(x.disc) ? 0 : 1;
                                    const ay = a.media.includes(y.disc) ? 0 : 1;
                                    if (ax !== ay) return ax - ay;
                                    const dx = deltaMs(t.runtime_secs, x.length_ms) ?? Number.MAX_SAFE_INTEGER;
                                    const dy = deltaMs(t.runtime_secs, y.length_ms) ?? Number.MAX_SAFE_INTEGER;
                                    return dx - dy || x.disc - y.disc || x.position - y.position;
                                  });
                              const onOwnDisc = options.filter((s) => a.media.includes(s.disc));
                              return (
                                <tr
                                  key={t.track_id}
                                  className={`border-t align-top first:border-t-0 ${
                                    !placed ? "bg-destructive/5" : likely ? "bg-primary/5" : ""
                                  }`}
                                >
                                  <td className="w-12 px-2 py-1 text-right tabular-nums text-muted-foreground">
                                    {showDisc ? `${t.own_disc}.` : ""}
                                    {t.number || "–"}
                                  </td>
                                  <td className="max-w-0 px-1 py-1">
                                    <span className="block truncate" title={t.title}>
                                      {t.title}
                                    </span>
                                    {titleDiffers && (
                                      <span className="block truncate text-muted-foreground" title={`MusicBrainz: ${t.mb_title}`}>
                                        → {t.mb_title}
                                      </span>
                                    )}
                                    {!placed && (
                                      <>
                                        <span className="block text-destructive">{t.reason}</span>
                                        {options.length === 0 ? (
                                          <span className="block text-muted-foreground">No free slot is left on the release.</span>
                                        ) : (
                                          <span className="mt-0.5 block text-muted-foreground">
                                            {onOwnDisc.length === 1
                                              ? `The one free slot on disc ${onOwnDisc[0].disc}:`
                                              : "Free slots, closest length first:"}
                                          </span>
                                        )}
                                        <ul className="mt-0.5 flex flex-col gap-0.5">
                                          {options.slice(0, 5).map((s) => {
                                            const sd = deltaMs(t.runtime_secs, s.length_ms);
                                            return (
                                              <li key={`${s.disc}:${s.position}`} className="flex items-center gap-2">
                                                <Button
                                                  size="sm"
                                                  variant="outline"
                                                  className="h-6 shrink-0 px-2 text-[11px]"
                                                  disabled={busy}
                                                  onClick={() => setManual((m) => ({ ...m, [t.track_id]: s }))}
                                                >
                                                  Place here
                                                </Button>
                                                <span className="min-w-0 truncate" title={s.title}>
                                                  <span className="tabular-nums text-muted-foreground">
                                                    {s.disc}·{s.position}
                                                  </span>{" "}
                                                  {s.title}
                                                  <span
                                                    className={`ml-1.5 tabular-nums ${
                                                      sd != null && sd > VETO_MS
                                                        ? "text-destructive"
                                                        : sd != null && sd > LOOSE_MS
                                                          ? "text-primary"
                                                          : "text-muted-foreground"
                                                    }`}
                                                  >
                                                    {fmtMs(s.length_ms)}
                                                  </span>
                                                </span>
                                              </li>
                                            );
                                          })}
                                        </ul>
                                      </>
                                    )}
                                  </td>
                                  <td className="w-24 whitespace-nowrap px-1 py-1 text-right tabular-nums">
                                    {fmtTrackTime(t.runtime_secs)}
                                    {placed && (loose || far) && (
                                      <span className={far ? "text-destructive" : "text-primary"}> → {fmtMs(t.mb_length_ms)}</span>
                                    )}
                                  </td>
                                  <td className="w-24 whitespace-nowrap px-2 py-1 text-right text-muted-foreground">
                                    {placed ? (
                                      <>
                                        <span className={`tabular-nums ${likely ? "text-primary" : ""}`}>
                                          {t.disc}·{t.position}
                                        </span>
                                        {likely && (
                                          <>
                                            <span
                                              className="ml-1.5 rounded-full border border-primary/40 px-1 text-[10px] text-primary"
                                              title="Placed by length alone: the one slot left for it on this disc. Confirmed at that slot after the match."
                                            >
                                              likely
                                            </span>
                                            <button
                                              type="button"
                                              className="ml-1.5 underline-offset-2 hover:text-foreground hover:underline"
                                              disabled={busy}
                                              onClick={() => setRejected((r) => new Set(r).add(t.track_id))}
                                              title="Set aside — pick its slot yourself"
                                            >
                                              ×
                                            </button>
                                          </>
                                        )}
                                        {t.byHand && (
                                          <button
                                            type="button"
                                            className="ml-1.5 underline-offset-2 hover:text-foreground hover:underline"
                                            disabled={busy}
                                            onClick={() =>
                                              setManual((m) => {
                                                const next = { ...m };
                                                delete next[t.track_id];
                                                return next;
                                              })
                                            }
                                            title="Placed by hand — undo"
                                          >
                                            by hand ×
                                          </button>
                                        )}
                                      </>
                                    ) : (
                                      <span className="text-destructive">unplaced</span>
                                    )}
                                  </td>
                                </tr>
                              );
                            })}
                          </tbody>
                        </table>
                      )}
                    </li>
                  );
                })}
              </ul>
              {/* What confirming writes (user's call, 2026-10-19). */}
              {(() => {
                const placedTracks = eff.albums.flatMap((a) => a.tracks.filter((t) => t.disc != null));
                const renamed = placedTracks.filter((t) => t.mb_title != null && norm(t.mb_title) !== norm(t.title)).length;
                const likelyCount = placedTracks.filter((t) => t.likely).length;
                const byHandCount = placedTracks.filter((t) => t.byHand).length;
                const withOurs = eff.media.filter((m) => m.filled > 0);
                const empty = eff.media.filter((m) => m.filled === 0);
                const named = withOurs.filter((m) => m.title).length;
                const title = plan.group_title ?? plan.release_title ?? chosen?.title ?? "";
                return (
                  <div className="rounded-md border border-primary/25 bg-primary/5 px-3 py-2">
                    <p className="mb-0.5 text-[11px] font-medium uppercase tracking-wide text-muted-foreground">Result</p>
                    <ul className="flex flex-col gap-0.5 text-[11px] leading-snug">
                      <li>
                        One album, “{title}”{plan.album_artist ? ` by ${plan.album_artist}` : ""}: {placedTracks.length} track
                        {placedTracks.length === 1 ? "" : "s"} on {withOurs.length} disc{withOurs.length === 1 ? "" : "s"}
                        {withOurs.length > 0 ? ` (${ranges(withOurs.map((m) => m.disc))})` : ""}, numbered as the release numbers them.
                      </li>
                      <li>
                        {named > 0
                          ? `${named === withOurs.length ? "Every disc" : `${named} of the discs`} named from the release's media.`
                          : "The release names no discs; yours stay unnamed."}
                        {renamed > 0 ? ` ${renamed} track title${renamed === 1 ? "" : "s"} take MusicBrainz's spelling.` : ""}
                      </li>
                      {(likelyCount > 0 || byHandCount > 0) && (
                        <li>
                          {[
                            likelyCount > 0 ? `${likelyCount} placed by length alone (likely)` : "",
                            byHandCount > 0 ? `${byHandCount} placed by hand` : "",
                          ]
                            .filter(Boolean)
                            .join(" and ")}{" "}
                          — confirmed at {likelyCount + byHandCount === 1 ? "its slot" : "their slots"} after the match.
                        </li>
                      )}
                      {empty.length > 0 && (
                        <li>
                          Disc {ranges(empty.map((m) => m.disc))} left empty — the match is marked deliberately partial, so
                          those tracks aren't counted against it.
                        </li>
                      )}
                      <li className="text-muted-foreground">Undo from History on the Metadata page.</li>
                    </ul>
                  </div>
                );
              })()}
              <p className={`text-[11px] leading-snug ${eff.ok ? "text-muted-foreground" : "text-destructive"}`}>
                {eff.ok
                  ? "Everything places."
                  : `${eff.unplaced} track${eff.unplaced === 1 ? "" : "s"} still unplaced. Open the album and place each on a free slot, pick another release, or use Combine… and set the disc numbers by hand.`}
              </p>
            </>
          )}
        </DialogBody>
        <DialogFooter>
          {shown !== "groups" && (
            <Button size="sm" variant="outline" className="mr-auto" disabled={busy} onClick={back}>
              Back
            </Button>
          )}
          <Button size="sm" variant="outline" disabled={busy} onClick={() => onOpenChange(false)}>
            Cancel
          </Button>
          {shown === "plan" && (
            <Button size="sm" className="gap-1.5" disabled={busy || !visible || !eff?.ok} onClick={() => void confirm()}>
              {applying && <Spinner className="size-3" />}
              Combine and match
            </Button>
          )}
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
