import { useEffect, useRef, useState, type Dispatch, type SetStateAction } from "react";
import { open } from "@tauri-apps/plugin-dialog";
import {
  Dialog,
  DialogBody,
  DialogContent,
  DialogHeader,
  DialogTitle,
  DialogFooter,
  DialogTransition,
} from "@/components/ui/dialog";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import {
  ToggleGroup,
  ToggleGroupItem,
} from "@/components/ui/toggle-group";
import {
  Tooltip,
  TooltipContent,
  TooltipProvider,
  TooltipTrigger,
} from "@/components/ui/tooltip";
import { Switch } from "@/components/ui/switch";
import { Spinner } from "@/components/ui/spinner";
import { invoke } from "@tauri-apps/api/core";
import { useLibraryRuns } from "@/hooks/libraryRuns";
import { ServersDialog, ServerSignInDialog } from "@/components/ServersDialog";
import { ServerViewChecklist } from "@/components/ServerViews";
import { ServerKindBadge } from "@/components/ServerKindBadge";
import { suggestedLibraryName } from "@/lib/servers";
import type { Library, ServerPluginSeen, ServerSummary, ServerView } from "@/types";
import { BookOpen, FolderOpen, Film, Minus, Music, Server, HardDrive, Plus, Tv, Waves, X } from "lucide-react";

/** Create a library: name, format, source — folders, or a saved media
 *  server and which of its libraries — and the online-metadata choice.
 *  Confirm hands off to the run controller (hooks/libraryRuns) and closes —
 *  the scan shows in place of the library's page, and the match question
 *  follows as a banner there. (This used to be a four-step wizard modal that
 *  held the scan and the matching pass; retired 2026-09-22.) */

interface CreateLibraryDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  /** The libraries there already are: the suggested name steers clear of theirs. */
  libraries: Library[];
  /** "manage servers…" removed a server, and these libraries with it. */
  onLibrariesRemoved: (libraryIds: string[]) => void;
}

/** `base`, or `base (1)`, `base (2)`… — the first no library is called yet
 *  (compared without regard to case). */
function freeLibraryName(base: string, libraries: Library[]): string {
  const taken = new Set(libraries.map((l) => l.name.trim().toLowerCase()));
  if (!taken.has(base.toLowerCase())) return base;
  for (let n = 1; ; n++) {
    const candidate = `${base} (${n})`;
    if (!taken.has(candidate.toLowerCase())) return candidate;
  }
}

