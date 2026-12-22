import type { EpisodeRef, PlayerContext } from "@/types";

/**
 * Next / previous episode in a show's play order.
 *
 * A season can hold two rows with one episode number: two files for the same
 * episode (a media server lists both, and so does a folder scan). Stepping
 * through a show treats them as one stop — finishing episode 7 goes on to
 * episode 8, not to the other file for 7. Either file can still be played by
 * picking it from the list.
 */

/** Two rows that are files for one episode: same season, same number. */
function sameEpisode(a: EpisodeRef, b: EpisodeRef): boolean {
  return a.episodeNumber != null && a.seasonId === b.seasonId && a.episodeNumber === b.episodeNumber;
}

/** The index of the episode after `index`, or -1 when there is none. */
export function nextEpisodeIndex(episodes: EpisodeRef[], index: number): number {
  const current = episodes[index];
  if (!current) return -1;
  for (let i = index + 1; i < episodes.length; i++) {
    if (!sameEpisode(current, episodes[i])) return i;
  }
  return -1;
}

/** The index of the episode before `index` — its first file — or -1. */
export function previousEpisodeIndex(episodes: EpisodeRef[], index: number): number {
  const current = episodes[index];
  if (!current) return -1;
  let i = index - 1;
  while (i >= 0 && sameEpisode(current, episodes[i])) i--;
  if (i < 0) return -1;
  while (i > 0 && sameEpisode(episodes[i], episodes[i - 1])) i--;
  return i;
}

/**
 * What plays after / before the current item, whatever is being played
 * through: a show's episodes, or a playlist's items. -1 = nothing (the end,
 * or something that isn't part of a sequence).
 *
 * A playlist is stepped through exactly as it is ordered — two files for one
 * episode are both stops there, since each was put in on purpose.
 */
export function nextIndex(ctx: PlayerContext): number {
  if (ctx.kind === "episode") return nextEpisodeIndex(ctx.episodes, ctx.index);
  if (ctx.kind === "playlist") return ctx.index + 1 < ctx.items.length ? ctx.index + 1 : -1;
  return -1;
}

export function previousIndex(ctx: PlayerContext): number {
  if (ctx.kind === "episode") return previousEpisodeIndex(ctx.episodes, ctx.index);
  if (ctx.kind === "playlist") return ctx.index > 0 ? ctx.index - 1 : -1;
  return -1;
}
