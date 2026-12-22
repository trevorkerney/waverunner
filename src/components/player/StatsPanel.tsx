import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { PlayerStats, InteractiveDebug } from "../../types";

// Stats-for-nerds: a small always-on-top readout polled while visible.
// Player numbers come from mpv properties; the interactive section is the
// engine's own bookkeeping (segment, story clock, branch-jump latency).

function fmtMs(ms: number): string {
  const s = Math.max(0, Math.floor(ms / 1000));
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  const sec = s % 60;
  return `${h}:${m.toString().padStart(2, "0")}:${sec.toString().padStart(2, "0")}`;
}

/** The player's names for transfer curves and primaries, as people write them. */
function colourName(raw: string): string {
  if (raw === "pq") return "PQ";
  if (raw === "hlg") return "HLG";
  if (raw === "srgb") return "sRGB";
  if (raw.startsWith("bt.")) return `BT.${raw.slice(3)}`;
  return raw;
}

const isHdr = (transfer: string | null) => transfer === "pq" || transfer === "hlg";

/** One picture description: range · curve / primaries · pixel format · peak. */
function pictureLine(
  format: string | null,
  transfer: string | null,
  primaries: string | null,
  peak: number | null,
): string | null {
  if (!format && !transfer && !primaries) return null;
  const parts: string[] = [];
  if (transfer) parts.push(isHdr(transfer) ? "HDR" : "SDR");
  const colour = [transfer, primaries].filter((v): v is string => !!v).map(colourName);
  if (colour.length > 0) parts.push(colour.join(" / "));
  if (format) parts.push(format);
  if (isHdr(transfer) && peak != null && peak > 0) parts.push(`${Math.round(peak)} nits`);
  return parts.join(" · ");
}

/** Which decoder is at work and why — the Hardware decoding setting made visible. */
function decoderLine(s: PlayerStats): string {
  const onCard = s.hwdec != null && s.hwdec !== "" && s.hwdec !== "no";
  const notes: string[] = [];
  if (s.decoder_mode === "always") notes.push("set to Always");
  else if (s.decoder_mode === "never") notes.push("set to Never");
  else {
    const why: Partial<Record<PlayerStats["decoder_why"], string>> = {
      battery: "on battery",
      heavy: "a heavy file",
      stutter: "playback was falling behind",
    };
    const reason = why[s.decoder_why];
    notes.push(reason ? `Automatic: ${reason}` : "Automatic");
  }
  // Asked for the card, and the processor is decoding: the card either never
  // took this file's format or dropped it partway.
  if (s.decoder_card && s.hwdec === "no") {
    notes.push(
      s.decoder_fell_back ? "the graphics card gave up on this file" : "the graphics card can't decode this file",
    );
  }
  if (s.decoder_waiting) notes.push("changes at the next pause, seek or file");
  if (s.decoder_switch_ms != null) notes.push(`last switch ${s.decoder_switch_ms} ms`);
  return `${onCard ? `graphics card (${s.hwdec})` : "processor"} · ${notes.join(" · ")}`;
}

function Row({ label, value }: { label: string; value: string }) {
  return (
    <div className="flex gap-2">
      <span className="w-24 shrink-0 text-white/45">{label}</span>
      {/* Wraps at spaces; a long unbroken value (a file name) still breaks. */}
      <span className="min-w-0 [overflow-wrap:anywhere] text-white/90">{value}</span>
    </div>
  );
}