export function CreateLibraryDialog({
  open: isOpen,
  onOpenChange,
  libraries,
  onLibrariesRemoved,
}: CreateLibraryDialogProps) {
  const { createLibrary } = useLibraryRuns();
  // Never filled in for the user. Left empty, the library takes the name the
  // field shows as its placeholder (see `suggestedName`).
  const [name, setName] = useState("");
  // Folders are tagged by kind: movies vs TV shows (video) or music. At least
  // one folder for the chosen format is required.
  const [moviePaths, setMoviePaths] = useState<string[]>([""]);
  const [showPaths, setShowPaths] = useState<string[]>([""]);
  const [musicPaths, setMusicPaths] = useState<string[]>([""]);
  // A Sounds library's folders (ambient/rain/etc): everything under them is
  // a sound. A music library has none.
  const [soundsPaths, setSoundsPaths] = useState<string[]>([""]);
  const [format, setFormat] = useState("video");
  // Audio only: a SOUNDS library (Library.sounds) instead of a music one —
  // rain, ambience, effects; no artists or albums, sorted by category.
  const [soundsType, setSoundsType] = useState(false);
  // 'server' (the default, for every format) takes its catalogue from a
  // saved media server (see ServersDialog) and plays from it: pick the
  // server, tick which of its own libraries feed this one. 'local' reads
  // folders.
  const [source, setSource] = useState("server");
  const [servers, setServers] = useState<ServerSummary[] | null>(null);
  const [serverId, setServerId] = useState<string | null>(null);
  const [views, setViews] = useState<ServerView[] | null>(null);
  const [viewsError, setViewsError] = useState<string | null>(null);
  const [checked, setChecked] = useState<Set<string>>(new Set());
  // "add a server…" — the sign-in box, over this dialog.
  const [addServerOpen, setAddServerOpen] = useState(false);
  // "manage servers…" — the Servers dialog, over this one; closing it comes
  // back here.
  const [serversOpen, setServersOpen] = useState(false);
  // The server whose libraries `views` holds (or is being asked for).
  const viewsOfRef = useRef<string | null>(null);
  // Bumped to ask the picked server for its libraries again.
  const [viewsEpoch, setViewsEpoch] = useState(0);
  // Per-library opt-out of online metadata (MusicBrainz / TMDB+OMDB),
  // recorded at creation. Default ON; "off" is the stored choice.
  const [onlineMetadata, setOnlineMetadata] = useState(true);
  const bodyRef = useRef<HTMLDivElement | null>(null);
  // Counts the opens: the server-libraries change-over box is made anew for
  // each (see where it is used).
  const [openEpoch, setOpenEpoch] = useState(0);

  useEffect(() => {
    if (!isOpen) return;
    setOpenEpoch((n) => n + 1);
    setName("");
    setMoviePaths([""]);
    setShowPaths([""]);
    setMusicPaths([""]);
    setSoundsPaths([""]);
    setFormat("video");
    setSoundsType(false);
    setSource("server");
    setServers(null);
    setServerId(null);
    setViews(null);
    setViewsError(null);
    setChecked(new Set());
    viewsOfRef.current = null;
    setAddServerOpen(false);
    setServersOpen(false);
    setOnlineMetadata(true);
    // The dialog stays mounted between opens and keeps its scroll; a fresh
    // open starts at the top.
    if (bodyRef.current) bodyRef.current.scrollTop = 0;
    let stale = false;
    void invoke<ServerSummary[]>("server_list")
      .then((list) => {
        if (stale) return;
        setServers(list);
        // The only saved server needs no picking.
        if (list.length === 1) setServerId(list[0].id);
      })
      .catch((e) => {
        console.error("Failed to list servers:", e);
        if (!stale) setServers([]);
      });
    return () => {
      stale = true;
    };
  }, [isOpen]);

  // The dialog stays mounted while closed. Left on another format or source,
  // the next open would play their change-over back to the defaults in front
  // of the user — so go back once the close has faded, where nobody sees it.
  useEffect(() => {
    if (isOpen) return;
    // The Servers dialog over this one goes with it — after it, as an
    // effect, so the shell closes once from what was on show.
    setServersOpen(false);
    const t = window.setTimeout(() => {
      setFormat("video");
      setSoundsType(false);
      setSource("server");
    }, 400);
    return () => window.clearTimeout(t);
  }, [isOpen]);

  const server = source === "server";
  const sounds = format === "music" && soundsType;

  // The picked server's own libraries, asked for when it is picked — once,
  // whichever source is showing: a switch to folders and back must find the
  // list (and its ticks) still there, or the form would shrink to a
  // "loading" line and throw the scroll position to the top.
  // Asked again after "manage servers…" (viewsEpoch): which of them are
  // already in a library may have changed. The list on show stays until the
  // new one is in.
  useEffect(() => {
    if (!isOpen || !serverId) return;
    let stale = false;
    if (viewsOfRef.current !== serverId) setViews(null);
    viewsOfRef.current = serverId;
    setViewsError(null);
    void invoke<ServerView[]>("server_views", { serverId })
      .then((found) => {
        if (!stale) setViews(found);
      })
      .catch((e) => {
        if (!stale) setViewsError(String(e));
      });
    return () => {
      stale = true;
    };
  }, [isOpen, serverId, viewsEpoch]);

  // Which Jellyfin servers have the waverunner plugin — their badge says so.
  // The list carries the stored answer (ServerSummary.plugin), so the badge
  // is right from the first paint; each server is then asked when the list
  // comes in (the open, and the way back from "manage servers…"), since the
  // plugin can be installed or removed at any time, and what it says now
  // goes over the stored answer.
  const [pluginNow, setPluginNow] = useState<Map<string, boolean>>(new Map());
  useEffect(() => {
    if (!isOpen || !servers) return;
    let stale = false;
    for (const s of servers) {
      if (s.kind !== "jellyfin" || !s.signed_in) continue;
      invoke<ServerPluginSeen | null>("server_plugin_ask", { serverId: s.id })
        .then((seen) => {
          if (stale) return;
          setPluginNow((prev) => {
            if (prev.get(s.id) === (seen !== null)) return prev;
            return new Map(prev).set(s.id, seen !== null);
          });
        })
        // Unreachable just now: the badge stays as it was.
        .catch(() => {});
    }
    return () => {
      stale = true;
    };
  }, [isOpen, servers]);

  // Back from "manage servers…": servers may have been added, removed or
  // signed in to again, and libraries may have gone with them.
  function serversClosed() {
    setServersOpen(false);
    if (!isOpen) return;
    void invoke<ServerSummary[]>("server_list")
      .then((list) => {
        setServers(list);
        const kept = list.some((s) => s.id === serverId) ? serverId : list.length === 1 ? list[0].id : null;
        if (kept === null) {
          viewsOfRef.current = null;
          setViews(null);
          setViewsError(null);
        }
        setServerId(kept);
        setViewsEpoch((n) => n + 1);
      })
      .catch((e) => console.error("Failed to list servers:", e));
  }

  // The ticks start on what no library here holds yet, and start over with
  // the server, the format (a Video library takes the server's movie and
  // show libraries, an Audio one its music) or the audio type. They are
  // kept while the source is on folders.
  // A Sounds library starts on less: the server calls its sounds a music
  // library like any other, and reading somebody's music as sounds is not a
  // default — only an untaken one NAMED for sounds starts ticked.
  useEffect(() => {
    if (!views) {
      setChecked(new Set());
      return;
    }
    const fresh = views.filter(
      (v) =>
        v.format === format &&
        v.used_by.length === 0 &&
        (!sounds || v.name.toLowerCase().includes("sound")),
    );
    setChecked(new Set(fresh.map((v) => v.id)));
  }, [views, format, sounds]);

  function toggleView(viewId: string) {
    if (!views) return;
    const next = new Set(checked);
    if (next.has(viewId)) next.delete(viewId);
    else next.add(viewId);
    setChecked(next);
  }

  const validMoviePaths = moviePaths.filter((p) => p.trim() !== "");
  const validShowPaths = showPaths.filter((p) => p.trim() !== "");
  const validMusicPaths = musicPaths.filter((p) => p.trim() !== "");
  const validSoundsPaths = soundsPaths.filter((p) => p.trim() !== "");
  const totalValidPaths = sounds
    ? validSoundsPaths.length
    : format === "music"
      ? validMusicPaths.length
      : validMoviePaths.length + validShowPaths.length;

  // In the server's own order.
  const tickedViews = (views ?? []).filter((v) => checked.has(v.id));
  const viewIds = tickedViews.map((v) => v.id);
  const serverReady = serverId !== null && viewIds.length > 0;

  // The name field's placeholder, and the library's name when the field is
  // left empty. It follows what is chosen below — the ticked server
  // libraries, or which kinds of folder are filled in — and takes a number,
  // "Movies & TV (1)", when a library is already called that.
  const suggestedBase = sounds
    ? server && tickedViews.length === 1
      ? tickedViews[0].name
      : "Sounds"
    : server
    ? suggestedLibraryName(format, tickedViews)
    : format === "music"
      ? "Music"
      : validMoviePaths.length > 0 && validShowPaths.length === 0
        ? "Movies"
        : validShowPaths.length > 0 && validMoviePaths.length === 0
          ? "TV"
          : "Movies & TV";
  const suggestedName = freeLibraryName(suggestedBase, libraries);
  const finalName = name.trim() === "" ? suggestedName : name;

  function handleCreate() {
    if (server) {
      if (!serverId || viewIds.length === 0) return;
      // Matching is a files-side tool: a server library never gets the pass.
      void createLibrary({
        name: finalName,
        paths: [],
        format,
        onlineMetadata: false,
        server: { serverId, viewIds },
        sounds,
      });
      onOpenChange(false);
      return;
    }
    if (totalValidPaths === 0) return;
    if (sounds) {
      // Nothing online knows a recording of rain: never matched.
      void createLibrary({
        name: finalName,
        paths: validSoundsPaths.map((path) => ({ path, kind: "sounds" })),
        format,
        onlineMetadata: false,
        sounds: true,
      });
      onOpenChange(false);
      return;
    }
    const paths =
      format === "music"
        ? validMusicPaths.map((path) => ({ path, kind: "music" }))
        : [
            ...validMoviePaths.map((path) => ({ path, kind: "movie" })),
            ...validShowPaths.map((path) => ({ path, kind: "show" })),
          ];
    // The controller owns the scan from here (it reports failures itself).
    void createLibrary({ name: finalName, paths, format, onlineMetadata });
    onOpenChange(false);
  }

  return (
    <>
    <Dialog open={isOpen} onOpenChange={onOpenChange}>
      <DialogContent width="30rem" height="42rem" className="gap-0 px-0">
        <DialogHeader className="px-4 pb-2">
          <DialogTitle>Create Library</DialogTitle>
        </DialogHeader>
        {/* Static frame: the form scrolls inside it (folder lists grow).
            scrollbar-lane-4: the bar's lane is always reserved, inside the
            right-hand 16px, so the form doesn't shift when the bar shows. */}
        <DialogBody ref={bodyRef} className="scrollbar-lane-4 overflow-x-hidden">
          {/* min-w-0 down the chain: long unbreakable paths must truncate
              with an ellipsis instead of widening the modal. */}
          <div className="grid min-w-0 gap-6 py-4 pl-4">
            <div className="grid gap-2">
              <Label htmlFor="name">Name</Label>
              <Input
                id="name"
                value={name}
                onChange={(e) => setName(e.target.value)}
                placeholder={suggestedName}
                autoComplete="off"
              />
            </div>
            <div className="grid gap-2">
              <Label>Format</Label>
              <ToggleGroup
                value={[format]}
                onValueChange={(v) => {
                  const next = v.includes("video") ? "video" : v.includes("music") ? "music" : null;
                  if (next === null || next === format) return;
                  setFormat(next);
                  setSoundsType(false);
                  // Each format starts on its own default source: the one
                  // picked under another format is not carried over.
                  setSource("server");
                }}
                spacing={1}
                className="grid w-full grid-cols-4 gap-3"
              >
                <ToggleGroupItem
                  value="video"
                  className="flex h-auto flex-col items-center gap-2 rounded border border-border px-2 py-4 data-[state=on]:border-primary data-[state=on]:bg-accent"
                >
                  <Film size={28} />
                  <span className="text-sm font-medium">Video</span>
                </ToggleGroupItem>
                {/* The stored format is still "music" — only the label changed. */}
                <ToggleGroupItem
                  value="music"
                  className="flex h-auto flex-col items-center gap-2 rounded border border-border px-2 py-4 data-[state=on]:border-primary data-[state=on]:bg-accent"
                >
                  <Music size={28} />
                  <span className="text-sm font-medium">Audio</span>
                </ToggleGroupItem>
                {/* Not implemented yet — shown disabled so the direction is
                    visible. */}
                <TooltipProvider>
                  <Tooltip>
                    <TooltipTrigger
                      render={
                        <ToggleGroupItem
                          value="books"
                          aria-disabled
                          className="flex h-auto cursor-not-allowed flex-col items-center gap-2 rounded border border-border px-2 py-4 opacity-50"
                        >
                          <BookOpen size={28} />
                          <span className="text-sm font-medium">Books</span>
                        </ToggleGroupItem>
                      }
                    />
                    <TooltipContent>Coming soon™&#xFE0E;. Books and audiobooks.</TooltipContent>
                  </Tooltip>
                </TooltipProvider>
                <TooltipProvider>
                  <Tooltip>
                    <TooltipTrigger
                      render={
                        <ToggleGroupItem
                          value="livetv"
                          aria-disabled
                          className="flex h-auto cursor-not-allowed flex-col items-center gap-2 rounded border border-border px-2 py-4 opacity-50"
                        >
                          <Tv size={28} />
                          <span className="text-sm font-medium">Live TV</span>
                        </ToggleGroupItem>
                      }
                    />
                    <TooltipContent>Coming soon™&#xFE0E;. Live TV over IPTV.</TooltipContent>
                  </Tooltip>
                </TooltipProvider>
              </ToggleGroup>
            </div>
            {/* Everything below the format tiles is per-format — source,
                folders, online metadata — so the whole block fades out and
                back in together on a format change. Video and audio happen
                to share the source + toggle today; future formats won't. */}
            <DialogTransition contentKey={format}>
            <div className="grid gap-6">
            {/* Audio comes in two kinds. The line under the tiles is one
                line for either, so picking doesn't move what is below. */}
            {format === "music" && (
              <div className="grid gap-2">
                <Label>Type</Label>
                <ToggleGroup
                  value={[soundsType ? "sounds" : "music"]}
                  onValueChange={(v) => {
                    if (v.includes("sounds")) setSoundsType(true);
                    else if (v.includes("music")) setSoundsType(false);
                  }}
                  spacing={1}
                  className="grid w-full grid-cols-2 gap-3"
                >
                  <ToggleGroupItem
                    value="music"
                    className="flex h-auto items-center justify-center gap-2 rounded border border-border px-4 py-2.5 data-[state=on]:border-primary data-[state=on]:bg-accent"
                  >
                    <Music size={16} />
                    <span className="text-sm font-medium">Music</span>
                  </ToggleGroupItem>
                  <ToggleGroupItem
                    value="sounds"
                    className="flex h-auto items-center justify-center gap-2 rounded border border-border px-4 py-2.5 data-[state=on]:border-primary data-[state=on]:bg-accent"
                  >
                    <Waves size={16} />
                    <span className="text-sm font-medium">Sounds</span>
                  </ToggleGroupItem>
                </ToggleGroup>
                <p className="px-1 text-xs text-muted-foreground">
                  {soundsType
                    ? "Rain, ambience, effects. No artists or albums, just categories."
                    : "Artists, albums and tracks."}
                </p>
              </div>
            )}
            <div className="grid gap-2">
              <Label>Source</Label>
              <ToggleGroup
                value={[server ? "server" : "local"]}
                onValueChange={(v) => {
                  if (v.includes("server")) setSource("server");
                  else if (v.includes("local")) setSource("local");
                }}
                spacing={1}
                className="grid w-full grid-cols-2 gap-3"
              >
                <ToggleGroupItem
                  value="server"
                  className="flex h-auto flex-col items-center gap-2 rounded border border-border px-4 py-5 data-[state=on]:border-primary data-[state=on]:bg-accent"
                >
                  <Server size={32} />
                  <span className="text-sm font-medium">Media server</span>
                </ToggleGroupItem>
                <ToggleGroupItem
                  value="local"
                  className="flex h-auto flex-col items-center gap-2 rounded border border-border px-4 py-5 data-[state=on]:border-primary data-[state=on]:bg-accent"
                >
                  <HardDrive size={32} />
                  <span className="text-sm font-medium">Local folders</span>
                </ToggleGroupItem>
              </ToggleGroup>
            </div>
            {/* The source's own fields change over the same way (fade,
                resize, fade) under tiles that stay put. Swapped outright, a
                shorter form threw the scroll position upward in one jump;
                resized, a body scrolled to its bottom stays there.
                key={format}: a format change resets the source, and that
                must arrive inside the format's own change-over, not start
                a second one of its own behind it.
                The audio type changes the folder fields too (a Sounds
                library has sounds folders only); a server's list is the
                same for both, so it stays put. */}
            <DialogTransition key={format} contentKey={server ? "server" : sounds ? "local-sounds" : "local"}>
            <div className="grid gap-6">
              {server ? (
                // No gap between the two: the libraries block brings its own
                // space above (pt-6), inside the box that grows and shrinks
                // with it — an empty box must not leave a gap behind.
                <div className="grid">
                  <div className="grid gap-2">
                    <Label>Server</Label>
                    <div className="grid gap-1">
                      {servers === null ? (
                        <p className="flex items-center gap-2 px-1 text-xs text-muted-foreground">
                          <Spinner className="size-3" /> Loading…
                        </p>
                      ) : servers.length === 0 ? (
                        <p className="px-1 text-xs text-muted-foreground">
                          No servers yet. Add a Jellyfin server, or a Subsonic-type one such as
                          Navidrome.
                        </p>
                      ) : (
                        servers.map((s) => (
                          <button
                            key={s.id}
                            type="button"
                            onClick={() => setServerId(s.id)}
                            // items-baseline: three text sizes in one row. Centred
                            // as boxes, the badge's capitals land half a pixel
                            // above the others' baseline and render a pixel high.
                            // 6.5 / 5.5 rather than py-1.5: at the app's 1.1×
                            // zoom the text snaps up a pixel, and this half
                            // pixel is what puts it back in the middle.
                            className={`flex items-baseline gap-2 rounded-md border px-2 pb-[5.5px] pt-[6.5px] text-left ${
                              serverId === s.id ? "border-primary bg-accent" : "hover:bg-muted/50"
                            }`}
                          >
                            {/* The address, not the server's own name: that is
                                often just its type, which the badge says. */}
                            <span className="min-w-0 truncate text-xs" title={s.url}>
                              {s.url}
                            </span>
                            {/* The account sits right after the address (their
                                call, 2026-12-21), a little further off than the
                                row's own gap; the badge keeps the right edge. */}
                            <span className="ml-1 min-w-0 max-w-[45%] truncate text-[11px] leading-4 text-muted-foreground">
                              {s.username}
                            </span>
                            <span className="flex-1" />
                            <ServerKindBadge kind={s.kind} plugin={pluginNow.get(s.id) ?? s.plugin} />
                          </button>
                        ))
                      )}
                      {/* The same quiet link as "add folder"; across from it,
                          the way to the Servers dialog (sign in again,
                          remove a server), which opens over this one. */}
                      <div className="flex items-center justify-between">
                        <button
                          type="button"
                          onClick={() => setAddServerOpen(true)}
                          className="group/add flex w-fit items-center gap-1 px-2 pb-0 pt-0.5 text-xs text-foreground"
                        >
                          {/* -translate-y-px: centred on the line box the icon
                              rides the baseline, a pixel under the middle of
                              the letters. */}
                          <Plus size={10} className="shrink-0 -translate-y-px" />
                          <span className="leading-none group-hover/add:underline">add a server…</span>
                        </button>
                        {/* Nothing to manage until a server is saved. */}
                        {servers !== null && servers.length > 0 && (
                          <button
                            type="button"
                            onClick={() => setServersOpen(true)}
                            className="group/manage flex w-fit items-center gap-1 px-2 pb-0 pt-0.5 text-xs text-foreground"
                          >
                            <Minus size={10} className="shrink-0 -translate-y-px" />
                            <span className="leading-none group-hover/manage:underline">manage servers…</span>
                          </button>
                        )}
                      </div>
                    </div>
                  </div>
                  {/* The picked server's libraries change over like the rest
                      of the form (fade, resize, fade) when another server is
                      picked, and grow in on the first pick (their call,
                      2026-12-21) — they used to be swapped outright.
                      key={openEpoch}: a fresh box per open, so the only
                      server's list, picked for the user as the dialog
                      opens, is simply there and doesn't play a change-over
                      of its own behind the dialog's entrance. */}
                  <DialogTransition key={openEpoch} contentKey={serverId ?? "none"}>
                  {serverId !== null && (
                    <div className="grid gap-2 pt-6">
                      {/* A server has no "sounds" type: its sounds sit in a
                          music library, which this one reads as sounds. */}
                      <Label>{format === "video" ? "Movie and show libraries" : "Music libraries"}</Label>
                      {viewsError ? (
                        <p className="px-1 text-xs text-destructive">{viewsError}</p>
                      ) : views === null ? (
                        <p className="flex items-center gap-2 px-1 text-xs text-muted-foreground">
                          <Spinner className="size-3" /> Asking the server…
                        </p>
                      ) : (
                        <ServerViewChecklist
                          views={views}
                          format={format}
                          checked={checked}
                          onToggle={toggleView}
                        />
                      )}
                    </div>
                  )}
                  </DialogTransition>
                </div>
              ) : sounds ? (
                <div className="grid gap-6">
                  <FolderSection
                    label="Sounds folders"
                    paths={soundsPaths}
                    setPaths={setSoundsPaths}
                  />
                </div>
              ) : format === "music" ? (
                <div className="grid gap-6">
                  <FolderSection
                    label="Music folders"
                    paths={musicPaths}
                    setPaths={setMusicPaths}
                  />
                </div>
              ) : (
                <div className="grid gap-6">
                  <FolderSection
                    label="Movie folders"
                    paths={moviePaths}
                    setPaths={setMoviePaths}
                  />
                  <FolderSection
                    label="TV Show folders"
                    paths={showPaths}
                    setPaths={setShowPaths}
                  />
                </div>
              )}
            {!server && !sounds && (
            <div className="flex items-center gap-3 rounded-md border px-3 py-2.5">
              <div className="min-w-0 flex-1">
                <p className="text-sm font-medium">Online metadata</p>
                <p className="text-xs text-muted-foreground">
                  {format === "music"
                    ? "Identify albums and artists on MusicBrainz."
                    : "Identify movies and shows on TMDB and OMDB."}{" "}
                  Off keeps this library fully offline — changeable later in Library
                  settings.
                </p>
              </div>
              <Switch checked={onlineMetadata} onCheckedChange={setOnlineMetadata} />
            </div>
            )}
            </div>
            </DialogTransition>
            </div>
            </DialogTransition>
          </div>
        </DialogBody>

        <DialogFooter className="mx-0 -mb-4 items-center px-4">
          <Button variant="outline" onClick={() => onOpenChange(false)}>
            Cancel
          </Button>
          <Button
            onClick={handleCreate}
            disabled={server ? !serverReady : totalValidPaths === 0}
          >
            Create
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
    {/* Outside the dialog above: it joins the modal stack on its own, over
        this one, and returns here with the new server picked. */}
    <ServerSignInDialog
      open={addServerOpen}
      onOpenChange={setAddServerOpen}
      onDone={(saved) => {
        setAddServerOpen(false);
        setServers((prev) => [...(prev ?? []).filter((s) => s.id !== saved.id), saved]);
        setServerId(saved.id);
      }}
    />
    <ServersDialog
      open={serversOpen}
      onOpenChange={(o) => { if (!o) serversClosed(); }}
      onLibrariesRemoved={onLibrariesRemoved}
      over={{ closeAll: () => onOpenChange(false) }}
    />
    </>
  );
}

