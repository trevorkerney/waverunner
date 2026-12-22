import type { ServerView } from "@/types";

/** Words for media servers and the libraries on them (see the Servers
 *  dialog, the create dialog's server source, "Manage server libraries…"). */

/** "Jellyfin" / "Subsonic" for a saved server's kind. */
export function serverKindLabel(kind: string): string {
  return kind === "jellyfin" ? "Jellyfin" : kind === "subsonic" ? "Subsonic" : kind;
}

/** What a server calls one of its own libraries' types. */
export function viewKindLabel(kind: string): string {
  switch (kind) {
    case "movies": return "Movies";
    case "tvshows": return "Shows";
    case "mixed": return "Movies & shows";
    case "music": return "Music";
    case "musicvideos": return "Music videos";
    case "books": return "Books";
    case "homevideos": return "Home videos";
    default: return kind;
  }
}

/** The app's name for a library format ("video" | "music"). */
export function formatLabel(format: string): string {
  return format === "video" ? "Video" : format === "music" ? "Audio" : format;
}

/** A name for a library made from these server libraries: the one
 *  library's own name, or the format's usual one for several. */
export function suggestedLibraryName(format: string, views: ServerView[]): string {
  if (views.length === 1) return views[0].name;
  if (format === "music") return "Music";
  const kinds = new Set(views.map((v) => v.kind));
  if (kinds.size === 1 && kinds.has("movies")) return "Movies";
  if (kinds.size === 1 && kinds.has("tvshows")) return "TV";
  return "Movies & TV";
}
