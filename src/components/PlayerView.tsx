import { useEffect, useCallback, useRef, useState } from "react";
import { actionForKey } from "../lib/playerKeybinds";
import { nextIndex, previousIndex } from "../lib/episodeNav";
import { PlayerState, PlayerActions } from "../hooks/usePlayer";
import { ControlsOverlay } from "./player/ControlsOverlay";
import { CenterTransport } from "./player/CenterTransport";
import { InteractiveOverlay } from "./player/InteractiveOverlay";
import { InteractiveTimeline } from "./player/InteractiveTimeline";
import { StatsPanel } from "./player/StatsPanel";
import { Loader2 } from "lucide-react";

interface PlayerViewProps {
  state: PlayerState;
  actions: PlayerActions;
}

const IDLE_MS = 1000;
// With the cursor resting on a control (the bars, the centre buttons, an
// open menu) the controls wait this long instead — still going away, just
// not out from under a hand that is about to click.
const HOVER_IDLE_MS = 4000;
// What counts as "on a control": the regions marked in ControlsOverlay and
// CenterTransport, and any menu opened from them (menus render outside the
// player's box, so they are matched by their own marker).
const CONTROL_SELECTOR = '[data-player-controls], [data-slot="dropdown-menu-content"]';

export function PlayerView({ state, actions }: PlayerViewProps) {
  const [showControls, setShowControls] = useState(true);
  const [showStats, setShowStats] = useState(false);
  const [timelineOpen, setTimelineOpen] = useState(false);
  const hideTimeoutRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  // Whether the cursor was on a control at its last movement.
  const overControlsRef = useRef(false);

  // Auto-hide after IDLE_MS of no mouse movement, regardless of playing/paused
  // — HOVER_IDLE_MS when the cursor is resting on a control.
  const resetHideTimer = useCallback(() => {
    setShowControls(true);
    if (hideTimeoutRef.current) clearTimeout(hideTimeoutRef.current);
    hideTimeoutRef.current = setTimeout(
      () => setShowControls(false),
      overControlsRef.current ? HOVER_IDLE_MS : IDLE_MS,
    );
  }, []);

  // The cursor left the player — off the window, or onto another screen. It
  // is on no control now, whatever it crossed on the way out (leaving
  // through the bottom bar is the usual way off a screen that sits above the
  // others), so a countdown still running drops to the short one. Controls
  // already hidden stay hidden.
  const cursorLeft = useCallback(() => {
    if (!overControlsRef.current) return;
    overControlsRef.current = false;
    if (!hideTimeoutRef.current) return;
    clearTimeout(hideTimeoutRef.current);
    hideTimeoutRef.current = setTimeout(() => setShowControls(false), IDLE_MS);
  }, []);

  // Leaving the page itself, for the case the player's own box doesn't hear
  // of it (a menu open outside the box).
  useEffect(() => {
    const root = document.documentElement;
    root.addEventListener("mouseleave", cursorLeft);
    return () => root.removeEventListener("mouseleave", cursorLeft);
  }, [cursorLeft]);

  useEffect(() => {
    resetHideTimer();
    return () => {
      if (hideTimeoutRef.current) clearTimeout(hideTimeoutRef.current);
    };
  }, [resetHideTimer]);

  // Reveal the controls when the user uses any player keyboard shortcut so
  // they get visual feedback for arrow-seek / volume / pause without needing
  // to wiggle the mouse. Action handling itself lives at the App level.
  useEffect(() => {
    const handleKey = (e: KeyboardEvent) => {
      if (e.ctrlKey || e.metaKey || e.altKey) return;
      // Any bound player shortcut reveals the overlay (rebinds included).
      if (actionForKey(e.key)) resetHideTimer();
    };
    // Capture phase so the slider wrapper's stopPropagation can't suppress
    // this — we still want pressing arrow keys with the seek bar focused to
    // reveal the overlay.
    window.addEventListener("keydown", handleKey, true);
    return () => window.removeEventListener("keydown", handleKey, true);
  }, [resetHideTimer]);

  const ctx = state.context;
  const hasPrev = previousIndex(ctx) >= 0;
  const hasNext = nextIndex(ctx) >= 0;

  return (
    <div
      // Idle: the cursor goes with the controls. Buttons carry their own
      // `cursor: pointer` (App.css), which inheritance from this box can't
      // override — so every descendant is told too, or the cursor stayed
      // whenever it rested on prev / play / next.
      className={`relative flex-1 overflow-hidden ${showControls ? "" : "cursor-none [&_*]:cursor-none!"}`}
      // Black until mpv has presented a frame — transparent any earlier and
      // the desktop shows through the window for a beat.
      style={{ background: state.loading || !state.presenting ? "black" : "transparent" }}
      onMouseMove={(e) => {
        overControlsRef.current = e.target instanceof Element && e.target.closest(CONTROL_SELECTOR) != null;
        resetHideTimer();
      }}
      onMouseLeave={cursorLeft}
      // Clicking the bare video never toggles pause — that belongs to the
      // play/pause button and the bound key only. A click just wakes the UI
      // (matters when the cursor sat still long enough to hide it).
      onClick={(e) => {
        if (e.target === e.currentTarget) {
          resetHideTimer();
        }
      }}
      onDoubleClick={(e) => {
        if (e.target === e.currentTarget) {
          actions.toggleFullscreen();
        }
      }}
    >
      {state.loading && (
        <div className="absolute inset-0 flex items-center justify-center">
          <Loader2 className="h-12 w-12 animate-spin text-white" />
        </div>
      )}


      <ControlsOverlay
        state={state}
        actions={actions}
        visible={showControls}
        onInteraction={resetHideTimer}
        showStats={showStats}
        onToggleStats={() => setShowStats((s) => !s)}
        onOpenTimeline={ctx.kind === "interactive" ? () => setTimelineOpen(true) : undefined}
      />

      {showStats && <StatsPanel interactive={ctx.kind === "interactive"} />}

      {/* Branching-title decision UI — its own layer, never auto-hidden with
          the controls (a choice must stay visible while its timer runs). */}
      {ctx.kind === "interactive" && <InteractiveOverlay />}
      {ctx.kind === "interactive" && (
        <InteractiveTimeline
          open={timelineOpen}
          onClose={() => setTimelineOpen(false)}
          actions={actions}
          isPlaying={state.isPlaying}
        />
      )}

      <CenterTransport
        isPlaying={state.isPlaying}
        hasPrev={hasPrev}
        hasNext={hasNext}
        visible={showControls && !state.loading}
        onPrev={() => {
          actions.playPreviousEpisode();
          resetHideTimer();
        }}
        onPlayPause={() => {
          actions.togglePause();
          resetHideTimer();
        }}
        onNext={() => {
          actions.playNextEpisode();
          resetHideTimer();
        }}
      />
    </div>
  );
}
