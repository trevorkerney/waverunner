import { useEffect, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { Button } from "../ui/button";

/** True while MusicBrainz is answering 503s. The backend emits `mb-busy`
 *  each time a request enters its retry backoff (payload carries the wait);
 *  the flag holds through the announced wait plus slack for the retry
 *  itself, and clears once the beacons stop. */
export function useMbBusy(): boolean {
  const [busy, setBusy] = useState(false);
  const timerRef = useRef<number | null>(null);
  useEffect(() => {
    const unlisten = listen<{ retryInMs: number }>("mb-busy", (e) => {
      setBusy(true);
      if (timerRef.current != null) window.clearTimeout(timerRef.current);
      timerRef.current = window.setTimeout(
        () => setBusy(false),
        (e.payload.retryInMs ?? 5000) + 8000,
      );
    });
    return () => {
      if (timerRef.current != null) window.clearTimeout(timerRef.current);
      unlisten.then((fn) => fn());
    };
  }, []);
  return busy;
}

/** A failed request in words: the 503 that's left once the backend's own
 *  retries run out says busy, anything else says itself. */
export function mbFailureText(error: string): string {
  return /HTTP 503/.test(error) ? "MusicBrainz is busy and didn’t answer." : `MusicBrainz request failed: ${error}`;
}

/** Stands where a list would have landed when its request failed, with the
 *  way to ask again (user's call, 2026-12-26: a toast left them closing and
 *  reopening the dialog to retry). */
export function MbFailure({ error, onRetry }: { error: string; onRetry: () => void }) {
  return (
    <div className="flex items-center justify-between gap-3 rounded-md border px-3 py-2">
      <p className="min-w-0 break-words text-xs text-destructive">{mbFailureText(error)}</p>
      <Button size="sm" variant="outline" className="shrink-0" onClick={onRetry}>
        Retry
      </Button>
    </div>
  );
}

/** Spinner caption for MusicBrainz-backed loads: names the wait, and owns up
 *  when the wait is MusicBrainz shedding load rather than the app hanging. */
export function MbLoadingNote({ busy, label }: { busy: boolean; label: string }) {
  return (
    <p className="text-[11px] text-muted-foreground">
      {busy ? "MusicBrainz is busy — retrying…" : label}
    </p>
  );
}
