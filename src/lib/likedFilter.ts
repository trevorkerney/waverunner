import { useMemo, useSyncExternalStore } from "react";
import { invoke } from "@tauri-apps/api/core";
import { currentLoved, lovedVersion, subscribeLoved } from "@/components/music/LoveButton";
import { toast } from "@/lib/toast";
import type { GenreSummary, LibraryCounts, LoveLevel, MusicAlbumDetail, MusicRelease, PlaylistSummary } from "@/types";

/**
 * The library-wide liked-only filter: the "Liked only" button in the bar at
 * the top of a music library's pages (TopBar.tsx). While it's on, every page
 * of that library shows only what has a heart — tracks by their own, albums, artists and genres by holding
 * one — and what is played from a page is what the page shows. Any heart
 * counts, liked or loved.
 *
 * Track rows are told apart by their live heart (LoveButton's store), so one
 * whose heart goes leaves the list at once. The rest needs to know what the
 * hearted tracks are on: the scope, asked from the backend while the filter
 * is on and again whenever a heart or the library changes.
 */
export interface LikedScope {
  tracks: Set<number>;
  albums: Set<number>;
  artists: Set<number>;
  /** Albums with a hearted track this artist is credited on ("Appears on"). */
  creditedAlbums: Map<number, Set<number>>;
  genres: GenreSummary[];
  /** Playlist → items at its top level (hearted tracks and folders). */
  playlists: Map<number, number>;
  trackCount: number;
  soundCount: number;
  looseCount: number;
}

interface RawScope {
  tracks: { id: number; album_id: number | null; sound: boolean; artist_ids: number[] }[];
  artists: number[];
  genres: GenreSummary[];
  playlists: [number, number][];
}

interface LikedState {
  on: ReadonlySet<string>;
  scopes: ReadonlyMap<string, LikedScope>;
}

const SETTING_KEY = "liked_only_libraries";
let state: LikedState = { on: new Set(), scopes: new Map() };
const subs = new Set<() => void>();
const subscribe = (cb: () => void) => {
  subs.add(cb);
  return () => {
    subs.delete(cb);
  };
};
const getState = () => state;
function update(next: Partial<LikedState>) {
  state = { ...state, ...next };
  subs.forEach((fn) => fn());
}

function digest(raw: RawScope): LikedScope {
  const albums = new Set<number>();
  const creditedAlbums = new Map<number, Set<number>>();
  let soundCount = 0;
  let looseCount = 0;
  for (const t of raw.tracks) {
    if (t.sound) {
      soundCount += 1;
      continue;
    }
    if (t.album_id == null) {
      looseCount += 1;
      continue;
    }
    albums.add(t.album_id);
    for (const a of t.artist_ids) {
      const set = creditedAlbums.get(a);
      if (set) set.add(t.album_id);
      else creditedAlbums.set(a, new Set([t.album_id]));
    }
  }
  return {
    tracks: new Set(raw.tracks.map((t) => t.id)),
    albums,
    artists: new Set(raw.artists),
    creditedAlbums,
    genres: raw.genres,
    playlists: new Map(raw.playlists),
    trackCount: raw.tracks.length - soundCount,
    soundCount,
    looseCount,
  };
}

// The newest request per library wins: two hearts in a row ask twice.
const asked = new Map<string, number>();
async function loadScope(libraryId: string) {
  const n = (asked.get(libraryId) ?? 0) + 1;
  asked.set(libraryId, n);
  try {
    const raw = await invoke<RawScope>("get_liked_scope", { libraryId });
    if (asked.get(libraryId) !== n || !state.on.has(libraryId)) return;
    update({ scopes: new Map(state.scopes).set(libraryId, digest(raw)) });
  } catch (e) {
    if (asked.get(libraryId) !== n) return;
    // Nothing to filter by: pages would wait for it forever.
    if (!state.scopes.has(libraryId)) setOn(libraryId, false);
    toast.error("Couldn't work out what is liked in this library", { description: String(e) });
  }
}

function setOn(libraryId: string, on: boolean) {
  const next = new Set(state.on);
  if (on) next.add(libraryId);
  else next.delete(libraryId);
  const scopes = new Map(state.scopes);
  scopes.delete(libraryId);
  update({ on: next, scopes });
  invoke("set_setting", { key: SETTING_KEY, value: JSON.stringify([...next]) }).catch(() => {});
}

export function toggleLikedOnly(libraryId: string) {
  const on = !state.on.has(libraryId);
  setOn(libraryId, on);
  if (on) void loadScope(libraryId);
}

const reloadAll = () => state.on.forEach((id) => void loadScope(id));
window.addEventListener("waverunner:loved-changed", reloadAll);
window.addEventListener("waverunner:library-rescanned", reloadAll);

// Remembered across launches, like the app's other view switches.
invoke<Record<string, string>>("get_settings")
  .then((s) => {
    const saved: unknown = JSON.parse(s[SETTING_KEY] || "[]");
    if (!Array.isArray(saved) || saved.length === 0 || state.on.size > 0) return;
    update({ on: new Set(saved.filter((id): id is string => typeof id === "string")) });
    reloadAll();
  })
  .catch(() => {});

export function useLikedState(): LikedState {
  return useSyncExternalStore(subscribe, getState);
}

/** Whether the library shows only what's liked, and what that is — null
 *  while it is off or still being asked for. */
export function useLikedOnly(libraryId: string | null | undefined): {
  likedOnly: boolean;
  scope: LikedScope | null;
} {
  const s = useLikedState();
  const likedOnly = libraryId != null && s.on.has(libraryId);
  return { likedOnly, scope: likedOnly ? s.scopes.get(libraryId) ?? null : null };
}

const never = () => 0;
/** Changes whenever any heart does, for lists that filter by it (`active`);
 *  a list that doesn't isn't redrawn for it. */
export function useLovedVersion(active: boolean): number {
  return useSyncExternalStore(subscribeLoved, active ? lovedVersion : never);
}

export const isLiked = (t: { id: number; loved: LoveLevel }) => currentLoved(t.id, t.loved) !== null;

/** The release an album shows under the filter: `release` when something on
 *  it has a heart, else the first one where something does. */
export function releaseWithLikes(detail: MusicAlbumDetail, release: MusicRelease | null): MusicRelease | null {
  if (release?.tracks.some(isLiked)) return release;
  return detail.releases.find((r) => r.tracks.some(isLiked)) ?? release;
}

/** A page's track rows, down to the hearted ones while the filter is on. */
export function useLikedRows<T extends { id: number; loved: LoveLevel }>(
  libraryId: string | null | undefined,
  rows: T[] | null,
): T[] | null {
  const { likedOnly } = useLikedOnly(libraryId);
  const hearts = useLovedVersion(likedOnly);
  return useMemo(
    () => (likedOnly && rows ? rows.filter(isLiked) : rows),
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [likedOnly, rows, hearts],
  );
}

/** The sidebar's numbers for a library under the filter. */
export function likedSidebar(
  scope: LikedScope,
  playlists: PlaylistSummary[],
): { counts: LibraryCounts; genres: GenreSummary[]; playlists: PlaylistSummary[] } {
  return {
    counts: {
      artists: scope.artists.size,
      albums: scope.albums.size,
      tracks: scope.trackCount,
      sounds: scope.soundCount,
    },
    genres: scope.genres,
    playlists: playlists.map((p) => ({ ...p, root_item_count: scope.playlists.get(p.id) ?? p.root_item_count })),
  };
}
