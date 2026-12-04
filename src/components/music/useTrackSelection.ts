import { useEffect } from "react";

/**
 * Album-page deselect semantics for the other track lists: clicking anywhere
 * that isn't a track row or an interactive control clears the selection.
 * Document-level so the "background" includes everything around the list,
 * not just gaps inside its own container.
 */
export function useDeselectOnBackgroundClick(clear: () => void) {
  useEffect(() => {
    const onClick = (ev: MouseEvent) => {
      // A modal is up: the page is inert, and a click on the dialog's own
      // labels or empty space (or on the overlay to dismiss it) is not a
      // click on the background. The bulk editor's selection used to
      // vanish under the person this way (2026-10-20).
      // The shell (components/ui/dialog.tsx) is in the DOM only while a
      // dialog is open or leaving — its slot markers, not a library's
      // open-state attribute, are what to look for.
      if (document.querySelector('[data-slot="dialog-shell"], [data-slot="dialog-overlay"]')) {
        return;
      }
      const el = ev.target;
      if (
        el instanceof Element &&
        el.closest(
          '[data-track-row], [role="dialog"], [role="alertdialog"], button, [role="link"], [role="menu"], [role="menuitem"], [role="checkbox"], [role="radio"], [role="switch"], label, input, textarea, select, img',
        )
      ) {
        return;
      }
      clear();
    };
    document.addEventListener("click", onClick);
    return () => document.removeEventListener("click", onClick);
  }, [clear]);
}
