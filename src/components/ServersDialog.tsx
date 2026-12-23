import { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { Trash2 } from "lucide-react";
import {
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  FittedDialogContent,
} from "@/components/ui/dialog";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Input } from "@/components/ui/input";
import { Spinner } from "@/components/ui/spinner";
import { ServerKindBadge } from "@/components/ServerKindBadge";
import { ServerViewChecklist, UnavailableViewRows } from "@/components/ServerViews";
import { isCreatingLibrary, useLibraryRuns } from "@/hooks/libraryRuns";
import { suggestedLibraryName } from "@/lib/servers";
import { toast } from "@/lib/toast";
import type { ServerPluginSeen, ServerSummary, ServerView } from "@/types";

/** Media servers are saved on their own, apart from libraries: add one
 *  here (Jellyfin, or a Subsonic-type server such as Navidrome), then make
 *  libraries from what it holds — from the "set up libraries" screen that
 *  follows an add, or from Create library. One server can feed several
 *  libraries; a library never spans servers. */

/** The sign-in box: add a server (`server` null) or sign in again to a
 *  saved one. The kind of server is worked out from the address, not asked.
 *  The caller closes it in `onDone`. */
export function ServerSignInDialog({
  open,
  onOpenChange,
  server = null,
  onDone,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  server?: ServerSummary | null;
  /** Signed in and saved. Close the box from here. */
  onDone: (server: ServerSummary) => void;
}) {
  const [url, setUrl] = useState("");
  const [username, setUsername] = useState("");
  const [password, setPassword] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const serverId = server?.id ?? null;
  useEffect(() => {
    if (!open) return;
    setUrl(server?.url ?? "");
    setUsername(server?.username ?? "");
    setPassword("");
    setBusy(false);
    setError(null);
    // Keyed on which server, not the object: a reloaded list hands over a
    // new one for the same server, and that must not wipe what was typed.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open, serverId]);

  // A password may be empty — some servers have accounts without one.
  const ready = url.trim() !== "" && username.trim() !== "" && !busy;

  async function submit() {
    if (!ready) return;
    setBusy(true);
    setError(null);
    const login = { url: url.trim(), username: username.trim(), password };
    try {
      const saved = server
        ? await invoke<ServerSummary>("server_sign_in", { serverId: server.id, ...login })
        : await invoke<ServerSummary>("server_add", login);
      onDone(saved);
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  }

  const onEnter = (e: React.KeyboardEvent) => {
    if (e.key === "Enter") void submit();
  };

  return (
    <Dialog
      open={open}
      // Locked while it connects: a sign-in that lands after the box closed
      // would save a server nobody was told about.
      onOpenChange={(o) => {
        if (!o && !busy) onOpenChange(false);
      }}
      dismiss="self"
    >
      {/* Fitted: the frame ends one gap under the note. An error takes the
          note's place and may run longer — the frame grows for it. The
          opening guess: 184 (frame, title, a two-line description) + three
          inputs (3 × 36 + 2 × 8) + 12 + a two-line note. */}
      <FittedDialogContent size="md" estimate={352}>
        <DialogHeader>
          <DialogTitle className="truncate pr-6">
            {server ? `Sign in to ${server.name} again` : "Add a server"}
          </DialogTitle>
          <DialogDescription>
            {server
              ? "Its libraries here stay as they are. If the server has moved, give its new address."
              : "Jellyfin, or a Subsonic-type server such as Navidrome. waverunner works out which one it is."}
          </DialogDescription>
        </DialogHeader>
        {/* -m-1 p-1: the body is a scroll box, which clips on every side —
            the inputs' focus rings need a lane to spill into. -mr-4 with
            scrollbar-lane-4: a scrollbar that shows for a moment (a longer
            error, before the frame has grown) rides the dialog's edge and
            never narrows — and so re-wraps — the text, and the inputs
            still end where the footer's buttons do. */}
        <DialogBody className="scrollbar-lane-4 -m-1 -mr-4 p-1">
          <div className="grid gap-2">
          <Input
            value={url}
            onChange={(e) => { setUrl(e.target.value); setError(null); }}
            onKeyDown={onEnter}
            placeholder="Address, e.g. media.example.com or 192.168.1.20:8096"
            autoComplete="off"
            spellCheck={false}
            disabled={busy}
            autoFocus={!server}
          />
          <Input
            value={username}
            onChange={(e) => { setUsername(e.target.value); setError(null); }}
            onKeyDown={onEnter}
            placeholder="Username"
            autoComplete="off"
            spellCheck={false}
            disabled={busy}
          />
          <Input
            type="password"
            value={password}
            onChange={(e) => { setPassword(e.target.value); setError(null); }}
            onKeyDown={onEnter}
            placeholder="Password"
            autoComplete="off"
            disabled={busy}
            autoFocus={!!server}
          />
          {/* One slot: the note, or what went wrong in its place. */}
          <p className={`mt-1 text-xs ${error ? "text-destructive" : "text-muted-foreground"}`}>
            {error ??
              "The sign-in is kept in this computer's password store, not in waverunner's own files."}
          </p>
          </div>
        </DialogBody>
        <DialogFooter>
          <Button variant="outline" onClick={() => onOpenChange(false)} disabled={busy}>
            Cancel
          </Button>
          <Button onClick={() => void submit()} disabled={!ready}>
            {busy && <Spinner className="size-3.5" />}
            {busy ? "Connecting…" : server ? "Sign in" : "Add server"}
          </Button>
        </DialogFooter>
      </FittedDialogContent>
    </Dialog>
  );
}

/** A library to make from a server's own libraries. */
interface WantedLibrary {
  name: string;
  format: string;
  viewIds: string[];
}

interface Proposal {
  create: boolean;
  name: string;
  /** The name was typed — ticking no longer renames it. */
  named: boolean;
  checked: Set<string>;
}

const SETUP_FORMATS = ["video", "music"] as const;

/** What to make from a server: one Video library from its movie and show
 *  libraries, one Audio library from its music — each a proposal to tick,
 *  rename and trim. Nothing is created until the confirm. */
function ServerSetupDialog({
  server,
  onOpenChange,
  onConfirm,
}: {
  server: ServerSummary | null;
  onOpenChange: (open: boolean) => void;
  onConfirm: (server: ServerSummary, wanted: WantedLibrary[]) => void;
}) {
  const [views, setViews] = useState<ServerView[] | null>(null);
  const [proposals, setProposals] = useState<Record<string, Proposal>>({});
  const [error, setError] = useState<string | null>(null);

  const serverId = server?.id ?? null;
  useEffect(() => {
    if (!serverId) return;
    let stale = false;
    setViews(null);
    setProposals({});
    setError(null);
    void (async () => {
      try {
        const found = await invoke<ServerView[]>("server_views", { serverId });
        if (stale) return;
        const next: Record<string, Proposal> = {};
        for (const format of SETUP_FORMATS) {
          const usable = found.filter((v) => v.format === format);
          if (usable.length === 0) continue;
          // What a library here already holds starts unticked: the proposal
          // is for what hasn't been brought in.
          const fresh = usable.filter((v) => v.used_by.length === 0);
          next[format] = {
            create: fresh.length > 0,
            name: suggestedLibraryName(format, fresh.length > 0 ? fresh : usable),
            named: false,
            checked: new Set(fresh.map((v) => v.id)),
          };
        }
        setProposals(next);
        setViews(found);
      } catch (e) {
        if (!stale) setError(String(e));
      }
    })();
    return () => {
      stale = true;
    };
  }, [serverId]);

  const patch = (format: string, change: Partial<Proposal>) =>
    setProposals((prev) => (prev[format] ? { ...prev, [format]: { ...prev[format], ...change } } : prev));

  const toggle = (format: string, viewId: string) => {
    const p = proposals[format];
    if (!p || !views) return;
    const checked = new Set(p.checked);
    if (checked.has(viewId)) checked.delete(viewId);
    else checked.add(viewId);
    const ticked = views.filter((v) => checked.has(v.id));
    patch(format, {
      checked,
      name: !p.named && ticked.length > 0 ? suggestedLibraryName(format, ticked) : p.name,
    });
  };

  const wanted: WantedLibrary[] = SETUP_FORMATS.flatMap((format) => {
    const p = proposals[format];
    if (!p?.create || !views) return [];
    return [
      {
        name: p.name.trim(),
        format,
        // In the server's own order.
        viewIds: views.filter((v) => p.checked.has(v.id)).map((v) => v.id),
      },
    ];
  });
  const complete = wanted.length > 0 && wanted.every((w) => w.name !== "" && w.viewIds.length > 0);
  const nothingUsable = views !== null && SETUP_FORMATS.every((f) => !proposals[f]);

  return (
    <Dialog open={server !== null} onOpenChange={(o) => { if (!o) onOpenChange(false); }} dismiss="self">
      <DialogContent size="lg" height="lg">
        <DialogHeader>
          <DialogTitle className="truncate pr-6">
            Set up libraries{server ? ` — ${server.name}` : ""}
          </DialogTitle>
          <DialogDescription>
            What to bring in from this server. One library here can be made from several of the
            server's. Nothing is created until you confirm.
          </DialogDescription>
        </DialogHeader>
        <DialogBody className="-mx-1 grid content-start gap-5 px-1">
          {error ? (
            <p className="text-xs text-destructive">{error}</p>
          ) : views === null ? (
            <p className="flex items-center gap-2 text-xs text-muted-foreground">
              <Spinner className="size-3" /> Asking the server…
            </p>
          ) : (
            <>
              {nothingUsable && (
                <p className="text-xs text-muted-foreground">
                  This account sees no movie, show or music libraries on the server.
                </p>
              )}
              {SETUP_FORMATS.map((format) => {
                const p = proposals[format];
                if (!p) return null;
                return (
                  <section key={format} className="grid gap-2">
                    <label className="flex cursor-pointer items-center gap-2 text-sm font-medium">
                      <Checkbox
                        checked={p.create}
                        onCheckedChange={(v) => patch(format, { create: v === true })}
                      />
                      {format === "video"
                        ? "A Video library — movies and shows"
                        : "An Audio library — music"}
                    </label>
                    <div className="grid gap-2 pl-6">
                      <Input
                        value={p.name}
                        onChange={(e) =>
                          patch(format, { name: e.target.value, named: e.target.value !== "" })
                        }
                        placeholder="Library name"
                        autoComplete="off"
                        disabled={!p.create}
                      />
                      <ServerViewChecklist
                        views={views}
                        format={format}
                        checked={p.checked}
                        onToggle={(id) => toggle(format, id)}
                        disabled={!p.create}
                        showUnavailable={false}
                      />
                    </div>
                  </section>
                );
              })}
              {views.some((v) => v.format === null) && (
                <section className="grid gap-1">
                  <p className="pb-1 text-xs font-medium text-muted-foreground">Not available yet</p>
                  <UnavailableViewRows views={views} />
                </section>
              )}
            </>
          )}
        </DialogBody>
        <DialogFooter>
          <Button variant="outline" onClick={() => onOpenChange(false)}>
            Not now
          </Button>
          <Button
            disabled={!complete || !server}
            onClick={() => {
              if (server && complete) onConfirm(server, wanted);
            }}
          >
            {wanted.length > 1 ? `Create ${wanted.length} libraries` : "Create library"}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

/** A Jellyfin server's row: what it said about the waverunner plugin. */
function pluginLine(seen: ServerPluginSeen | "none" | "unknown" | undefined): string {
  if (seen === undefined) return "Asking about the waverunner plugin…";
  if (seen === "unknown") return "Couldn't ask about the waverunner plugin.";
  if (seen === "none") return "Doesn't have the waverunner plugin.";
  const has = `Has the waverunner plugin, version ${seen.version}.`;
  if (seen.fit === "newer") return `${has} It is made for a newer waverunner: update the app to use it.`;
  if (seen.fit === "older") return `${has} This app needs a newer one: update the plugin to use it.`;
  return has;
}

export function ServersDialog({
  open,
  onOpenChange,
  onLibrariesRemoved,
  over,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  /** Removing a server deleted these libraries with it. */
  onLibrariesRemoved: (libraryIds: string[]) => void;
  /** Opened over another dialog (Create Library's "manage servers…"): the X,
   *  Escape and Done return to it. `closeAll` closes that dialog — which
   *  then closes this one — for when libraries start being set up. */
  over?: { closeAll: () => void };
}) {
  const { createLibrary } = useLibraryRuns();
  // Read at call time: the creates below run one after another, long after
  // the click that started them.
  const createRef = useRef(createLibrary);
  createRef.current = createLibrary;

  const [servers, setServers] = useState<ServerSummary[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  // The sign-in box: adding (server null) or signing in to a saved one again.
  const [signIn, setSignIn] = useState<{ server: ServerSummary | null } | null>(null);
  const [setupFor, setSetupFor] = useState<ServerSummary | null>(null);
  const [removeTarget, setRemoveTarget] = useState<ServerSummary | null>(null);
  const [removeText, setRemoveText] = useState("");
  const [removing, setRemoving] = useState(false);
  // What each Jellyfin server said about the waverunner plugin; no entry =
  // not answered yet.
  const [plugins, setPlugins] = useState<Record<string, ServerPluginSeen | "none" | "unknown">>({});
  const askedRef = useRef<Set<string>>(new Set());
  const askGen = useRef(0);

  const reload = useCallback(async () => {
    try {
      const list = await invoke<ServerSummary[]>("server_list");
      setServers(list);
      setError(null);
      return list;
    } catch (e) {
      setError(String(e));
      return null;
    }
  }, []);

  useEffect(() => {
    if (!open) return;
    setServers(null);
    setError(null);
    setPlugins({});
    askedRef.current.clear();
    askGen.current += 1;
    void reload();
  }, [open, reload]);

  // Each Jellyfin server is asked, while the dialog is open, whether it has
  // the waverunner plugin — the plugin can be installed, updated or removed
  // at any time, so the row says what the server says NOW (and the answer
  // is kept for the server's libraries, which otherwise hear it at their
  // next refresh). Asked once per open, and again after a sign-in.
  useEffect(() => {
    if (!open || !servers) return;
    // An answer belongs to the open it was asked in (askGen), not to this
    // run of the effect: the list reloads while answers are on their way.
    const gen = askGen.current;
    for (const s of servers) {
      if (s.kind !== "jellyfin" || !s.signed_in || askedRef.current.has(s.id)) continue;
      askedRef.current.add(s.id);
      invoke<ServerPluginSeen | null>("server_plugin_ask", { serverId: s.id })
        .then((seen) => {
          if (askGen.current === gen) setPlugins((prev) => ({ ...prev, [s.id]: seen ?? "none" }));
        })
        .catch(() => {
          if (askGen.current === gen) setPlugins((prev) => ({ ...prev, [s.id]: "unknown" }));
        });
    }
  }, [open, servers]);

  // The boxes over this one go when it does. As an effect, not in the
  // handlers: a box over this one must leave the modal stack AFTER this one
  // has (the shell then closes once, from what was on show) — closing both
  // in one step would start a change-over to the list on the way out.
  useEffect(() => {
    if (open) return;
    setSignIn(null);
    setSetupFor(null);
    setRemoveTarget(null);
  }, [open]);

  // After an add, setup opens over the sign-in box and only then does the
  // sign-in box close (this effect runs after setup has joined the stack) —
  // the other way round, the list would show for a moment in between.
  useEffect(() => {
    if (setupFor && signIn) setSignIn(null);
  }, [setupFor, signIn]);

  function signedIn(saved: ServerSummary) {
    const added = signIn?.server == null;
    // A new sign-in may be another account (an administrator or not): its
    // server is asked about the plugin again.
    askedRef.current.delete(saved.id);
    setPlugins((prev) => {
      const next = { ...prev };
      delete next[saved.id];
      return next;
    });
    void reload();
    // A new server goes straight on to what to make from it. One that was
    // here already (added again, or signed in to again) returns to the list.
    if (added && saved.libraries.length === 0) setSetupFor(saved);
    else setSignIn(null);
  }

  function createFrom(server: ServerSummary, wanted: WantedLibrary[]) {
    if (isCreatingLibrary()) {
      toast.info("A library is already being created. Set these up when it has finished.");
      return;
    }
    // Everything closes: the library's page shows it being read. Over
    // another dialog, that one goes first and takes this one with it (the
    // same bottom-up order as the boxes over this one, see above).
    if (over) over.closeAll();
    else onOpenChange(false);
    if (wanted.length > 1) {
      toast(`Creating ${wanted.length} libraries from ${server.name}, one after the other.`);
    }
    void (async () => {
      // One at a time — the run controller holds a single create — and
      // matching is a files-side tool, so online metadata is off for these.
      for (const w of wanted) {
        await createRef.current({
          name: w.name,
          paths: [],
          format: w.format,
          onlineMetadata: false,
          server: { serverId: server.id, viewIds: w.viewIds },
        });
      }
    })();
  }

  async function remove() {
    const target = removeTarget;
    if (!target || removing) return;
    setRemoving(true);
    try {
      const removed = await invoke<string[]>("server_remove", { serverId: target.id });
      setRemoveTarget(null);
      setRemoveText("");
      onLibrariesRemoved(removed);
      await reload();
    } catch (e) {
      toast.error(String(e));
      // It may have stopped part-way: whichever of its libraries are gone
      // still need reporting.
      const now = await reload();
      if (now) {
        const left = new Set((now.find((s) => s.id === target.id)?.libraries ?? []).map((l) => l.id));
        const gone = target.libraries.filter((l) => !left.has(l.id)).map((l) => l.id);
        if (gone.length > 0) onLibrariesRemoved(gone);
      }
    } finally {
      setRemoving(false);
    }
  }

  const removeLibraries = removeTarget?.libraries ?? [];
  const removeGated = removeLibraries.length > 0;

  return (
    <>
      <Dialog
        open={open}
        onOpenChange={(o) => { if (!o) onOpenChange(false); }}
        dismiss={over ? "self" : "all"}
      >
        <DialogContent size="lg" height="md">
          <DialogHeader>
            <DialogTitle>Servers</DialogTitle>
          </DialogHeader>
          {/* -mr-4 with scrollbar-lane-4: the bar rides the dialog's edge in
              a lane that is always reserved, so a list long enough to
              scroll doesn't shift sideways. */}
          <DialogBody className="scrollbar-lane-4 -mr-4 grid content-start gap-2">
            {error ? (
              <p className="text-xs text-destructive">{error}</p>
            ) : servers === null ? (
              <p className="flex items-center gap-2 text-xs text-muted-foreground">
                <Spinner className="size-3" /> Loading…
              </p>
            ) : servers.length === 0 ? (
              <p className="text-xs text-muted-foreground">
                No servers yet. Add a Jellyfin server, or a Subsonic-type one such as Navidrome,
                then make libraries from what it holds.
              </p>
            ) : (
              servers.map((s) => (
                <div key={s.id} className="grid gap-1 rounded-md border px-3 py-2">
                  <div className="flex items-center gap-2">
                    <span className="min-w-0 truncate text-sm font-medium" title={s.name}>
                      {s.name}
                    </span>
                    {/* The stored answer until the server has said (or when
                        it couldn't be asked); what it says now after that. */}
                    <ServerKindBadge
                      kind={s.kind}
                      plugin={
                        plugins[s.id] === undefined || plugins[s.id] === "unknown"
                          ? s.plugin
                          : plugins[s.id] !== "none"
                      }
                    />
                    <span className="flex-1" />
                    <button
                      onClick={() => { setRemoveText(""); setRemoveTarget(s); }}
                      className="shrink-0 rounded p-1 text-muted-foreground hover:text-destructive"
                      title="Remove server"
                    >
                      <Trash2 size={14} />
                    </button>
                  </div>
                  <p
                    className="truncate text-xs text-muted-foreground"
                    title={`${s.username} · ${s.url}${s.product ? ` · ${s.product}` : ""}`}
                  >
                    {s.username}
                    {s.is_admin ? " (admin)" : ""} · {s.url}
                    {s.product ? ` · ${s.product}` : ""}
                  </p>
                  <p className="text-xs text-muted-foreground">
                    {s.libraries.length > 0
                      ? `Libraries here: ${s.libraries.map((l) => `“${l.name}”`).join(", ")}`
                      : "No libraries made from it yet."}
                  </p>
                  {/* Jellyfin only (the plugin is a Jellyfin plugin). The
                      line is there from the start, so the answer arriving
                      doesn't push the rows below it down. */}
                  {s.kind === "jellyfin" && s.signed_in && (
                    <p className="text-xs text-muted-foreground">{pluginLine(plugins[s.id])}</p>
                  )}
                  {!s.signed_in && (
                    <p className="text-xs text-primary">
                      Its saved sign-in is missing. Sign in again to use it.
                    </p>
                  )}
                  <div className="-ml-2 flex gap-1">
                    <Button
                      variant="ghost"
                      size="sm"
                      className="text-muted-foreground"
                      disabled={!s.signed_in}
                      onClick={() => setSetupFor(s)}
                    >
                      Set up libraries…
                    </Button>
                    <Button
                      variant="ghost"
                      size="sm"
                      className="text-muted-foreground"
                      onClick={() => setSignIn({ server: s })}
                    >
                      Sign in again…
                    </Button>
                  </div>
                </div>
              ))
            )}
          </DialogBody>
          <DialogFooter>
            <Button variant="outline" className="mr-auto" onClick={() => setSignIn({ server: null })}>
              Add a server…
            </Button>
            <Button onClick={() => onOpenChange(false)}>Done</Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>

      <ServerSignInDialog
        open={signIn !== null}
        onOpenChange={(o) => { if (!o) setSignIn(null); }}
        server={signIn?.server ?? null}
        onDone={signedIn}
      />

      <ServerSetupDialog
        server={setupFor}
        onOpenChange={(o) => { if (!o) setSetupFor(null); }}
        onConfirm={createFrom}
      />

      <Dialog
        open={removeTarget !== null}
        onOpenChange={(o) => {
          if (!o && !removing) {
            setRemoveTarget(null);
            setRemoveText("");
          }
        }}
        dismiss="self"
      >
        {/* Fitted: the message names the server and its libraries, so its
            line count varies. Opening guess: 136 (frame) + five lines + the
            input, or two lines without it. */}
        <FittedDialogContent size="sm" estimate={removeGated ? 288 : 176}>
          <DialogHeader>
            <DialogTitle>Remove server?</DialogTitle>
          </DialogHeader>
          <DialogBody className="scrollbar-lane-4 -mr-4">
            <div>
            <DialogDescription>
              {removeGated ? (
                <>
                  This removes “{removeTarget?.name}” from waverunner and deletes the{" "}
                  {removeLibraries.length === 1 ? "library" : "libraries"} made from it —{" "}
                  {removeLibraries.map((l) => `“${l.name}”`).join(", ")} — with{" "}
                  {removeLibraries.length === 1 ? "its" : "their"} play and watch history. Nothing
                  on the server itself is touched. Type the server's name to confirm.
                </>
              ) : (
                <>
                  This forgets “{removeTarget?.name}” and its saved sign-in. Nothing on the server
                  itself is touched.
                </>
              )}
            </DialogDescription>
            </div>
          </DialogBody>
          {removeGated && (
            <Input
              className="shrink-0"
              value={removeText}
              onChange={(e) => setRemoveText(e.target.value)}
              placeholder={removeTarget?.name ?? ""}
              disabled={removing}
              autoFocus
            />
          )}
          <DialogFooter>
            <Button
              variant="outline"
              disabled={removing}
              onClick={() => { setRemoveTarget(null); setRemoveText(""); }}
            >
              Cancel
            </Button>
            <Button
              variant="destructive"
              className="gap-1.5"
              // Exact name, like deleting a library: libraries go with it.
              disabled={removing || (removeGated && removeText !== (removeTarget?.name ?? ""))}
              onClick={() => void remove()}
            >
              {removing && <Spinner className="size-3" />}
              {removing ? "Removing…" : "Remove"}
            </Button>
          </DialogFooter>
        </FittedDialogContent>
      </Dialog>
    </>
  );
}
