import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { toast } from "@/lib/toast";
import { ListMusic, FolderPlus } from "lucide-react";
import {
  Dialog,
  DialogBody,
  DialogContent,
  DialogHeader,
  DialogTitle,
  DialogFooter,
} from "@/components/ui/dialog";
import { Button } from "@/components/ui/button";
import { Skeleton, useSkeletonDelay } from "@/components/ui/skeleton";
import { ConfirmDialog } from "@/components/ConfirmDialog";
import { CreatePlaylistDialog } from "@/components/CreatePlaylistDialog";
import { useServerLibrary } from "@/lib/serverLibrary";
import type {
  PlaylistAddReport,
  PlaylistPresence,
  PlaylistSummary,
  PlaylistTarget,
  PlaylistsResponse,
} from "@/types";

interface AddToPlaylistDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  libraryId: string | null;
  entryId: number | null;
  /** Several entries at once (a multi-selection), added in this order.
   *  With more than one, the title counts them and `entryTitle` is unused. */
  entryIds?: number[];
  /** What to add when it isn't plain entries: an episode, a season, a show.
   *  Given, it is used instead of `entryId` / `entryIds`. */
  targets?: PlaylistTarget[];
  entryTitle: string | null;
  onAdded: () => void;
}

/** The playlist being asked about, with how much of the request it holds. */
type Asking = PlaylistSummary & PlaylistPresence;

