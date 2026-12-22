import { useEffect, useMemo, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { toast } from "@/lib/toast";
import { Plus } from "lucide-react";
import {
  Dialog,
  DialogBody,
  DialogContent,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "../ui/dialog";
import { Button } from "../ui/button";
import { Checkbox } from "../ui/checkbox";
import { Input } from "../ui/input";
import { Spinner } from "../ui/spinner";

export interface CategoryEditTarget {
  id: number;
  title: string;
  /** The sound's categories as the page shows them. */
  genres: string[];
  /** Those come from the folder it sits in — it has none of its own. */
  fromFolder: boolean;
}

/** One name per category, whatever its case: the first spelling met wins. */
function mergeNames(...lists: string[][]): string[] {
  const seen = new Map<string, string>();
  for (const list of lists) {
    for (const raw of list) {
      const name = raw.trim();
      if (name && !seen.has(name.toLowerCase())) seen.set(name.toLowerCase(), name);
    }
  }
  return [...seen.values()].sort((a, b) => a.localeCompare(b, undefined, { sensitivity: "base" }));
}

/** Tick the categories one sound belongs to (Sounds library, local only).
 *  A category is the sound's GENRE — the same field any other app reads —
 *  so saving is a tag-layer edit of its genres, like any metadata edit. */
export function EditCategoriesDialog({
  libraryId,
  track,
  known,
  open,
  onOpenChange,
  onSaved,
}: {
  libraryId: string;
  track: CategoryEditTarget | null;
  /** Every category the library has, for the tick list. */
  known: string[];
  open: boolean;
  onOpenChange: (open: boolean) => void;
  onSaved?: () => void;
}) {
  // Lower-case names ticked; `added` = names typed in during this visit.
  const [chosen, setChosen] = useState<Set<string>>(() => new Set());
  const [added, setAdded] = useState<string[]>([]);
  const [newName, setNewName] = useState("");
  const [busy, setBusy] = useState(false);

  // A folder-derived category is not the sound's own: nothing starts ticked.
  const own = useMemo(() => (track && !track.fromFolder ? track.genres : []), [track]);
  useEffect(() => {
    if (!open) return;
    setChosen(new Set(own.map((g) => g.toLowerCase())));
    setAdded([]);
    setNewName("");
  }, [open, own]);

  const names = useMemo(() => mergeNames(known, own, added), [known, own, added]);

  const toggle = (name: string) => {
    const key = name.toLowerCase();
    setChosen((s) => {
      const next = new Set(s);
      if (next.has(key)) next.delete(key);
      else next.add(key);
      return next;
    });
  };

  const addNew = () => {
    const name = newName.trim();
    if (!name) return;
    setAdded((a) => [...a, name]);
    setChosen((s) => new Set(s).add(name.toLowerCase()));
    setNewName("");
  };

  const dirty =
    chosen.size !== own.length || own.some((g) => !chosen.has(g.toLowerCase()));

  const save = async () => {
    if (!track) return;
    setBusy(true);
    try {
      await invoke("apply_track_edits", {
        libraryId,
        edits: [{ track_id: track.id, fields: { genres: names.filter((n) => chosen.has(n.toLowerCase())) } }],
        label: "Changed a sound's categories",
      });
      onSaved?.();
      onOpenChange(false);
    } catch (e) {
      toast.error(String(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      {/* Static: the tick list scrolls; the "new category" row and the
          buttons stay put under it. */}
      <DialogContent size="sm" height="md">
        <DialogHeader>
          <DialogTitle className="truncate">Categories for “{track?.title ?? ""}”</DialogTitle>
        </DialogHeader>
        <DialogBody className="flex flex-col gap-0.5">
          {track?.fromFolder && track.genres.length > 0 && (
            <p className="px-2 pb-1.5 text-xs text-muted-foreground">
              It is listed under “{track.genres[0]}” because of the folder it sits in. Pick a
              category here and that takes its place.
            </p>
          )}
          {names.map((name) => (
            <label
              key={name.toLowerCase()}
              className="flex cursor-pointer items-center gap-2.5 rounded-md px-2 py-1.5 text-sm hover:bg-accent"
            >
              <Checkbox
                checked={chosen.has(name.toLowerCase())}
                onCheckedChange={() => toggle(name)}
                disabled={busy}
              />
              <span className="truncate">{name}</span>
            </label>
          ))}
          {names.length === 0 && (
            <p className="px-2 py-1.5 text-sm text-muted-foreground">
              No categories yet. Name the first one below.
            </p>
          )}
        </DialogBody>
        <div className="flex shrink-0 items-center gap-2">
          <Input
            value={newName}
            onChange={(e) => setNewName(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter") addNew();
            }}
            placeholder="New category…"
            className="h-8 text-sm"
          />
          <Button
            size="sm"
            variant="outline"
            className="shrink-0 gap-1.5"
            disabled={busy || newName.trim().length === 0}
            onClick={addNew}
          >
            <Plus size={13} />
            Add
          </Button>
        </div>
        <DialogFooter>
          <Button variant="outline" onClick={() => onOpenChange(false)} disabled={busy}>
            Cancel
          </Button>
          <Button onClick={() => void save()} disabled={busy || !dirty}>
            {busy && <Spinner className="size-3" />}
            Save
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
