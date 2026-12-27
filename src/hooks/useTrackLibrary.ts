import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";

/** Which library a playing track belongs to — it needn't be the one on show.
 *  While a new track is being looked up the last answer stays (its `trackId`
 *  says whose it is), so what is drawn from it doesn't blink between tracks. */
export function useTrackLibrary(trackId: number | null): { trackId: number; libraryId: string } | null {
  const [owner, setOwner] = useState<{ trackId: number; libraryId: string } | null>(null);
  useEffect(() => {
    if (trackId == null) return;
    let cancelled = false;
    invoke<string | null>("get_entry_library", { entryId: trackId })
      .then((libraryId) => {
        if (!cancelled) setOwner(libraryId ? { trackId, libraryId } : null);
      })
      .catch(() => {
        if (!cancelled) setOwner(null);
      });
    return () => {
      cancelled = true;
    };
  }, [trackId]);
  return trackId == null ? null : owner;
}
