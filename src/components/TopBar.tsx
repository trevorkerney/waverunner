import type { ReactNode } from "react";
import { Heart, Search } from "lucide-react";
import { ClearableInput } from "@/components/ui/clearable-input";
import { toggleLikedOnly, useLikedOnly } from "@/lib/likedFilter";

/** The bar at the top of a library's pages: 36px, its border included, with
 *  24px controls. Each page puts its own things in it; filters go left, sort
 *  and size right. */
export function TopBar({ children }: { children: ReactNode }) {
  return (
    <div className="flex h-9 shrink-0 items-center gap-3 border-b border-border px-4">{children}</div>
  );
}

/** A bar control: a dropdown's trigger or a button. */
export const BAR_CONTROL =
  "flex h-6 shrink-0 items-center gap-1.5 rounded-md border border-input bg-background px-2 text-xs text-muted-foreground transition-colors hover:text-foreground";

/** The same, for one that switches something on: filled while it is. Hovering
 *  only brightens the text, so the two never look alike. */
export function barToggle(on: boolean): string {
  return on
    ? "flex h-6 shrink-0 items-center gap-1.5 rounded-md border border-foreground/25 bg-accent px-2 text-xs text-foreground transition-colors hover:bg-accent/80"
    : BAR_CONTROL;
}

/** The bar's text box. */
export function BarSearch({
  value,
  onValueChange,
  placeholder = "Search...",
  className = "flex-1",
}: {
  value: string;
  onValueChange: (v: string) => void;
  placeholder?: string;
  className?: string;
}) {
  return (
    <div className={`relative flex ${className}`}>
      <Search size={12} className="absolute left-2 top-1/2 z-10 -translate-y-1/2 text-muted-foreground" />
      <ClearableInput
        value={value}
        onValueChange={onValueChange}
        placeholder={placeholder}
        className="h-6 rounded-md py-0 pl-7 text-xs"
      />
    </div>
  );
}

/** Turns the library's liked-only filter on and off (lib/likedFilter.ts). It
 *  covers the whole library, so it is on every page the filter changes. */
export function LikedOnlyButton({ libraryId }: { libraryId: string }) {
  const { likedOnly } = useLikedOnly(libraryId);
  return (
    <button
      onClick={() => toggleLikedOnly(libraryId)}
      aria-pressed={likedOnly}
      title={likedOnly ? "Show the whole library" : "Show only what's liked in this library"}
      className={barToggle(likedOnly)}
    >
      <Heart size={10} className={likedOnly ? "text-rose-500" : ""} fill={likedOnly ? "currentColor" : "none"} />
      Liked only
    </button>
  );
}