/** A repeatable folder picker for one media kind (movies, shows, or music). */
function FolderSection({
  label,
  paths,
  setPaths,
}: {
  label: string;
  paths: string[];
  setPaths: Dispatch<SetStateAction<string[]>>;
}) {
  function updatePath(index: number, value: string) {
    setPaths((prev) => prev.map((p, i) => (i === index ? value : p)));
  }
  function addPath() {
    setPaths((prev) => [...prev, ""]);
  }
  function removePath(index: number) {
    setPaths((prev) => prev.filter((_, i) => i !== index));
  }
  async function browsePath(index: number) {
    const selected = await open({ directory: true, multiple: false });
    if (selected) updatePath(index, selected as string);
  }

  return (
    <div className="grid gap-2">
      <Label>{label}</Label>
      <div className="grid gap-2">
        {paths.map((p, i) => (
          <div key={i} className="flex gap-2">
            <Input
              value={p}
              onChange={(e) => updatePath(i, e.target.value)}
              placeholder="Select a folder..."
              className="flex-1"
            />
            <Button variant="outline" onClick={() => browsePath(i)} className="h-9 w-9 shrink-0 p-0">
              <FolderOpen size={16} />
            </Button>
            {paths.length > 1 && (
              <Button variant="outline" onClick={() => removePath(i)} className="h-9 w-9 shrink-0 p-0">
                <X size={16} />
              </Button>
            )}
          </div>
        ))}
        {/* A quiet inline link, not a full-width row: takes the space it
            needs, no hover background, underline on hover. */}
        <button
          type="button"
          onClick={addPath}
          className="group/add flex w-fit items-center gap-1 px-2 pb-0 pt-0.5 text-xs text-foreground"
        >
          <Plus size={12} className="shrink-0" />
          <span className="leading-none group-hover/add:underline">add folder</span>
        </button>
      </div>
    </div>
  );
}
