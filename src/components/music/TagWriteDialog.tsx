import { useEffect, useMemo, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { toast } from "@/lib/toast";
import { ChevronDown, ChevronRight, HardDriveDownload } from "lucide-react";
import {
  Dialog,
  DialogBody,
  DialogContent,
  DialogHeader,
  DialogTitle,
  DialogFooter,
} from "@/components/ui/dialog";
import { Button } from "@/components/ui/button";
import { Spinner } from "@/components/ui/spinner";
import { Skeleton, useHandoff } from "@/components/ui/skeleton";
import { MATCH_LOCK_TITLE, useMatchLock } from "@/hooks/libraryRuns";
import { WindowedList } from "./WindowedList";

/** "Write to files" — the preview-then-commit dialog for pushing waverunner's
 *  resolved values (edits, else MusicBrainz, else tags) into the audio files.
 *  The backend builds the plan from the files as they are on disk; every
 *  change is listed per file before anything is touched. Only files with
 *  changes are written. Refused files (stacked ID3 tags, read-only) stay
 *  listed with the reason so the count is never a surprise. */

export type TagWriteScope =
  | { kind: "album" | "track" | "artist"; id: number }
  /** Tracks picked by a list (the Sources page): previewed from the last
   *  scan instead of the files, and written as a background job. */
  | { kind: "listed"; libraryId: string; ids: number[] };

interface TagChange {
  field: string;
  label: string;
  from: string;
  to: string;
}

interface TagFilePlan {
  track_id: number;
  file_name: string;
  folder: string;
  changes: TagChange[];
  refused: string | null;
}

interface TagWritePlan {
  title: string;
  files: TagFilePlan[];
  notes: string[];
  writable: number;
  unchanged: number;
  refused: number;
}

export interface TagWriteOutcome {
  written: number;
  unchanged: number;
  failed: string[];
  mismatched: string[];
  edits_dropped: number;
}

/** How a write went, as the toast's one line and its detail. */
export function describeOutcome(r: TagWriteOutcome): { line: string; detail: string | undefined } {
  const line = [
    `${r.written} ${r.written === 1 ? "file" : "files"} written`,
    r.failed.length > 0 && `${r.failed.length} failed`,
    r.mismatched.length > 0 && `${r.mismatched.length} read back differently`,
    r.edits_dropped > 0 && `${r.edits_dropped} ${r.edits_dropped === 1 ? "edit" : "edits"} now in the files`,
  ]
    .filter(Boolean)
    .join(" · ");
  const all = [...r.failed, ...r.mismatched];
  const shown = all.slice(0, 4);
  if (all.length > shown.length) shown.push(`and ${all.length - shown.length} more`);
  return { line, detail: shown.join("\n") || undefined };
}

type PlanLine = { key: string; folder: string } | { key: string; file: TagFilePlan };

/** The plan as one flat list: files under their folder's heading, when there
 *  is more than one folder. A listed plan spans the library, where two
 *  albums' folders can share a name, so there each run gets its own. */
function planLines(plan: TagWritePlan, listed: boolean): PlanLine[] {
  const groups: { folder: string; files: TagFilePlan[] }[] = [];
  const byName = new Map<string, TagFilePlan[]>();
  for (const f of plan.files) {
    const last = groups[groups.length - 1];
    const files = listed ? (last?.folder === f.folder ? last.files : undefined) : byName.get(f.folder);
    if (files) {
      files.push(f);
    } else {
      const fresh = [f];
      byName.set(f.folder, fresh);
      groups.push({ folder: f.folder, files: fresh });
    }
  }
  return groups.flatMap((g, i) => [
    ...(groups.length > 1 ? [{ key: `folder-${i}`, folder: g.folder }] : []),
    ...g.files.map((file) => ({ key: `file-${file.track_id}`, file })),
  ]);
}

export function TagWriteDialog({
  scope,
  libraryId,
  onOpenChange,
  onDone,
}: {
  scope: TagWriteScope | null;
  /** The scope's library — a pass running on it holds the write. */
  libraryId?: string;
  onOpenChange: (open: boolean) => void;
  /** Fired after a write landed (any file written) so the host refetches. */
  onDone?: () => void;
}) {
  const [plan, setPlan] = useState<TagWritePlan | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const locked = useMatchLock(libraryId);
  const [open, setOpen] = useState<Set<number>>(new Set());
  // Skeleton plan after 500ms (reading tags off disk takes a moment on a
  // big album), then the hand-off. The dialog portals its last-open content
  // through the exit, so clearing the plan on close is safe.
  const bodyRef = useRef<HTMLDivElement | null>(null);
  const { stage, skeletonSeen, shown, contentVisible } = useHandoff(!!plan || !!error, bodyRef);

  useEffect(() => {
    if (!scope) {
      setPlan(null);
      setError(null);
      return;
    }
    setPlan(null);
    setError(null);
    setOpen(new Set());
    let cancelled = false;
    (async () => {
      try {
        const p =
          scope.kind === "listed"
            ? await invoke<TagWritePlan>("get_listed_write_plan", { libraryId: scope.libraryId, trackIds: scope.ids })
            : await invoke<TagWritePlan>("get_tag_write_plan", { scope: scope.kind, id: scope.id });
        if (cancelled) return;
        setPlan(p);
        // Small plans open every file's diff; big ones start folded.
        const changed = p.files.filter((f) => f.changes.length > 0);
        if (changed.length <= 12) setOpen(new Set(changed.map((f) => f.track_id)));
      } catch (e) {
        if (!cancelled) setError(String(e));
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [scope]);

  const toggle = (id: number) =>
    setOpen((s) => {
      const next = new Set(s);
      if (next.has(id)) next.delete(id);
      else next.add(id);
      return next;
    });

  const write = async () => {
    if (!scope || !plan) return;
    setBusy(true);
    try {
      if (scope.kind === "listed") {
        // Exactly the files previewed. The job has its line in the sidebar;
        // how it went is a toast from App (`tags-written`).
        await invoke("start_tag_write", {
          libraryId: scope.libraryId,
          trackIds: plan.files.map((f) => f.track_id),
        });
        onOpenChange(false);
        return;
      }
      const r = await invoke<TagWriteOutcome>("apply_tag_write", { scope: scope.kind, id: scope.id });
      const { line, detail } = describeOutcome(r);
      if (r.failed.length > 0) {
        toast.warning(line, { description: detail });
      } else {
        toast.success(line, { description: detail });
      }
      if (r.written > 0) onDone?.();
      onOpenChange(false);
    } catch (e) {
      toast.error(String(e));
    } finally {
      setBusy(false);
    }
  };

  const listed = scope?.kind === "listed";
  const lines = useMemo(() => (plan ? planLines(plan, listed) : []), [plan, listed]);

  const fileLine = (f: TagFilePlan) => {
    const dim = f.refused !== null || f.changes.length === 0;
    const expandable = f.changes.length > 0;
    const isOpen = open.has(f.track_id);
    return (
      <div className="rounded-md pb-0.5">
        <button
          type="button"
          disabled={!expandable}
          onClick={() => toggle(f.track_id)}
          className={`flex w-full items-center gap-1.5 rounded-md px-1.5 py-1 text-left text-sm ${
            expandable ? "hover:bg-accent" : "cursor-default"
          } ${dim ? "text-muted-foreground" : ""}`}
        >
          <span className="w-3.5 shrink-0 text-muted-foreground">
            {expandable && (isOpen ? <ChevronDown size={14} /> : <ChevronRight size={14} />)}
          </span>
          <span className="min-w-0 flex-1 truncate">{f.file_name}</span>
          <span className="shrink-0 text-[11px] text-muted-foreground">
            {f.refused !== null
              ? "won't write"
              : f.changes.length === 0
                ? "unchanged"
                : `${f.changes.length} ${f.changes.length === 1 ? "field" : "fields"}`}
          </span>
        </button>
        {f.refused !== null && <p className="px-7 pb-1.5 text-xs text-muted-foreground">{f.refused}</p>}
        {expandable && isOpen && (
          <div className="mb-1 ml-5 grid grid-cols-[auto_1fr] gap-x-3 gap-y-0.5 rounded-md border border-border/60 bg-muted/30 px-2.5 py-1.5 text-xs">
            {f.changes.map((c) => (
              <ChangeRow key={c.field} change={c} />
            ))}
          </div>
        )}
      </div>
    );
  };

  return (
    <Dialog open={scope !== null} onOpenChange={(o) => { if (!o && !busy) onOpenChange(false); }}>
      {/* Static: the file count is unknowable before the plan; the file
          list scrolls under the pinned summary. */}
      <DialogContent width="40rem" height="34rem">
        <DialogHeader>
          <DialogTitle className="flex items-center gap-2">
            <HardDriveDownload size={16} className="shrink-0 text-muted-foreground" />
            <span className="truncate">
              Write to files{plan ? ` — ${plan.title}` : ""}
            </span>
          </DialogTitle>
        </DialogHeader>

        <div ref={bodyRef} className="relative flex min-h-0 flex-1 flex-col gap-4">
        {!shown && skeletonSeen && (
          <div
            className={`absolute inset-0 flex flex-col gap-4 transition-opacity duration-200 ${
              stage === "hidden" ? "" : "opacity-0"
            }`}
          >
            <div className="flex flex-col gap-1.5">
              <Skeleton className="h-3 w-full" />
              <Skeleton className="h-3 w-2/3" />
            </div>
            <div className="flex flex-col gap-1.5">
              {Array.from({ length: 6 }, (_, i) => (
                <div key={i} className="flex items-center gap-2 px-1.5 py-1">
                  <Skeleton className="size-3.5 rounded-sm" />
                  <Skeleton className="h-3.5 flex-1" />
                  <Skeleton className="h-3 w-12" />
                </div>
              ))}
            </div>
          </div>
        )}
        {error ? (
          <p
            className={`text-sm text-destructive transition-opacity duration-200 ${
              contentVisible ? "opacity-100" : "opacity-0"
            }`}
          >
            {error}
          </p>
        ) : plan && (
          <div
            className={`flex min-h-0 flex-1 flex-col gap-4 transition-opacity duration-200 will-change-[opacity] ${
              contentVisible ? "opacity-100" : "opacity-0"
            }`}
          >
            <p className="shrink-0 text-xs text-muted-foreground">
              {plan.writable === 0
                ? "Every file already says what waverunner shows."
                : `${plan.writable} ${plan.writable === 1 ? "file changes" : "files change"}`}
              {plan.unchanged > 0 && ` · ${plan.unchanged} unchanged`}
              {plan.refused > 0 && ` · ${plan.refused} can't be written`}
              . Tags are rewritten in place; edits the files then carry are cleared unless
              MusicBrainz says otherwise.
              {listed &&
                " This is as of the last scan: each file is checked again first, and one whose tags changed since is left alone. It runs in the background."}
            </p>
            {plan.notes.length > 0 && (
              <ul className="flex shrink-0 flex-col gap-1 text-xs text-muted-foreground">
                {plan.notes.map((n, i) => (
                  <li key={i} className="flex gap-1.5">
                    <span className="shrink-0">·</span>
                    <span>{n}</span>
                  </li>
                ))}
              </ul>
            )}
            <DialogBody className="-mx-1 px-1">
              <WindowedList
                items={lines}
                keyOf={(l) => l.key}
                estimateRowHeight={30}
                resetKey={`tag-write|${plan.title}|${lines.length}`}
                renderRow={(l, i) =>
                  "folder" in l ? (
                    <p
                      className={`truncate px-1 pb-0.5 text-[11px] font-semibold uppercase tracking-wide text-muted-foreground ${
                        i > 0 ? "pt-2" : ""
                      }`}
                    >
                      {l.folder}
                    </p>
                  ) : (
                    fileLine(l.file)
                  )
                }
              />
            </DialogBody>
          </div>
        )}
        </div>

        <DialogFooter>
          <Button variant="outline" disabled={busy} onClick={() => onOpenChange(false)}>
            Cancel
          </Button>
          <Button
            disabled={busy || locked || !plan || plan.writable === 0}
            title={locked ? MATCH_LOCK_TITLE : undefined}
            onClick={write}
            className="gap-1.5"
          >
            {busy && <Spinner className="size-3" />}
            {plan && plan.writable > 0
              ? `Write ${plan.writable} ${plan.writable === 1 ? "file" : "files"}`
              : "Write"}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

function ChangeRow({ change }: { change: TagChange }) {
  return (
    <>
      <span className="text-muted-foreground">{change.label}</span>
      <span className="min-w-0">
        {change.from !== "" && (
          <span className="break-words text-muted-foreground line-through decoration-muted-foreground/60">
            {change.from}
          </span>
        )}
        {change.from !== "" && " "}
        {change.to !== "" ? (
          <span className="break-words">{change.to}</span>
        ) : (
          <span className="italic text-muted-foreground">removed</span>
        )}
      </span>
    </>
  );
}
