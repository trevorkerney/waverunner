import { serverKindLabel } from "@/lib/servers";

/** The small badge naming a saved server's type ("JELLYFIN", "SUBSONIC").
 *  A Jellyfin server that has the waverunner plugin says so in it:
 *  "JELLYFIN + (waverunner's mark)".
 *
 *  inline-flex with the label first: the badge's baseline stays the
 *  label's, for rows that line their text sizes up by baseline. The mark is
 *  shorter than the label's line, so the badge is the same height with it
 *  as without. */
export function ServerKindBadge({ kind, plugin = false }: { kind: string; plugin?: boolean }) {
  const label = serverKindLabel(kind);
  return (
    <span
      className="inline-flex shrink-0 items-center gap-1 rounded bg-muted px-1.5 py-0.5 text-[10px] font-medium uppercase tracking-wide text-muted-foreground"
      title={plugin ? `${label}, with the waverunner plugin` : undefined}
    >
      <span>{label}</span>
      {plugin && (
        <>
          <span>+</span>
          <img src="/logo256.png" alt="waverunner plugin" className="size-3" draggable={false} />
        </>
      )}
    </span>
  );
}
