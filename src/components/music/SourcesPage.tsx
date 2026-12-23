import { memo, useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { invoke } from "@tauri-apps/api/core";
import { ChevronRight, Disc3, HardDriveDownload, Music2, Users } from "lucide-react";
import { Spinner } from "../ui/spinner";
import { Input } from "../ui/input";
import { Button } from "../ui/button";
import { useGridWindow } from "@/hooks/useGridWindow";
import { MATCH_LOCK_TITLE, useMatchLock } from "@/hooks/libraryRuns";
import { useBackgroundJobs } from "@/lib/backgroundJobs";
import { useTagWriting } from "@/lib/tagWriting";
import { trackDisplayTitle } from "./musicQueue";
import { TagWriteDialog, type TagWriteScope } from "./TagWriteDialog";

/** Where each value came from. Every album and loose track, grouped by
 *  artist, against the three tiers the library resolves from: what the
 *  files' tags say, what MusicBrainz said when matched, and what the user
 *  changed by hand. The column furthest right with a value is the one the
 *  library shows — except an edit made BEFORE the match (prematch), which
 *  sits in the Edits column but yields to MusicBrainz's value. The values
 *  are read-only here; what the page can do is list the files that don't
 *  carry what the library shows, and write them. */

interface TierValue {
  tag: string | null;
  mb: string | null;
  user: string | null;
  /** The person's pre-match edit; never present together with `user`. */
  prematch: string | null;
}
/** One album track: title, credits, disc and track number across the tiers. */
interface TierTrack {
  id: number;
  title: string;
  /** Its file, only when it has no title. */
  file_path: string | null;
  disc: number;
  number: number | null;
  /** Matched to a MusicBrainz recording. */
  matched: boolean;
  fields: Record<string, TierValue>;
}
interface TierRelease {
  id: number;
  label: string | null;
  folder: string;
  is_default: boolean;
  declared_none: boolean;
  fields: Record<string, TierValue>;
  /** The release's tracks in disc/track order. */
  tracks: TierTrack[];
}
interface TierRow {
  id: number;
  kind: "album" | "track";
  title: string;
  /** A track's file, only when it has no title. */
  file_path: string | null;
  matched: boolean;
  pinned_releases: number;
  fields: Record<string, TierValue>;
  releases: TierRelease[];
  /** Albums a merge-mode combine poured into this one (display names). */
  combined_from: string[];
}
interface NamedArtist {
  artist_id: number;
  title: string;
}
/** Who an artist is, beyond the name — what the merge/link/persona/split
 *  flows wrote. Never the tags': it lands in the MusicBrainz/Edits columns. */
interface ArtistIdentity {
  /** Spellings that resolve to this page, each with who wrote it. */
  aliases: { name: string; source: "mb" | "user" | string }[];
  persona_of: NamedArtist | null;
  personas: NamedArtist[];
  splits: { source: string; members: string[]; role: "source" | "member" | string }[];
  kept_separate: string[];
}
interface TierGroup {
  artist_id: number | null;
  artist_title: string | null;
  artist_fields: Record<string, TierValue>;
  identity: ArtistIdentity;
  albums: TierRow[];
  loose_tracks: TierRow[];
}

/** The identity facts as rows of the tier grid: label, then what each tier
 *  column shows (lines). Aliases split by who wrote them; everything else is
 *  the user's. */
function identityRows(id: ArtistIdentity): { key: string; label: string; cells: Record<Tier, string[]> }[] {
  const empty = (): Record<Tier, string[]> => ({ tag: [], mb: [], user: [] });
  const rows: { key: string; label: string; cells: Record<Tier, string[]> }[] = [];
  if (id.aliases.length > 0) {
    const cells = empty();
    for (const a of id.aliases) (a.source === "mb" ? cells.mb : cells.user).push(a.name);
    rows.push({ key: "aliases", label: "Also known as", cells });
  }
  if (id.persona_of) {
    const cells = empty();
    cells.user.push(id.persona_of.title);
    rows.push({ key: "persona_of", label: "Persona of", cells });
  }
  if (id.personas.length > 0) {
    const cells = empty();
    cells.user.push(...id.personas.map((p) => p.title));
    rows.push({ key: "personas", label: "Personas", cells });
  }
  for (const s of id.splits) {
    const cells = empty();
    if (s.role === "source") {
      cells.user.push(s.members.join(" · "));
      rows.push({ key: `split-${s.source}`, label: "Split into", cells });
    } else {
      cells.user.push(`“${s.source}”`);
      rows.push({ key: `split-${s.source}`, label: "Split from", cells });
    }
  }
  if (id.kept_separate.length > 0) {
    const cells = empty();
    cells.user.push(...id.kept_separate);
    rows.push({ key: "kept", label: "Kept separate from", cells });
  }
  return rows;
}

function identityEmpty(id: ArtistIdentity): boolean {
  return identityRows(id).length === 0;
}
interface TierMatrix {
  mb_enabled: boolean;
  groups: TierGroup[];
}

type Tier = "tag" | "mb" | "user";

/** Display order: the album-level fields, then the track registry's
 *  (tag_fields.rs) in its declaration order. Unknown fields trail. */
const FIELD_ORDER = [
  "title",
  "artist_credits",
  "credits",
  "album_artists",
  "album",
  "release_date",
  "album_type",
  "date",
  "genres",
  "track_number",
  "disc_number",
  "disc_subtitle",
  "composer",
  "label",
  "catalog_number",
  "bpm",
  "comment",
  "lyrics",
  "mb_recording_id",
  "mb_release_id",
  "mb_release_group_id",
  "release_key",
  "identity_key",
];
const FIELD_LABEL: Record<string, string> = {
  title: "Title",
  artist_credits: "Artists",
  credits: "Artists",
  album_artists: "Alb. artists",
  album: "Album",
  release_date: "Date",
  album_type: "Type",
  date: "Date",
  genres: "Genres",
  track_number: "Track",
  disc_number: "Disc",
  disc_subtitle: "Disc name",
  composer: "Composer",
  label: "Label",
  catalog_number: "Cat. no.",
  bpm: "BPM",
  comment: "Comment",
  lyrics: "Lyrics",
  mb_recording_id: "Recording",
  mb_release_id: "Release",
  mb_release_group_id: "Group",
  release_key: "In release",
  identity_key: "Identity",
};

/** Stored text → display. Lists (credits, genres) are JSON arrays; MBIDs
 *  shorten to their first block (the full id sits in the hover title). */
function fmt(raw: string): string {
  if (raw === "") return "—";
  if (/^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i.test(raw)) {
    return raw.slice(0, 8) + "…";
  }
  if (raw.startsWith("[")) {
    try {
      const arr = JSON.parse(raw);
      if (Array.isArray(arr)) return arr.length === 0 ? "—" : arr.join(" · ");
    } catch {
      /* not a list after all */
    }
  }
  return raw;
}

/** The tier the library shows for this field: user, else a non-empty MB
 *  value (an empty one is MB's "has none" marker), else tags. */
function winner(v: TierValue): Tier | null {
  if (v.user != null) return "user";
  if (v.mb != null && v.mb !== "") return "mb";
  if (v.prematch != null) return "user";
  if (v.tag != null) return "tag";
  return null;
}

/** The Edits column's value: the edit, whichever strength it has. */
function personValue(v: TierValue): string | null {
  return v.user ?? v.prematch;
}

/** Tiers hold different answers for this field — the rows worth a look. */
function disagrees(v: TierValue): boolean {
  const vals = [v.tag, v.mb, personValue(v)].filter((x): x is string => x != null && x !== "");
  return new Set(vals).size > 1;
}

/** What a row goes by: its title, or its file's name when it has none. */
function rowName(r: { title: string; file_path: string | null }): string {
  return r.title.trim() || !r.file_path ? r.title : trackDisplayTitle(r.title, r.file_path);
}

/** The fields each track's file is behind on (track id → field keys). */
type Unwritten = Map<number, string[]>;

/** FIELD_LABEL is cut to fit the grid's narrow label column; in a sentence
 *  these read in full ("album" alone sounds like the album itself). */
const FIELD_IN_WORDS: Record<string, string> = {
  title: "title",
  credits: "artists",
  album_artists: "album artists",
  album: "album title",
  date: "date",
  genres: "genres",
  track_number: "track number",
  disc_number: "disc number",
  disc_subtitle: "disc name",
  composer: "composer",
  label: "label",
  catalog_number: "catalog number",
  bpm: "BPM",
  comment: "comment",
  lyrics: "lyrics",
  mb_recording_id: "MusicBrainz recording",
  mb_release_id: "MusicBrainz release",
  mb_release_group_id: "MusicBrainz release group",
};

/** "album title, disc name" — a pending track's fields, in the grid's order. */
function pendingLabel(fields: string[]): string {
  const rank = (f: string) => {
    const i = FIELD_ORDER.indexOf(f);
    return i < 0 ? FIELD_ORDER.length : i;
  };
  return [...fields]
    .sort((a, b) => rank(a) - rank(b))
    .map((f) => FIELD_IN_WORDS[f] ?? f)
    .join(", ");
}

/** The album title is the one album-level value its row shows that goes in
 *  the files, as each track's album field. */
function albumPending(tracks: TierTrack[], pending: Unwritten): string[] {
  return tracks.some((t) => pending.get(t.id)?.includes("album")) ? ["title"] : [];
}

function rowDisagrees(fields: Record<string, TierValue>): boolean {
  return Object.values(fields).some(disagrees);
}

function fieldsInOrder(fields: Record<string, TierValue>): [string, TierValue][] {
  const known = FIELD_ORDER.filter((f) => f in fields);
  const rest = Object.keys(fields).filter((f) => !FIELD_ORDER.includes(f)).sort();
  return [...known, ...rest].map((f) => [f, fields[f]]);
}

/** One tier's column for one row. Every column walks the SAME field list
 *  (the row's union, in FIELD_ORDER) so a field sits on one horizontal line
 *  across the tiers; a tier without that field leaves the line blank. The
 *  winning tier's value is bright, the others muted. */
function TierCell({
  entries,
  tier,
}: {
  entries: [string, TierValue][];
  tier: Tier;
}) {
  if (entries.length === 0) {
    return <div className="px-3 py-2 text-xs text-muted-foreground/40">—</div>;
  }
  const cell = (v: TierValue) => (tier === "user" ? personValue(v) : v[tier]);
  const hasAny = entries.some(([, v]) => cell(v) != null);
  return (
    <div className="flex min-w-0 flex-col gap-0.5 px-3 py-2">
      {entries.map(([field, v]) => {
        const raw = cell(v);
        if (raw == null) {
          // Blank line: keeps the next field level with its siblings. The
          // first line of an empty column carries a dash so the column
          // doesn't read as unrendered.
          return (
            <div key={field} className="text-xs text-muted-foreground/40" aria-hidden>
              {hasAny ? " " : field === entries[0][0] ? "—" : " "}
            </div>
          );
        }
        const wins = winner(v) === tier;
        // A pre-match edit MusicBrainz has since replaced: muted like any
        // losing tier, with the why on hover.
        const shadowed = tier === "user" && v.user == null && v.prematch != null && !wins;
        return (
          <div key={field} className="flex min-w-0 items-baseline gap-1.5 text-xs">
            <span className="w-11 shrink-0 text-[10px] uppercase tracking-wide text-muted-foreground/70">
              {FIELD_LABEL[field] ?? field}
            </span>
            <span
              className={`min-w-0 truncate ${wins ? "font-medium text-foreground" : "text-muted-foreground"}`}
              title={shadowed ? `${fmt(raw)} — made before the match; MusicBrainz's value shows` : fmt(raw)}
            >
              {fmt(raw)}
            </span>
          </div>
        );
      })}
    </div>
  );
}

/** The row's field lines: every field any tier holds, in display order,
 *  narrowed to disagreements when that filter is on, and to `only` (the
 *  fields not in the files yet) when that one is. */
function rowEntries(
  fields: Record<string, TierValue>,
  onlyDisagreeing: boolean,
  only?: string[] | null,
): [string, TierValue][] {
  return fieldsInOrder(fields).filter(
    ([f, v]) => (!onlyDisagreeing || disagrees(v)) && (!only || only.includes(f)),
  );
}

/** The matrix per library, kept after the tab unmounts: opening Sources
 *  again paints the last picture at once and refetches behind it (the
 *  fetch walks every stored value in the library). */
const matrixCache = new Map<string, TierMatrix>();
const unwrittenCache = new Map<string, Unwritten>();

/** One line of the flattened grid — what the window slices. Nesting
 *  (artist → album → release → tracks) is flattened so every visible line
 *  is a direct child of one container the windowing can measure. */
type FlatRow =
  | { key: string; kind: "artist"; g: TierGroup }
  | { key: string; kind: "identity"; g: TierGroup; row: ReturnType<typeof identityRows>[number] }
  | { key: string; kind: "row"; r: TierRow }
  | { key: string; kind: "release"; rel: TierRelease; album: TierRow }
  // `narrowed`: the filters picked the tracks in `shown`; otherwise it's the
  // whole release, opened and closed by hand.
  | {
      key: string;
      kind: "tracks";
      rel: TierRelease;
      nested: boolean;
      shown: TierTrack[];
      open: boolean;
      narrowed: boolean;
    }
  | { key: string; kind: "track"; t: TierTrack; nested: boolean };

/** What the lines render against — the tier columns, the grid template,
 *  and the filters that shape a line. */
interface LineCtx {
  tiers: { key: Tier; label: string; hint: string }[];
  cols: string;
  onlyDisagreeing: boolean;
  /** Set while "Not in the files yet" is on: lines narrow to those fields. */
  pending: Unwritten | null;
  toggleTracks: (releaseId: number) => void;
}

function TagsToUpdate({ fields }: { fields: string[] }) {
  const text = `tags to update: ${pendingLabel(fields)}`;
  return (
    <p className="truncate text-[10px] text-muted-foreground" title={text}>
      {text}
    </p>
  );
}

function lineRow(r: TierRow, ctx: LineCtx) {
  const pending =
    ctx.pending &&
    (r.kind === "track"
      ? (ctx.pending.get(r.id) ?? [])
      : albumPending(r.releases.flatMap((rel) => rel.tracks), ctx.pending));
  const entries = rowEntries(r.fields, ctx.onlyDisagreeing, pending);
  const name = rowName(r);
  return (
    <div
      className="grid items-start border-t border-border/60 hover:bg-accent/30"
      style={{ gridTemplateColumns: ctx.cols }}
    >
      <div className="flex min-w-0 items-start gap-2 px-3 py-2">
        {r.kind === "album" ? (
          <Disc3 size={14} className="mt-0.5 shrink-0 text-muted-foreground" />
        ) : (
          <Music2 size={14} className="mt-0.5 shrink-0 text-muted-foreground" />
        )}
        <div className="min-w-0">
          <p className="truncate text-sm" title={name}>
            {name}
          </p>
          <p className="text-[10px] text-muted-foreground">
            {r.kind === "album" ? "album" : "loose track"}
            {r.matched && " · matched"}
            {r.pinned_releases > 0 &&
              ` · ${r.pinned_releases} release${r.pinned_releases === 1 ? "" : "s"} pinned`}
          </p>
          {r.kind === "track" && pending && <TagsToUpdate fields={pending} />}
          {/* A merged album is one album everywhere else; here, where every
              value's origin is on record, so is its making. Undo lives in
              Edit album. */}
          {r.combined_from.length > 0 && (
            <p
              className="truncate text-[10px] text-muted-foreground"
              title={`Combined from: ${r.combined_from.join(", ")}`}
            >
              combined from {r.combined_from.map((n) => `“${n}”`).join(", ")}
            </p>
          )}
        </div>
      </div>
      {ctx.tiers.map((t) => (
        <TierCell key={t.key} entries={entries} tier={t.key} />
      ))}
    </div>
  );
}

// A multi-release album lists each release beneath it: the version's own
// tag title and date, the release id its files carry vs. the pressing
// pinned, and the label rename. Single-release albums say it all in the
// album row already.
function lineRelease(rel: TierRelease, album: TierRow, ctx: LineCtx) {
  const entries = rowEntries(rel.fields, ctx.onlyDisagreeing, ctx.pending && []);
  return (
    <div
      className="grid items-start border-t border-border/40 bg-muted/10 hover:bg-accent/30"
      style={{ gridTemplateColumns: ctx.cols }}
    >
      <div className="flex min-w-0 items-start gap-2 py-1.5 pl-9 pr-3">
        <div className="min-w-0">
          <p className="truncate text-xs" title={rel.folder}>
            {rel.label ?? album.title}
            {rel.is_default && <span className="ml-1.5 text-[10px] text-muted-foreground">default</span>}
          </p>
          <p className="text-[10px] text-muted-foreground">
            release · {rel.folder}
            {rel.declared_none && " · no MB release"}
          </p>
        </div>
      </div>
      {ctx.tiers.map((t) => (
        <TierCell key={t.key} entries={entries} tier={t.key} />
      ))}
    </div>
  );
}

// A release's tracks: a toggle row ("12 tracks"), then one row per track
// with title, credits, disc and track number across the tiers. Narrowed by
// a filter only the matching tracks show, and the release opens itself (the
// flattening decides that — see flatRows).
function lineTracksToggle(row: Extract<FlatRow, { kind: "tracks" }>, ctx: LineCtx) {
  const { rel, nested, shown, open, narrowed } = row;
  const pad = nested ? "pl-14" : "pl-9";
  // Narrowed, there is nothing to open or close: the tracks that answer the
  // filter are shown, and the rest aren't. Just the count, then.
  if (narrowed) {
    return (
      <p className={`border-t border-border/40 py-1 pr-3 text-[11px] text-muted-foreground ${pad}`}>
        {shown.length !== rel.tracks.length
          ? `${shown.length} of ${rel.tracks.length} tracks`
          : `${rel.tracks.length} ${rel.tracks.length === 1 ? "track" : "tracks"}`}
      </p>
    );
  }
  return (
    <button
      type="button"
      onClick={() => ctx.toggleTracks(rel.id)}
      className={`flex w-full items-center gap-1.5 border-t border-border/40 py-1 pr-3 text-left text-[11px] text-muted-foreground hover:bg-accent/30 hover:text-foreground ${pad}`}
    >
      <ChevronRight size={12} className={`transition-transform ${open ? "rotate-90" : ""}`} />
      {`${rel.tracks.length} ${rel.tracks.length === 1 ? "track" : "tracks"}`}
    </button>
  );
}

function lineTrack(t: TierTrack, nested: boolean, ctx: LineCtx) {
  const pending = ctx.pending && (ctx.pending.get(t.id) ?? []);
  const entries = rowEntries(t.fields, ctx.onlyDisagreeing, pending);
  const pad = nested ? "pl-14" : "pl-9";
  const name = rowName(t);
  return (
    <div
      className="grid items-start border-t border-border/40 hover:bg-accent/30"
      style={{ gridTemplateColumns: ctx.cols }}
    >
      <div className={`flex min-w-0 items-start gap-2 py-1.5 pr-3 ${pad}`}>
        <span className="w-8 shrink-0 text-right font-mono text-[10px] text-muted-foreground">
          {t.disc > 1 ? `${t.disc}·` : ""}
          {t.number ?? "–"}
        </span>
        <div className="min-w-0">
          <p className="truncate text-xs" title={name}>
            {name}
          </p>
          <p className="text-[10px] text-muted-foreground">
            track{t.matched && " · matched"}
          </p>
          {pending && <TagsToUpdate fields={pending} />}
        </div>
      </div>
      {ctx.tiers.map((tier) => (
        <TierCell key={tier.key} entries={entries} tier={tier.key} />
      ))}
    </div>
  );
}

function lineArtist(g: TierGroup, ctx: LineCtx) {
  const entries = rowEntries(g.artist_fields, ctx.onlyDisagreeing, ctx.pending && []);
  return (
    <div
      className="grid items-start border-t bg-muted/30"
      style={{ gridTemplateColumns: ctx.cols }}
    >
      <div className="flex min-w-0 items-center gap-2 px-3 py-2">
        <Users size={14} className="shrink-0 text-muted-foreground" />
        <p className="truncate text-sm font-semibold">
          {g.artist_title ?? "No artist"}
        </p>
        <span className="text-[10px] text-muted-foreground">
          {g.loose_tracks.length > 0 &&
            `${g.loose_tracks.length} loose track${g.loose_tracks.length === 1 ? "" : "s"}`}
          {g.albums.length > 0 && g.loose_tracks.length > 0 && " · "}
          {g.albums.length > 0 &&
            `${g.albums.length} album${g.albums.length === 1 ? "" : "s"}`}
        </span>
      </div>
      {ctx.tiers.map((t) =>
        entries.length > 0 ? (
          <TierCell key={t.key} entries={entries} tier={t.key} />
        ) : (
          <div key={t.key} />
        ),
      )}
    </div>
  );
}

// Identity facts — who this artist is, beyond the name: aliases by who
// wrote them, persona links, splits, kept-separate names. Read-only here;
// the flows that write them live on the Artists tab and the artist page.
function lineIdentity(row: Extract<FlatRow, { kind: "identity" }>, ctx: LineCtx) {
  return (
    <div
      className="grid items-start border-t border-border/40 bg-muted/10"
      style={{ gridTemplateColumns: ctx.cols }}
    >
      <div className="flex min-w-0 items-start gap-2 py-1.5 pl-9 pr-3">
        <p className="truncate text-xs text-muted-foreground">{row.row.label}</p>
      </div>
      {ctx.tiers.map((t) => {
        const lines = row.row.cells[t.key];
        return (
          <div key={t.key} className="flex min-w-0 flex-col gap-0.5 px-3 py-1.5">
            {lines.length === 0 ? (
              <span className="text-xs text-muted-foreground/40">—</span>
            ) : (
              lines.map((line, i) => (
                <span key={i} className="min-w-0 truncate text-xs text-foreground" title={line}>
                  {line}
                </span>
              ))
            )}
          </div>
        );
      })}
    </div>
  );
}

/** One line of the windowed grid. Memoized: a slice move re-renders only
 *  the lines entering the window (row objects and ctx are stable across
 *  the window's own re-renders). */
const SourceLine = memo(function SourceLine({ row, ctx }: { row: FlatRow; ctx: LineCtx }): ReactNode {
  switch (row.kind) {
    case "artist":
      return lineArtist(row.g, ctx);
    case "identity":
      return lineIdentity(row, ctx);
    case "row":
      return lineRow(row.r, ctx);
    case "release":
      return lineRelease(row.rel, row.album, ctx);
    case "tracks":
      return lineTracksToggle(row, ctx);
    case "track":
      return lineTrack(row.t, row.nested, ctx);
  }
});

/** "Write N files…": opens the preview for the listed files. On its own so
 *  the running jobs' progress ticks re-render a button and not the page. */
function WriteListedButton({
  libraryId,
  ids,
  onOpen,
}: {
  libraryId: string;
  ids: number[];
  onOpen: () => void;
}) {
  const locked = useMatchLock(libraryId);
  const writing = useBackgroundJobs().some((j) => j.kind === "tag-write" && j.library_id === libraryId);
  return (
    <Button
      variant="outline"
      size="sm"
      className="h-8 gap-1.5"
      disabled={ids.length === 0 || locked || writing}
      title={
        locked
          ? MATCH_LOCK_TITLE
          : writing
            ? "Tags are already being written in this library"
            : ids.length === 0
              ? "Every file listed already says what the library shows"
              : "Preview the changes, then write them to the files listed here"
      }
      onClick={onOpen}
    >
      <HardDriveDownload size={14} />
      {ids.length === 0 ? "Write to files…" : `Write ${ids.length} ${ids.length === 1 ? "file" : "files"}…`}
    </Button>
  );
}

export function SourcesPage({ libraryId }: { libraryId: string }) {
  const [matrix, setMatrix] = useState<TierMatrix | null>(() => matrixCache.get(libraryId) ?? null);
  const [reloadKey, setReloadKey] = useState(0);
  const [filter, setFilter] = useState("");
  const [onlyDisagreeing, setOnlyDisagreeing] = useState(false);
  const [onlyUnwritten, setOnlyUnwritten] = useState(false);
  const [unwritten, setUnwritten] = useState<Unwritten | null>(() => unwrittenCache.get(libraryId) ?? null);
  const canWrite = useTagWriting(libraryId);
  const [writeScope, setWriteScope] = useState<TagWriteScope | null>(null);

  useEffect(() => {
    let cancelled = false;
    if (reloadKey === 0 && !unwrittenCache.has(libraryId)) setUnwritten(null);
    invoke<Record<string, string[]>>("get_unwritten_fields", { libraryId })
      .then((r) => {
        const map: Unwritten = new Map(Object.entries(r).map(([id, fields]) => [Number(id), fields]));
        unwrittenCache.set(libraryId, map);
        if (!cancelled) setUnwritten(map);
      })
      .catch((e) => {
        console.error("Failed to work out what isn't in the files:", e);
        if (!cancelled) setUnwritten(new Map());
      });
    // Only a first visit with nothing cached shows the spinner; a cached
    // arrival and later keys refetch silently behind the rows.
    if (reloadKey === 0 && !matrixCache.has(libraryId)) setMatrix(null);
    invoke<TierMatrix>("get_tier_matrix", { libraryId })
      .then((m) => {
        matrixCache.set(libraryId, m);
        if (!cancelled) setMatrix(m);
      })
      .catch((e) => {
        console.error("Failed to load sources:", e);
        if (!cancelled) setMatrix({ mb_enabled: false, groups: [] });
      });
    return () => {
      cancelled = true;
    };
  }, [libraryId, reloadKey]);

  // Scans and matches rewrite the tiers this page shows.
  useEffect(() => {
    const bump = () => setReloadKey((k) => k + 1);
    window.addEventListener("waverunner:library-rescanned", bump);
    return () => window.removeEventListener("waverunner:library-rescanned", bump);
  }, []);

  // Album tracks are collapsed under their release by default (5K rows
  // otherwise); a filter that hits a track opens its release so the hit is
  // visible. Manual toggles are remembered per release for the visit.
  const [openTracks, setOpenTracks] = useState<Set<number>>(new Set());
  const toggleTracks = useCallback(
    (releaseId: number) =>
      setOpenTracks((prev) => {
        const next = new Set(prev);
        if (next.has(releaseId)) next.delete(releaseId);
        else next.add(releaseId);
        return next;
      }),
    [],
  );
  const q = filter.trim().toLowerCase();
  const hit = useCallback((name: string) => !q || name.toLowerCase().includes(q), [q]);
  // The search finds an album by its own name or its artist's, and then it
  // means all of the album: its tracks don't have to say the word too
  // (their call, 2026-12-23: "ultimate" found the Star Wars box with "0 of
  // 124 tracks"). Otherwise a track answers for itself.
  const albumHit = useCallback(
    (g: TierGroup, r: TierRow) => hit(g.artist_title ?? "") || hit(rowName(r)),
    [hit],
  );
  // The files that are behind and answer the filters: what "Not in the
  // files yet" lists and what the button writes, so the two never differ. A
  // track answers for itself or through its album or artist (filtering for
  // an album means all of it).
  const listed = useMemo(() => {
    const out = new Set<number>();
    if (!matrix || !unwritten || unwritten.size === 0) return out;
    for (const g of matrix.groups) {
      for (const r of g.loose_tracks) {
        if (unwritten.has(r.id) && albumHit(g, r) && (!onlyDisagreeing || rowDisagrees(r.fields))) {
          out.add(r.id);
        }
      }
      for (const r of g.albums) {
        const named = albumHit(g, r);
        const disagreeing = !onlyDisagreeing || rowDisagrees(r.fields);
        for (const t of r.releases.flatMap((rel) => rel.tracks)) {
          if (
            unwritten.has(t.id) &&
            (named || hit(rowName(t))) &&
            (disagreeing || rowDisagrees(t.fields))
          ) {
            out.add(t.id);
          }
        }
      }
    }
    return out;
  }, [matrix, unwritten, hit, albumHit, onlyDisagreeing]);
  const listedIds = useMemo(() => [...listed], [listed]);

  /** `named`: the search already found the track's album (albumHit). */
  const trackKeep = useCallback(
    (t: TierTrack, named: boolean) =>
      onlyUnwritten
        ? listed.has(t.id)
        : (named || hit(rowName(t))) && (!onlyDisagreeing || rowDisagrees(t.fields)),
    [onlyUnwritten, onlyDisagreeing, listed, hit],
  );

  const groups = useMemo(() => {
    if (!matrix) return [];
    if (onlyUnwritten) {
      return matrix.groups
        .map((g) => ({
          ...g,
          albums: g.albums.filter((r) => r.releases.some((rel) => rel.tracks.some((t) => listed.has(t.id)))),
          loose_tracks: g.loose_tracks.filter((r) => listed.has(r.id)),
        }))
        .filter((g) => g.albums.length > 0 || g.loose_tracks.length > 0);
    }
    const keep = (g: TierGroup, r: TierRow) => {
      const named = albumHit(g, r);
      return (
        (named && (!onlyDisagreeing || rowDisagrees(r.fields))) ||
        // An album stays when any of its tracks answers the filter — the
        // track rows are what it opens onto.
        r.releases.some((rel) => rel.tracks.some((t) => trackKeep(t, named)))
      );
    };
    return matrix.groups
      .map((g) => ({
        ...g,
        albums: g.albums.filter((r) => keep(g, r)),
        loose_tracks: g.loose_tracks.filter((r) => keep(g, r)),
      }))
      .filter(
        (g) =>
          g.albums.length > 0 ||
          g.loose_tracks.length > 0 ||
          // An artist-only group (identity facts, or a name beyond the tag's)
          // answers the filters on its own header row.
          (hit(g.artist_title ?? "") && (!onlyDisagreeing || rowDisagrees(g.artist_fields))),
      );
  }, [matrix, hit, albumHit, trackKeep, onlyDisagreeing, onlyUnwritten, listed]);

  // The grid as one flat list of lines (see FlatRow), in display order.
  const flatRows = useMemo<FlatRow[]>(() => {
    const out: FlatRow[] = [];
    // An album the search found by name is all there, opened by hand as
    // without a search; found through its tracks, or with a checkbox on, it
    // shows the tracks that answer.
    const pushTracks = (rel: TierRelease, nested: boolean, named: boolean) => {
      if (rel.tracks.length === 0) return;
      const narrowed = !named || onlyDisagreeing || onlyUnwritten;
      const shown = narrowed ? rel.tracks.filter((t) => trackKeep(t, named)) : rel.tracks;
      const open = narrowed || openTracks.has(rel.id);
      out.push({ key: `tracks-${rel.id}`, kind: "tracks", rel, nested, shown, open, narrowed });
      if (open) for (const t of shown) out.push({ key: `track-${t.id}`, kind: "track", t, nested });
    };
    for (const g of groups) {
      out.push({ key: `artist-${g.artist_id ?? "none"}`, kind: "artist", g });
      if (
        !onlyUnwritten && // who an artist is never goes in a file
        !identityEmpty(g.identity) &&
        !(onlyDisagreeing && !identityRows(g.identity).some((r) => r.cells.mb.length > 0 && r.cells.user.length > 0))
      ) {
        for (const row of identityRows(g.identity)) {
          out.push({ key: `id-${g.artist_id}-${row.key}`, kind: "identity", g, row });
        }
      }
      for (const r of g.loose_tracks) out.push({ key: `${r.kind}-${r.id}`, kind: "row", r });
      for (const r of g.albums) {
        out.push({ key: `${r.kind}-${r.id}`, kind: "row", r });
        const named = albumHit(g, r);
        if (r.releases.length > 1) {
          for (const rel of r.releases) {
            if (onlyUnwritten && !rel.tracks.some((t) => trackKeep(t, named))) continue;
            out.push({ key: `rel-${rel.id}`, kind: "release", rel, album: r });
            pushTracks(rel, true, named);
          }
        } else if (r.releases[0]) {
          pushTracks(r.releases[0], false, named);
        }
      }
    }
    return out;
  }, [groups, openTracks, albumHit, trackKeep, onlyDisagreeing, onlyUnwritten]);

  // Windowed: the matrix runs to thousands of lines; only those near the
  // viewport mount. Lines differ in height by kind, so each is measured as
  // it mounts. The scroller is the Metadata pane, found by the hook.
  const listRef = useRef<HTMLDivElement | null>(null);
  const listWindow = useGridWindow({
    gridRef: listRef,
    count: flatRows.length,
    estimateRowHeight: 44,
    overscan: 20,
    resetKey: `sources|${libraryId}`,
    enabled: matrix !== null,
  });

  // What every line renders against. One object, memoized, so the lines'
  // memo holds across the window's own re-renders (a slice move then
  // re-renders only the lines entering, not the ~60 staying).
  const mbEnabled = matrix?.mb_enabled ?? false;
  const ctx = useMemo<LineCtx>(() => {
    const tiers: LineCtx["tiers"] = [
      { key: "tag", label: "Tags", hint: "What the files say" },
      ...(mbEnabled ? [{ key: "mb" as Tier, label: "MusicBrainz", hint: "What the match said" }] : []),
      { key: "user", label: "Edits", hint: "What you changed" },
    ];
    return {
      tiers,
      cols: `minmax(16rem,1.1fr) repeat(${tiers.length}, minmax(0,1fr))`,
      onlyDisagreeing,
      pending: onlyUnwritten ? unwritten : null,
      toggleTracks,
    };
  }, [mbEnabled, onlyDisagreeing, onlyUnwritten, unwritten, toggleTracks]);

  if (matrix === null) {
    return (
      <div className="absolute inset-0 flex items-center justify-center text-muted-foreground">
        <Spinner className="size-6" />
      </div>
    );
  }

  const { tiers, cols } = ctx;
  const total = matrix.groups.reduce((n, g) => n + g.albums.length + g.loose_tracks.length, 0);

  return (
    // -mx-4: back out of the Metadata pane's padding so the table runs the
    // full width of the page area (user's call, 2026-09-11); the toolbar
    // puts the padding back for itself.
    <div className="-mx-4 pb-8">
      {/* Header styled like the Artists/Albums tab headers ("N of M albums
          identified"): the count large, the rest small caps; one tight row. */}
      <div className="flex flex-wrap items-center gap-3 px-4 py-2">
        <h3 className="text-base font-semibold uppercase tracking-wide text-muted-foreground">
          Sources · <span className="text-xl text-foreground">{total}</span>{" "}
          {total === 1 ? "item" : "items"}
        </h3>
        <span className="text-xs leading-none text-muted-foreground">
          the rightmost column with a value is what waverunner displays
        </span>
        <div className="ml-auto flex flex-wrap items-center gap-3">
          <label className="flex items-center gap-1.5 text-xs leading-none text-muted-foreground">
            <input
              type="checkbox"
              className="align-middle"
              checked={onlyDisagreeing}
              onChange={(e) => setOnlyDisagreeing(e.target.checked)}
            />
            Only where tiers disagree
          </label>
          <label
            className="flex items-center gap-1.5 text-xs leading-none text-muted-foreground"
            title="Files whose tags don't say what the library shows, as of the last scan"
          >
            <input
              type="checkbox"
              className="align-middle"
              checked={onlyUnwritten}
              onChange={(e) => setOnlyUnwritten(e.target.checked)}
            />
            Not in the files yet
          </label>
          <Input
            value={filter}
            onChange={(e) => setFilter(e.target.value)}
            placeholder="Filter by artist or title…"
            className="h-8 w-56 text-sm"
          />
          {canWrite && (
            <WriteListedButton
              libraryId={libraryId}
              ids={listedIds}
              onOpen={() => setWriteScope({ kind: "listed", libraryId, ids: listedIds })}
            />
          )}
        </div>
      </div>

      {groups.length === 0 ? (
        <p className="py-16 text-center text-sm text-muted-foreground">
          {total === 0
            ? "Nothing stored yet — the tiers fill in on the next rescan and matching pass."
            : onlyUnwritten && unwritten === null
              ? "Checking…"
              : onlyUnwritten && unwritten?.size === 0
                ? "Every file already says what the library shows."
                : "Nothing matches the filter."}
        </p>
      ) : (
        // No overflow wrapper: one would become the header's scroll context
        // and break its stickiness against the pane that actually scrolls.
        <div className="border-t">
          {/* Column headings — pinned to the top of the pane as you scroll.
              -top-3 cancels the pane's 12px top padding: sticky pins at the
              scroller's content edge, which left a see-through strip above. */}
          <div
            className="sticky -top-3 z-10 grid border-b bg-background"
            style={{ gridTemplateColumns: cols }}
          >
            <div className="px-3 py-2 text-[11px] font-semibold uppercase tracking-wide text-muted-foreground">
              Item
            </div>
            {tiers.map((t) => (
              <div key={t.key} className="px-3 py-2">
                <p className="text-[11px] font-semibold uppercase tracking-wide text-muted-foreground">
                  {t.label}
                </p>
                <p className="text-[10px] text-muted-foreground/70">{t.hint}</p>
              </div>
            ))}
          </div>

          {/* The lines, windowed: two spacers in the container stand in for
              the ones that aren't mounted (see flatRows / listWindow). */}
          <div ref={listRef} className="window-pad" style={listWindow.padStyle}>
            {flatRows.slice(listWindow.start, listWindow.end).map((row) => (
              <SourceLine key={row.key} row={row} ctx={ctx} />
            ))}
          </div>
        </div>
      )}
      <TagWriteDialog
        scope={writeScope}
        libraryId={libraryId}
        onOpenChange={(open) => {
          if (!open) setWriteScope(null);
        }}
      />
    </div>
  );
}
