import { invoke } from "@tauri-apps/api/core";
import { toast } from "@/lib/toast";
import { NameDialog } from "@/components/NameDialog";

interface CreatePlaylistDialogProps {
  libraryId: string | null;
  open: boolean;
  onOpenChange: (open: boolean) => void;
  onCreated: (playlistId: number) => void;
  /** The library is a server's: the playlist is made on the server, which
   *  keeps a name and tracks — so no cover is asked for. */
  server?: boolean;
}

/** Create a playlist: the one name form, with its optional cover. */
export function CreatePlaylistDialog({
  libraryId,
  open,
  onOpenChange,
  onCreated,
  server = false,
}: CreatePlaylistDialogProps) {
  return (
    <NameDialog
      open={open}
      onOpenChange={onOpenChange}
      title="Create playlist"
      placeholder="Cinematic Universes"
      submitLabel="Create"
      withCover={!server}
      onSubmit={async (name, coverSource) => {
        if (!libraryId) return;
        try {
          const id = await invoke<number>("create_playlist", { libraryId, title: name });
          if (coverSource) {
            // Non-fatal — the playlist exists; the cover can be retried
            // from its context menu.
            try {
              await invoke("add_playlist_cover", { playlistId: id, sourcePath: coverSource });
            } catch (e) {
              toast.error(`Playlist created but cover failed: ${e}`);
            }
          }
          onCreated(id);
        } catch (e) {
          toast.error(String(e));
        }
      }}
    />
  );
}
