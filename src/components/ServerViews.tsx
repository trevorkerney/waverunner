import { useEffect, useState } from "react";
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
import { Checkbox } from "@/components/ui/checkbox";
import { Spinner } from "@/components/ui/spinner";
import { viewKindLabel } from "@/lib/servers";
import type { Library, ServerView } from "@/types";

/** A server's own libraries as a checklist — what feeds a waverunner
 *  library made from that server. Shared by the create dialog, the "set up
 *  libraries" screen and "Manage server libraries…".
 *
 *  Only the libraries a library of this format can take are tickable. The
 *  types nothing takes yet (music videos, books…) are listed under them
 *  with the reason, so a library that seems to be missing isn't a mystery. */
export function ServerViewChecklist({
  views,
  format,
  checked,
  onToggle,
  ownLibrary,
  disabled = false,
  showUnavailable = true,
}: {
  views: ServerView[];
  /** "video" | "music" */
  format: string;
  checked: Set<string>;
  onToggle: (viewId: string) => void;
  /** The library being edited — not named as "already in" itself. */
  ownLibrary?: string;
  disabled?: boolean;
  /** List the types nothing takes yet under the tickable ones. */
  showUnavailable?: boolean;
}) {
  const usable = views.filter((v) => v.format === format);
  const unavailable = showUnavailable ? views.filter((v) => v.format === null) : [];
  return (
    <div className="grid gap-1">
      {usable.length === 0 && (
        <p className="px-1 py-1.5 text-xs text-muted-foreground">
          This account sees no {format === "video" ? "movie or show" : "music"} libraries on the
          server.
        </p>
      )}
      {usable.map((v) => {
        const others = v.used_by.filter((n) => n !== ownLibrary);
        return (
          <label
            key={v.id}
            className={`flex items-center gap-2 rounded-md border px-2 py-1.5 ${
              disabled ? "opacity-60" : "cursor-pointer"
            }`}
          >
            <Checkbox
              checked={checked.has(v.id)}
              onCheckedChange={() => onToggle(v.id)}
              disabled={disabled}
            />
            <span className="min-w-0 flex-1 truncate text-sm" title={v.name}>
              {v.name}
            </span>
            {others.length > 0 && (
              <span
                className="min-w-0 max-w-[45%] truncate text-xs text-muted-foreground"
                title={`Already in ${others.map((n) => `“${n}”`).join(", ")}`}
              >
                in {others.map((n) => `“${n}”`).join(", ")}
              </span>
            )}
            <KindBadge kind={v.kind} />
          </label>
        );
      })}
      <UnavailableViewRows views={unavailable} />
    </div>
  );
}

/** A server's libraries of types nothing here takes yet, each with why. */
export function UnavailableViewRows({ views }: { views: ServerView[] }) {
  return (
    <>
      {views
        .filter((v) => v.format === null)
        .map((v) => (
          <div key={v.id} className="flex items-center gap-2 rounded-md border border-dashed px-2 py-1.5 opacity-70">
            <span className="min-w-0 flex-1 truncate text-sm" title={v.name}>
              {v.name}
            </span>
            <span className="min-w-0 truncate text-xs text-muted-foreground" title={v.note ?? undefined}>
              {v.note}
            </span>
            <KindBadge kind={v.kind} />
          </div>
        ))}
    </>
  );
}

function KindBadge({ kind }: { kind: string }) {
  return (
    <span className="shrink-0 rounded bg-muted px-1.5 py-0.5 text-[10px] font-medium uppercase tracking-wide text-muted-foreground">
      {viewKindLabel(kind)}
    </span>
  );
}

/** Which of its server's libraries feed a server library — the part
 *  "Manage folders…" plays for a local one. Staged: nothing changes until
 *  Save, and then the library refreshes from the server. */
export function ManageServerLibrariesDialog({
  library,
  onOpenChange,
  onSaved,
}: {
  library: Library | null;
  onOpenChange: (open: boolean) => void;
  /** The choice changed and was saved — the library needs a refresh. */
  onSaved: (library: Library) => void;
}) {
  const open = library !== null;
  const [serverName, setServerName] = useState("");
  const [views, setViews] = useState<ServerView[] | null>(null);
  const [saved, setSaved] = useState<string[]>([]);
  const [checked, setChecked] = useState<Set<string>>(new Set());
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    if (!library) return;
    let stale = false;
    setViews(null);
    setError(null);
    setBusy(false);
    setServerName("");
    void (async () => {
      try {
        const source = await invoke<{ server_id: string; server_name: string; view_ids: string[] }>(
          "library_server_views",
          { libraryId: library.id },
        );
        if (stale) return;
        setServerName(source.server_name);
        setSaved(source.view_ids);
        setChecked(new Set(source.view_ids));
        const found = await invoke<ServerView[]>("server_views", { serverId: source.server_id });
        if (stale) return;
        setViews(found);
        // One that is gone from the server can't stay ticked (saving it
        // would be refused); dropping it here leaves Save open to record it.
        setChecked((prev) => new Set([...prev].filter((id) => found.some((v) => v.id === id))));
      } catch (e) {
        if (!stale) setError(String(e));
      }
    })();
    return () => {
      stale = true;
    };
  }, [library]);

  const changed = checked.size !== saved.length || saved.some((id) => !checked.has(id));

  async function save() {
    if (!library || busy || !changed || checked.size === 0) return;
    setBusy(true);
    setError(null);
    try {
      await invoke("set_library_server_views", { libraryId: library.id, viewIds: [...checked] });
      onOpenChange(false);
      onSaved(library);
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  }

  return (
    <Dialog open={open} onOpenChange={(o) => { if (!o && !busy) onOpenChange(false); }}>
      {/* Static, the size of "Manage folders…": four rows fit, more scroll. */}
      <DialogContent size="lg" height="21.75rem">
        <DialogHeader>
          <DialogTitle className="truncate">
            Manage server libraries{library ? ` — ${library.name}` : ""}
          </DialogTitle>
          <DialogDescription>
            {serverName ? `The libraries on ${serverName} this one is made from. ` : ""}
            Unticking one removes its media from here on the next refresh, with its play and watch
            history.
          </DialogDescription>
        </DialogHeader>
        <DialogBody className="grid content-start gap-2">
          {error ? (
            <p className="text-xs text-destructive">{error}</p>
          ) : views === null ? (
            <p className="flex items-center gap-2 text-xs text-muted-foreground">
              <Spinner className="size-3" /> Asking the server…
            </p>
          ) : (
            <ServerViewChecklist
              views={views}
              format={library?.format ?? "music"}
              checked={checked}
              onToggle={(id) =>
                setChecked((prev) => {
                  const next = new Set(prev);
                  if (next.has(id)) next.delete(id);
                  else next.add(id);
                  return next;
                })
              }
              ownLibrary={library?.name}
              disabled={busy}
            />
          )}
        </DialogBody>
        <DialogFooter>
          <Button variant="outline" onClick={() => onOpenChange(false)} disabled={busy}>
            Cancel
          </Button>
          <Button onClick={() => void save()} disabled={busy || !changed || checked.size === 0}>
            {busy && <Spinner className="size-3.5" />}
            Save &amp; refresh
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
