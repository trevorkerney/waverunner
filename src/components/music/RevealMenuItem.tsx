import { invoke } from "@tauri-apps/api/core";
import { FolderOpen } from "lucide-react";
import { toast } from "@/lib/toast";
import { ContextMenuItem } from "../ui/context-menu";
import { useServerLibrary } from "@/lib/serverLibrary";

/** "Reveal in Explorer" context-menu item: opens the track's source folder
 *  with the file selected. Takes a resolver like LoveMenuItem so delegated
 *  menus (one menu, a ref naming the row under the pointer) read the CURRENT
 *  target at open time. */
export function RevealMenuItem({ resolve }: { resolve: () => number | null }) {
  // A server library's tracks are not files on this computer.
  const server = useServerLibrary();
  const trackId = resolve();
  if (trackId == null || server) return null;
  return (
    <ContextMenuItem
      onClick={() =>
        invoke("reveal_track_file", { trackId }).catch((e) => toast.error(String(e)))
      }
    >
      <FolderOpen size={14} />
      Reveal in Explorer
    </ContextMenuItem>
  );
}
