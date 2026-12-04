import { ToggleGroup, ToggleGroupItem } from "@/components/ui/toggle-group";
import {
  Tooltip,
  TooltipContent,
  TooltipProvider,
  TooltipTrigger,
} from "@/components/ui/tooltip";
import { CircleQuestionMark, ShieldCheck, ShieldHalf } from "lucide-react";

/** The matching pass's per-library bar for deciding on its own
 *  (library_setting 'match_mode'; absent = careful). Shown at creation for
 *  music libraries with online metadata on, and in Library settings. */
export type MatchMode = "careful" | "quick";

const MODES: {
  value: MatchMode;
  title: string;
  line: string;
  help: string;
  Icon: typeof ShieldCheck;
}[] = [
  {
    value: "careful",
    title: "Careful",
    line: "Only releases it can prove. The rest wait for you.",
    help:
      "A release is matched automatically only when exactly one fits your files, every track is confirmed by fingerprint, and every title and length agrees. Everything else is narrowed down for you to pick from.",
    Icon: ShieldCheck,
  },
  {
    // The stored value stays "quick"; the label changed to Lenient (their
    // call, 2026-10-25): the pass takes the same time in both modes — this
    // one only asks for less proof before pinning a release.
    value: "quick",
    title: "Lenient",
    line: "Picks the likeliest release and marks it assumed.",
    help:
      "Matches a release when most tracks are confirmed by fingerprint or the tags' catalogue number names it. When several identical releases fit, it picks the likeliest and marks it assumed, so you can swap it later. The pass takes the same time either way; this mode just settles more of it without asking.",
    Icon: ShieldHalf,
  },
];

export function MatchModeCards({
  value,
  onChange,
  disabled = false,
}: {
  value: MatchMode;
  onChange: (mode: MatchMode) => void;
  disabled?: boolean;
}) {
  return (
    <ToggleGroup
      value={[value]}
      onValueChange={(v) => {
        const next = v.find((x): x is MatchMode => x === "careful" || x === "quick");
        if (next) onChange(next);
      }}
      spacing={1}
      className="grid w-full grid-cols-2 gap-3"
    >
      {MODES.map(({ value: mode, title, line, help, Icon }) => (
        <ToggleGroupItem
          key={mode}
          value={mode}
          disabled={disabled}
          className="relative flex h-auto flex-col items-start gap-1 rounded border border-border px-3 py-2 text-left whitespace-normal data-[state=on]:border-primary data-[state=on]:bg-accent"
        >
          <span className="flex w-full items-center gap-2">
            <Icon size={16} className="shrink-0" />
            <span className="text-sm font-medium">{title}</span>
            {/* The explanation on hover — a span, since the card is a button. */}
            <TooltipProvider>
              <Tooltip>
                <TooltipTrigger
                  render={
                    <span
                      tabIndex={0}
                      className="ml-auto inline-flex text-muted-foreground hover:text-foreground"
                      onClick={(e) => e.stopPropagation()}
                    >
                      <CircleQuestionMark size={14} />
                    </span>
                  }
                />
                <TooltipContent className="max-w-64">{help}</TooltipContent>
              </Tooltip>
            </TooltipProvider>
          </span>
          <span className="text-xs font-normal text-muted-foreground">{line}</span>
        </ToggleGroupItem>
      ))}
    </ToggleGroup>
  );
}
