import { useState, type ReactElement, type ReactNode } from "react";
import { invoke } from "@tauri-apps/api/core";
import { Disc3, HardDriveDownload, ListEnd, ListPlus, ListStart, Pencil, Tags } from "lucide-react";
import { useTrackLibrary } from "@/hooks/useTrackLibrary";
import { toast } from "@/lib/toast";
import { PlaylistsOfferedContext, ServerLibraryContext } from "@/lib/serverLibrary";
import { useTagWriting } from "@/lib/tagWriting";
import { useMbHidden } from "@/lib/mbVisibility";
import {
  isServerLibrary,
  libraryHasPlaylists,
  type Library,
  type LibraryTrackRow,
  type LoveLevel,
  type MusicQueueItem,
} from "@/types";
import {
  ContextMenu,
  ContextMenuContent,
  ContextMenuItem,
  ContextMenuTrigger,
} from "../ui/context-menu";
import { AddToPlaylistDialog } from "../AddToPlaylistDialog";
import { TrackEditDialog } from "../music/EditDialogs";
import { EditCategoriesDialog, type CategoryEditTarget } from "../music/EditCategoriesDialog";
import { LoveMenuItem } from "../music/LoveButton";
import { MatchDialog } from "../music/MatchDialog";
import { RevealMenuItem } from "../music/RevealMenuItem";
import { TagWriteDialog, type TagWriteScope } from "../music/TagWriteDialog";

/** What the menu and its dialogs act on: the track that was playing when
 *  the menu opened, with its own library. The next track starting must not
 *  swap it out from under an open menu or a half-filled dialog. */
interface Acting {
  item: MusicQueueItem;
  loved: LoveLevel;
  library: Library | null;
}

type OpenDialog = "edit" | "categories" | "match" | "playlist" | null;

/** The now-playing bar's track menu: the one a track row has on the album
 *  and Tracks pages.
 *
 *  What plays need not come from the library being looked at, so nothing
 *  here reads the page's library: the track's own is looked up, and the
 *  shared menu items and dialogs get it through their contexts.
 *
 *  A hook, not a component: the bar unmounts its content when playback
 *  stops, and the dialogs have to outlive that. */