export function StatsPanel({ interactive }: { interactive: boolean }) {
  const [stats, setStats] = useState<PlayerStats | null>(null);
  const [debug, setDebug] = useState<InteractiveDebug | null>(null);

  useEffect(() => {
    let live = true;
    const poll = async () => {
      try {
        const s = await invoke<PlayerStats | null>("get_player_stats");
        if (live) setStats(s);
      } catch {
        // Player torn down mid-poll — panel just goes quiet.
      }
      if (interactive) {
        try {
          const d = await invoke<InteractiveDebug | null>("interactive_debug");
          if (live) setDebug(d);
        } catch {
          if (live) setDebug(null);
        }
      } else if (live) {
        setDebug(null);
      }
    };
    poll();
    const id = setInterval(poll, 500);
    return () => {
      live = false;
      clearInterval(id);
    };
  }, [interactive]);

  if (!stats) return null;
  const fps =
    stats.container_fps != null
      ? `${stats.container_fps.toFixed(3)}${stats.estimated_fps != null ? ` (est ${stats.estimated_fps.toFixed(2)})` : ""}`
      : "–";
  const res = stats.width != null && stats.height != null ? `${stats.width}×${stats.height}` : "–";
  const source = pictureLine(stats.source_format, stats.source_transfer, stats.source_primaries, stats.source_peak);
  const sent = pictureLine(stats.output_format, stats.output_transfer, stats.output_primaries, stats.output_peak);
  // The two lines side by side say whether an HDR picture reaches the
  // display as HDR — no verdict in words after them (their call, 2026-12-21).
  // The player applies a file's Dolby Vision data itself and sends the
  // result as regular HDR, so it only ever shows up here, on the source.
  const dolbyVision =
    stats.dolby_vision_profile != null ? `Dolby Vision (profile ${stats.dolby_vision_profile}) · ` : "";
  const renderer = [stats.renderer, stats.gpu_context].filter((v): v is string => !!v).join(" · ");
  const m = debug?.metrics;

  return (
    <div className="absolute left-3 top-12 z-30 w-80 max-w-[85%] select-text rounded-md bg-black/75 p-3 font-mono text-[11px] leading-4 shadow-lg ring-1 ring-white/15 backdrop-blur-sm">
      <p className="mb-1.5 font-semibold text-white">Stats for nerds</p>
      <div className="flex flex-col gap-0.5">
        <Row label="file" value={stats.file ?? "–"} />
        {stats.stream && <Row label="stream" value={stats.stream} />}
        <Row label="codec" value={`${stats.video_codec ?? "–"} · ${res}`} />
        <Row label="fps" value={fps} />
        <Row label="dropped" value={`${stats.dropped_frames ?? 0}`} />
        <Row label="decoder" value={decoderLine(stats)} />
        <Row label="source" value={source != null ? `${dolbyVision}${source}` : "–"} />
        <Row label="output" value={sent ?? "–"} />
        <Row label="renderer" value={renderer || "–"} />
        <Row label="cache" value={stats.cache_secs != null ? `${stats.cache_secs.toFixed(1)}s` : "–"} />
        <Row
          label="position"
          value={
            stats.position != null
              ? `${stats.position.toFixed(3)}s / ${stats.duration?.toFixed(3) ?? "?"}s`
              : "–"
          }
        />
      </div>
      {debug && (
        <>
          <p className="mb-1.5 mt-2.5 font-semibold text-white">Interactive engine</p>
          <div className="flex flex-col gap-0.5">
            <Row
              label="segment"
              value={`${debug.segmentId} [${fmtMs(debug.segmentStartMs)} → ${debug.segmentEndMs != null ? fmtMs(debug.segmentEndMs) : "EOF"}]`}
            />
            <Row label="story time" value={debug.storyMs != null ? fmtMs(debug.storyMs) : "–"} />
            <Row label="pending" value={debug.pendingTarget ?? (debug.choiceOpen ? "(choice open)" : "–")} />
            <Row label="decisions" value={`${debug.snapshotCount} (path ${debug.pathLen} segments)`} />
            <Row label="state" value={`${debug.persistentSet} persistent · ${debug.globalSet} global set`} />
            {m && (
              <Row
                label="jumps"
                value={`${m.jumps} (${m.seekJumps} seeks)${
                  m.lastLatencyMs != null ? ` · last ${m.lastFrom ?? "?"}→${m.lastTo ?? "?"} ${m.lastLatencyMs}ms` : ""
                }`}
              />
            )}
          </div>
        </>
      )}
    </div>
  );
}
