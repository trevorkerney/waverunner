import { createContext, useContext } from "react";

/** Whether the library on show comes from a media server (see
 *  isServerLibrary in types.ts). App provides it around the page area, so
 *  every page and every shared menu item under it reads one answer without
 *  a prop threaded through each call site.
 *
 *  A server library is browse-and-play, plus hearts and (where the server
 *  can hold them) playlists: its catalogue is the server's, re-copied on
 *  every refresh. So the tools that change a library — editing, matching,
 *  combining, covers, Reveal in Explorer — are not offered on it. Each of
 *  them returns as its own step, once what it writes has somewhere to live
 *  that a refresh keeps.
 *
 *  Hearts ARE offered, with ONE tier (liked, drawn filled): a heart is the
 *  account's favourite or star on the server, which holds a yes or a no.
 *  Pages that speak of two tiers (a Loved filter, a Most loved sort) show
 *  only the liked half there. */
export const ServerLibraryContext = createContext(false);

export function useServerLibrary(): boolean {
  return useContext(ServerLibraryContext);
}

/** Whether the library on show has playlists (libraryHasPlaylists in
 *  types.ts) — what "Add to playlist" items ask. True outside a provider:
 *  every local library has them.
 *
 *  A server library's playlists are the SERVER's own (the account's
 *  playlists there): a name and items in an order — tracks, or movies
 *  and episodes. Jellyfin keeps one of each; a Subsonic server takes the
 *  same song as often as it is added (PlaylistPresence.one_of_each).
 *  What the server has nowhere to keep isn't offered on them — folders
 *  inside a playlist, saved orders, playlist covers, notes. */
export const PlaylistsOfferedContext = createContext(true);

export function usePlaylistsOffered(): boolean {
  return useContext(PlaylistsOfferedContext);
}

/** Is this track or episode path a server item's (not a file here)? */
export function isServerPath(path: string | null | undefined): boolean {
  return !!path && path.startsWith("wrsrv://");
}
