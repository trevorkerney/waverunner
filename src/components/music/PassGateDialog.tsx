import { invoke } from "@tauri-apps/api/core";
import {
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Button } from "@/components/ui/button";
import { toast } from "@/lib/toast";
import type { BackgroundJob } from "@/lib/backgroundJobs";
import type { Library } from "@/types";

/** What the gate is asking about: the library, and how many of its tracks
 *  still owe a fingerprint or an AcoustID answer. */
export interface PassGate {
  library: Library;
  owed: number;
}

/** The pass gate (their call, 2026-10-20): every start of a matching pass
 *  goes through App's open-match handler, and when the library still owes
 *  fingerprints — the job running or stopped alike — this asks first.
 *  Three answers: wait for the prints (the default; with the job stopped
 *  that starts it too), run anyway, or not now. "Wait" is a per-library
 *  setting the fingerprint job consumes at its end (acoustid.rs); the
 *  Metadata page mirrors it through the pass-queued window event. */
export function PassGateDialog({
  gate,
  job,
  onClose,
  onRunNow,
}: {
  gate: PassGate | null;
  /** The library's running fingerprint job, if any. */
  job: BackgroundJob | null;
  onClose: () => void;
  onRunNow: (library: Library) => void;
}) {
  const running = job !== null;
  const owed = gate?.owed ?? 0;
  const announce = (libraryId: string, queued: boolean) =>
    window.dispatchEvent(
      new CustomEvent("waverunner:pass-queued", { detail: { libraryId, queued } }),
    );
  const queuePass = async (library: Library) => {
    const libraryId = library.id;
    try {
      await invoke("acoustid_queue_pass", { libraryId, queued: true });
      announce(libraryId, true);
      // Stopped job: start it, so "then run" has something to follow. A
      // start that fails (the library went offline) takes the queue back.
      if (!running) await invoke("acoustid_start", { libraryId });
    } catch (e) {
      toast.error(String(e));
      await invoke("acoustid_queue_pass", { libraryId, queued: false }).catch(() => {});
      announce(libraryId, false);
    }
  };
  return (
    <Dialog
      open={gate !== null}
      onOpenChange={(o) => {
        if (!o) onClose();
      }}
      dismiss="self"
    >
      {/* Frame per the modal rules: static, two lines of text-sm. */}
      <DialogContent size="sm" height={`${(136 + 20 * 2) / 16}rem`}>
        <DialogHeader>
          <DialogTitle>
            {running ? "Fingerprinting is still running" : "Tracks still need fingerprinting"}
          </DialogTitle>
        </DialogHeader>
        <DialogBody>
          <DialogDescription>
            {/* The queue banner's wording (their call, 2026-10-20): the
                advice, not the mechanics. Running: let it finish. Stopped
                (the app restarted mid-job, or it was cancelled): run it. */}
            {running
              ? "Tracks are still being fingerprinted — it's highly advised to let it finish first."
              : `${owed} ${owed === 1 ? "track isn't" : "tracks aren't"} fingerprinted yet — it's highly advised to run fingerprinting first.`}
          </DialogDescription>
        </DialogBody>
        <DialogFooter>
          <Button variant="outline" onClick={onClose}>
            Cancel
          </Button>
          <Button
            variant="outline"
            onClick={() => {
              const lib = gate?.library;
              onClose();
              if (lib) onRunNow(lib);
            }}
          >
            Run now
          </Button>
          <Button
            onClick={() => {
              const lib = gate?.library;
              onClose();
              if (lib) void queuePass(lib);
            }}
          >
            {running ? "Run when done" : "Fingerprint, then run"}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
