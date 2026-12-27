import { Fragment, useLayoutEffect, useRef } from "react";
import { Loader2 } from "lucide-react";
import { useMusicLoading } from "../../hooks/useMusicPlayer";

// Of the bar's full height, about 10px: 2px, as tall as a bar is wide.
const REST = "scaleY(0.2)";
const MOVE = [
  { transform: "scaleY(0.3)", easing: "ease-in-out" },
  { transform: "scaleY(1)", easing: "ease-in-out" },
  { transform: "scaleY(0.3)" },
];
const FALL_MS = 350;

/** Animated three-bar equalizer marking the currently playing track row.
 *  When playback pauses the bars fall from wherever they are and rest as
 *  dots on the baseline. The .eq-icon height (baseline-to-cap-height via the
 *  `cap` unit) lives in App.css; render it inside an `items-baseline` flex
 *  row so its bottom sits on the text baseline.
 *
 *  While the player is still opening the file (drive spin-up — see the
 *  loading beacon in useMusicPlayer) the bars give way to a spinner: the row
 *  is already the current track, but nothing is audible yet. */
export function PlayingIndicator({ paused = false, className }: { paused?: boolean; className?: string }) {
  const loading = useMusicLoading();
  const bars = useRef<(HTMLSpanElement | null)[]>([]);
  // Run from here rather than a CSS animation: taking one of those off drops
  // the bar to its resting height at once, with no height to fall from.
  useLayoutEffect(() => {
    if (paused || loading) return;
    const moving = bars.current.flatMap((bar, i) => {
      if (!bar) return [];
      bar.getAnimations().forEach((a) => a.cancel());
      const loop = bar.animate(MOVE, {
        duration: 1000,
        delay: i * 250,
        iterations: Infinity,
        fill: "backwards",
      });
      return [{ bar, loop }];
    });
    return () => {
      for (const { bar, loop } of moving) {
        const from = bar.isConnected ? getComputedStyle(bar).transform : "";
        loop.cancel();
        if (from) bar.animate([{ transform: from }, { transform: REST }], { duration: FALL_MS, easing: "ease-in" });
      }
    };
  }, [paused, loading]);
  if (loading) {
    return (
      <span
        className={`eq-icon inline-flex items-center ${className ?? ""}`}
        aria-label="Loading"
        title="Loading"
      >
        <Loader2 className="h-full w-auto animate-spin text-primary" strokeWidth={2.5} />
      </span>
    );
  }
  return (
    <span
      className={`eq-icon inline-flex items-end ${className ?? ""}`}
      aria-label={paused ? "Paused" : "Playing"}
      title={paused ? "Paused" : "Playing"}
    >
      {/* Bars and gaps are as wide as a border, not a `width`: the browser
          makes borders whole screen pixels, so the two gaps stay equal when
          the display is scaled (2px at 110% is 2.2, and each bar rounded its
          own way). The bar's color shows through its transparent border. */}
      {[0, 1, 2].map((i) => (
        <Fragment key={i}>
          {i > 0 && <span className="w-0 shrink-0 border-l-2 border-transparent" />}
          <span
            ref={(el) => {
              bars.current[i] = el;
            }}
            className="h-full w-0 shrink-0 origin-bottom rounded-full border-l-2 border-transparent bg-primary"
            style={{ transform: REST }}
          />
        </Fragment>
      ))}
    </span>
  );
}