export function AddToPlaylistDialog({
  open,
  onOpenChange,
  libraryId,
  entryId,
  entryIds,
  targets,
  entryTitle,
  onAdded,
}: AddToPlaylistDialogProps) {
  // What gets added: the targets when given, else the list, else the single
  // entry. (An entry that is a show goes in as its episodes — the backend
  // works out what each target stands for.)
  const asked: PlaylistTarget[] =
    targets && targets.length > 0
      ? targets
      : (entryIds && entryIds.length > 0 ? entryIds : entryId != null ? [entryId] : []).map((id) => ({
          kind: "entry" as const,
          id,
        }));
  // Several targets is a multi-selection of tracks; one target that stands
  // for several items is a show or a season.
  const many = asked.length > 1;
  const noun = many ? "tracks" : "episodes";
  // A server library's playlists are the server's own (see serverLibrary.ts).
  const server = useServerLibrary();
  const [playlists, setPlaylists] = useState<PlaylistSummary[] | null>(null);
  const [loading, setLoading] = useState(false);
  // Skeleton rows only past 500ms — the list is local and usually instant.
  const showSkeleton = useSkeletonDelay(loading);
  const [createOpen, setCreateOpen] = useState(false);
  const [submitting, setSubmitting] = useState<number | null>(null);
  // When non-null, we're showing the "already in playlist" confirmation for
  // this playlist.
  const [confirmDup, setConfirmDup] = useState<Asking | null>(null);

  useEffect(() => {
    if (!open || !libraryId) return;
    let cancelled = false;
    setLoading(true);
    (async () => {
      try {
        const res = await invoke<PlaylistsResponse>("get_playlists", { libraryId });
        if (!cancelled) setPlaylists(res.playlists);
      } catch (e) {
        if (!cancelled) toast.error(String(e));
      } finally {
        if (!cancelled) setLoading(false);
      }
    })();
    return () => { cancelled = true; };
  }, [open, libraryId, createOpen]);

  /** `repeats` = also add what the playlist already holds (never asked of
   *  a playlist whose server keeps one of each, `oneOfEach`). */
  async function performAdd(pl: PlaylistSummary, repeats: boolean, oneOfEach: boolean) {
    if (asked.length === 0) return;
    setSubmitting(pl.id);
    try {
      // One call: the items go in together, in the order asked.
      const report = await invoke<PlaylistAddReport>("add_playlist_items", {
        playlistId: pl.id,
        targets: asked,
        repeats,
      });
      if (report.added === 0) {
        toast.info(`Nothing new to add to "${pl.title}"`);
      } else {
        const done = report.asked > 1 ? `Added ${report.added} ${noun} to playlist` : "Added to playlist";
        if (report.skipped > 0) {
          // Something to read, so it stays until dismissed.
          toast.info(done, {
            description: `${report.skipped === 1 ? "1 was" : `${report.skipped} were`} already in it${
              oneOfEach ? "; the server keeps one of each in a playlist." : " and left out."
            }`,
          });
        } else {
          toast.success(done);
        }
      }
      onAdded();
      onOpenChange(false);
    } catch (e) {
      // A server may have taken some before it stopped: show what is there.
      toast.error("The playlist wasn't fully updated", { description: String(e) });
      onAdded();
    } finally {
      setSubmitting(null);
    }
  }

  async function handleAdd(pl: PlaylistSummary) {
    if (asked.length === 0 || submitting != null) return;
    setSubmitting(pl.id);
    let presence: PlaylistPresence;
    try {
      presence = await invoke<PlaylistPresence>("playlist_count_present", {
        playlistId: pl.id,
        targets: asked,
      });
    } catch (e) {
      toast.error(String(e));
      setSubmitting(null);
      return;
    }
    if (presence.one_of_each && presence.present === presence.total) {
      // The server holds one of each: nothing to add, and no "add it
      // again?" to ask.
      setSubmitting(null);
      toast.info(
        presence.total > 1
          ? `All ${presence.total} ${noun} are already in "${pl.title}"`
          : `${entryTitle ? `"${entryTitle}" is` : "This is"} already in "${pl.title}"`,
        { description: "The server keeps one of each in a playlist." },
      );
      return;
    }
    if (!presence.one_of_each && presence.present > 0) {
      // Pause — show the confirmation; performAdd runs on the answer.
      setSubmitting(null);
      setConfirmDup({ ...pl, ...presence });
      return;
    }
    await performAdd(pl, false, presence.one_of_each);
  }

  const dupTotal = confirmDup?.total ?? 0;
  const dupPresent = confirmDup?.present ?? 0;
  const dupSeveral = dupTotal > 1;
  const dupNew = dupTotal - dupPresent;

  return (
    <>
      <Dialog open={open} onOpenChange={onOpenChange}>
        {/* Static: eight rows of playlists; more scroll. */}
        <DialogContent size="sm" height="md">
          <DialogHeader>
            <DialogTitle className="truncate">
              {many
                ? `Add ${asked.length} tracks to playlist`
                : entryTitle
                  ? `Add "${entryTitle}" to playlist`
                  : "Add to playlist"}
            </DialogTitle>
          </DialogHeader>
          <DialogBody className="py-2">
            {loading && showSkeleton && (
              <ul className="flex flex-col gap-0.5">
                {Array.from({ length: 5 }, (_, i) => (
                  <li key={i} className="flex items-center gap-2 px-3 py-2">
                    <Skeleton className="size-3.5 rounded-sm" />
                    <Skeleton className="h-3.5 w-2/3" />
                  </li>
                ))}
              </ul>
            )}
            {!loading && playlists && playlists.length === 0 && (
              <div className="flex flex-col items-center gap-3 p-4 text-sm text-muted-foreground">
                <p>No playlists yet.</p>
                <Button variant="outline" size="sm" onClick={() => setCreateOpen(true)}>
                  <FolderPlus size={14} />
                  Create playlist
                </Button>
              </div>
            )}
            {!loading && playlists && playlists.length > 0 && (
              <ul className="flex flex-col gap-0.5">
                {playlists.map((pl) => (
                  <li key={pl.id}>
                    <button
                      onClick={() => handleAdd(pl)}
                      disabled={submitting != null}
                      className="flex w-full items-center gap-2 rounded-sm px-3 py-2 text-left text-sm hover:bg-accent disabled:opacity-60"
                    >
                      <ListMusic size={14} className="text-muted-foreground" />
                      <span className="truncate">{pl.title}</span>
                    </button>
                  </li>
                ))}
              </ul>
            )}
          </DialogBody>
          <DialogFooter className="justify-between">
            <Button variant="outline" size="sm" onClick={() => setCreateOpen(true)}>
              <FolderPlus size={14} />
              New playlist
            </Button>
            <Button variant="outline" onClick={() => onOpenChange(false)}>Cancel</Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
      <CreatePlaylistDialog
        libraryId={libraryId}
        server={server}
        open={createOpen}
        onOpenChange={setCreateOpen}
        onCreated={() => {
          // list reloads via `createOpen` dep in useEffect
        }}
      />
      <ConfirmDialog
        open={confirmDup != null}
        onOpenChange={(o) => { if (!o) setConfirmDup(null); }}
        title="Already in playlist"
        message={
          <>
            {dupSeveral
              ? `${dupNew === 0 ? `All ${dupTotal}` : `${dupPresent} of these ${dupTotal}`} ${noun} are already in "${confirmDup?.title}". Add all ${dupTotal} anyway?`
              : `${entryTitle ? `"${entryTitle}" is` : "This is"} already in "${confirmDup?.title}". Add it again?`}
          </>
        }
        cancelLabel="Don't add"
        confirmLabel={dupSeveral ? `Add all ${dupTotal}` : "Add anyways"}
        // Some are new: adding just those is the third answer.
        alternative={
          dupSeveral && dupNew > 0
            ? {
                label: `Only the ${dupNew} new`,
                onSelect: () => {
                  if (confirmDup) void performAdd(confirmDup, false, false);
                },
              }
            : undefined
        }
        destructive={false}
        lines={dupSeveral ? 2 : 1}
        onConfirm={() => {
          if (confirmDup) void performAdd(confirmDup, true, false);
        }}
      />
    </>
  );
}
