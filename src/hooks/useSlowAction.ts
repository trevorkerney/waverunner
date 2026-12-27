import { useCallback, useRef, useState } from "react";

/** A click that waits on the disk before anything shows: a sleeping drive
 *  spins up before the video file is found, and only then does the player
 *  take over. `pending` names the button once the wait passes `delay` ms
 *  (a fast start never flashes a loader) and clears when the action
 *  settles; a second click while one is in flight is ignored. */
export function useSlowAction(delay = 200) {
  const [pending, setPending] = useState<string | null>(null);
  const running = useRef(false);
  const run = useCallback(
    async (key: string, action: () => unknown) => {
      if (running.current) return;
      running.current = true;
      const timer = setTimeout(() => setPending(key), delay);
      try {
        await action();
      } finally {
        clearTimeout(timer);
        running.current = false;
        setPending(null);
      }
    },
    [delay],
  );
  return [pending, run] as const;
}
