import React from "react";
import ReactDOM from "react-dom/client";
import "@fontsource-variable/geist";
import { polyfillCountryFlagEmojis } from "country-flag-emoji-polyfill";
import App from "./App";
import { ModalStackProvider } from "@/components/ui/dialog";
import { LibraryRunsProvider } from "@/hooks/libraryRuns";
import { watchScrollbarLane } from "@/lib/scrollbarLane";

// Windows renders flag emoji as bare letter pairs ("US") — this injects the
// "Twemoji Country Flags" subset font so 🇺🇸-style codepoints actually draw
// as flags (used by the release picker's country column).
polyfillCountryFlagEmojis();

// --scrollbar-lane: how wide a scrollbar's lane really is here (App.css's
// .scrollbar-lane-4 carves it out of a scroll box's right padding).
watchScrollbarLane();

// Dev only: F9 records a scroll session for the stutter investigation.
if (import.meta.env.DEV) void import("@/lib/scrollProbe").then((m) => m.installScrollProbe());

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    {/* One visible modal at a time (dialog.tsx) and the library run
        controller (scan → match, in-page) sit above App so every surface
        can reach them. */}
    <ModalStackProvider>
      <LibraryRunsProvider>
        <App />
      </LibraryRunsProvider>
    </ModalStackProvider>
  </React.StrictMode>,
);
