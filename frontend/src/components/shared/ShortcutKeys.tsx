"use client";

import { Fragment } from "react";
import { formatBinding } from "@/lib/shortcuts/engine";

/** A binding's keys as key caps ("G then I", "Ctrl Enter"): the ? dialog and Settings → Reading. */
export function ShortcutKeys({ binding, mac, then }: { binding: string; mac: boolean; then: string }) {
  const chords = formatBinding(binding, mac);
  return (
    <span className="inline-flex items-center gap-1">
      {chords.map((caps, i) => (
        <Fragment key={i}>
          {i > 0 && <span className="text-xs text-muted-foreground">{then}</span>}
          {caps.map((cap, j) => (
            <kbd
              key={j}
              className="inline-flex min-w-[24px] items-center justify-center rounded-md border border-border bg-muted px-1.5 py-0.5 text-xs font-medium text-muted-foreground"
            >
              {cap}
            </kbd>
          ))}
        </Fragment>
      ))}
    </span>
  );
}