export function useNowPlayingMenu({
  item,
  loved,
  libraries,
  onEnqueue,
  onLibraryChanged,
  onPlaylistsChanged,
}: {
  item: MusicQueueItem | null;
  loved: LoveLevel;
  libraries: Library[];
  onEnqueue: (items: MusicQueueItem[], mode: "next" | "last") => void;
  /** An edit, match or tag write landed on a track of this library. */
  onLibraryChanged: (libraryId: string) => void;
  onPlaylistsChanged: (libraryId: string) => void;
}): { wrap: (target: ReactElement) => ReactNode; dialogs: ReactNode } {
  const trackId = item?.trackId ?? null;
  const owner = useTrackLibrary(trackId);

  const [acting, setActing] = useState<Acting | null>(null);
  const [dialog, setDialog] = useState<OpenDialog>(null);
  // Kept as one object: the dialog re-reads the file whenever its scope is a
  // new one, and the bar redraws several times a second.
  const [writeScope, setWriteScope] = useState<TagWriteScope | null>(null);
  const [categories, setCategories] = useState<{ track: CategoryEditTarget; known: string[] } | null>(null);

  const library = acting?.library ?? null;
  const libraryId = library?.id ?? null;
  const server = isServerLibrary(library);
  const sounds = library?.sounds === true;
  const playlistsOffered = libraryHasPlaylists(library);
  // Asked from the moment the track plays, so the answer is there when the
  // menu opens.
  const playingLibraryId = owner != null && owner.trackId === trackId ? owner.libraryId : null;
  useTagWriting(playingLibraryId);
  useMbHidden(playingLibraryId);
  const tagWriting = useTagWriting(libraryId);
  const mbHidden = useMbHidden(libraryId);

  const editable = library != null && !server;
  const closeDialog = (open: boolean) => {
    if (!open) setDialog(null);
  };
  const changed = () => {
    if (libraryId) onLibraryChanged(libraryId);
  };

  // The categories dialog wants the sound's own and every one in use —
  // the Sounds page has both at hand, the bar asks when it's opened.
  const openCategories = async () => {
    if (!acting || !libraryId) return;
    try {
      const rows = await invoke<LibraryTrackRow[]>("get_music_tracks", { libraryId, sounds: true });
      const row = rows.find((r) => r.id === acting.item.trackId);
      if (!row) return;
      setCategories({
        track: {
          id: row.id,
          title: acting.item.title,
          genres: row.genres,
          fromFolder: row.genres_from_folder,
        },
        known: rows.flatMap((r) => r.genres),
      });
      setDialog("categories");
    } catch (e) {
      toast.error(String(e));
    }
  };

  const provide = (children: ReactNode) => (
    <ServerLibraryContext.Provider value={server}>
      <PlaylistsOfferedContext.Provider value={playlistsOffered}>{children}</PlaylistsOfferedContext.Provider>
    </ServerLibraryContext.Provider>
  );

  const wrap = (target: ReactElement) => (
    <ContextMenu
      onOpenChange={(open) => {
        if (!open || !item) return;
        setActing({
          item,
          loved,
          library: libraries.find((l) => l.id === playingLibraryId) ?? null,
        });
      }}
    >
      <ContextMenuTrigger render={target} />
      <ContextMenuContent>
        {acting &&
          provide(
            <>
              {/* A copy each time: the queue panel tells its rows apart by
                  object, and this one is already in the list being played. */}
              <ContextMenuItem onClick={() => onEnqueue([{ ...acting.item }], "next")}>
                <ListStart size={14} />
                Play next
              </ContextMenuItem>
              <ContextMenuItem onClick={() => onEnqueue([{ ...acting.item }], "last")}>
                <ListEnd size={14} />
                Add to queue
              </ContextMenuItem>
              {editable &&
                (sounds ? (
                  <ContextMenuItem onClick={() => void openCategories()}>
                    <Tags size={14} />
                    Edit categories…
                  </ContextMenuItem>
                ) : (
                  <ContextMenuItem onClick={() => setDialog("edit")}>
                    <Pencil size={14} />
                    Edit metadata
                  </ContextMenuItem>
                ))}
              {/* Loose tracks only — album tracks match through their release pin. */}
              {editable && !sounds && !mbHidden && acting.item.albumId == null && (
                <ContextMenuItem onClick={() => setDialog("match")}>
                  <Disc3 size={14} />
                  Match to MusicBrainz…
                </ContextMenuItem>
              )}
              {editable && !sounds && tagWriting && (
                <ContextMenuItem
                  onClick={() => setWriteScope({ kind: "track", id: acting.item.trackId })}
                >
                  <HardDriveDownload size={14} />
                  Write tags to file…
                </ContextMenuItem>
              )}
              {library && (
                <LoveMenuItem resolve={() => ({ id: acting.item.trackId, loved: acting.loved })} />
              )}
              {playlistsOffered && (
                <ContextMenuItem onClick={() => setDialog("playlist")}>
                  <ListPlus size={14} />
                  Add to playlist
                </ContextMenuItem>
              )}
              {library && <RevealMenuItem resolve={() => acting.item.trackId} />}
            </>,
          )}
      </ContextMenuContent>
    </ContextMenu>
  );

  const dialogs = acting && libraryId && (
    <>
      {provide(
        <AddToPlaylistDialog
          open={dialog === "playlist"}
          onOpenChange={closeDialog}
          libraryId={libraryId}
          entryId={acting.item.trackId}
          entryTitle={acting.item.title}
          onAdded={() => onPlaylistsChanged(libraryId)}
        />,
      )}
      <TrackEditDialog
        trackId={acting.item.trackId}
        libraryId={libraryId}
        open={dialog === "edit"}
        onOpenChange={closeDialog}
        onSaved={changed}
      />
      <EditCategoriesDialog
        libraryId={libraryId}
        track={categories?.track ?? null}
        known={categories?.known ?? []}
        open={dialog === "categories"}
        onOpenChange={closeDialog}
        onSaved={changed}
      />
      {dialog === "match" && (
        <MatchDialog
          kind="track"
          entityId={acting.item.trackId}
          open
          onOpenChange={closeDialog}
          onChanged={changed}
        />
      )}
      <TagWriteDialog
        scope={writeScope}
        libraryId={libraryId}
        onOpenChange={(open) => {
          if (!open) setWriteScope(null);
        }}
        onDone={changed}
      />
    </>
  );

  return { wrap, dialogs };
}
